/**
 * Sandboxed Browser Web Worker executing `wingman_wasm.wasm` (aero-autovoter-core)
 * with user-editable JavaScript Filters.
 *
 * Security & Zero-Look-Ahead Guarantees:
 * 1. Rust WASM enforces strict `history[0..t-1]` slicing before invoking `js_vote_day`.
 * 2. User filter bodies run in strict mode with network/storage/worker globals shadowed.
 * 3. Main-thread client enforces a hard timeout and terminates/respawns the worker on runaway loops.
 */
import type { AllocatorConfig, StrategyFilter } from './filters';

interface FilterPool {
  poolId: string;
  symbol: string;
  kind: 'slipstream_v3' | 'volatile_v2' | 'stable_v2';
  feeTierBps: number;
  tvlUsd: number;
  totalVotesAero: number;
  isCapped: boolean;
  isTokenizedStock: boolean;
  feeUsd: number;
  bribeUsd: number;
  latestNetAprPct: number;
  aprs7d: number[];
  weekdayAprs10d: number[];
  voteRatio3d: number | null;
  voteRatio7d: number | null;
  feeToTvl1d: number;
  feeAccel1d7d: number | null;
  fortyAcresShare: number;
  autopilotShare: number;
}

interface FilterDayPayload {
  asOfDay: string;
  aeroPriceUsd: number;
  stakeAero: number;
  stakeUsd: number;
  topN: number;
  lockDays: number;
  weekdaysAhead: number;
  weekendDaysAhead: number;
  pools: FilterPool[];
}

interface ScoredPool {
  pool: FilterPool;
  score: number;
}

interface FilterContext {
  asOfDay: string;
  aeroPriceUsd: number;
  stakeAero: number;
  stakeUsd: number;
  topN: number;
  lockDays: number;
  weekdaysAhead: number;
  weekendDaysAhead: number;
  isEnabled: (filterId: string) => boolean;
  median: (xs: number[]) => number;
  mean: (xs: number[]) => number;
  stdev: (xs: number[]) => number;
  clamp: (x: number, lo: number, hi: number) => number;
  equalWeightTopN: (scored: ScoredPool[], n: number) => Record<string, number>;
  waterFill: (
    scored: ScoredPool[],
    opts?: { maxWeight?: number; minWeight?: number; maxPools?: number },
  ) => Record<string, number>;
}

interface WasmExports {
  memory: WebAssembly.Memory;
  wasm_alloc: (len: number) => number;
  wasm_dealloc: (ptr: number, len: number) => void;
  wasm_result_ptr: () => number;
  wasm_result_len: () => number;
  wasm_set_callback_response: (ptr: number, len: number) => void;
  wasm_load_snapshot: (ptr: number, len: number) => number;
  wasm_run_backtest: (ptr: number, len: number) => number;
  wasm_build_recommendation: (ptr: number, len: number) => number;
}

type CompiledGate = (pool: FilterPool, ctx: FilterContext) => unknown;
type CompiledScore = (pool: FilterPool, score: number, ctx: FilterContext) => unknown;
type CompiledAlloc = (scored: ScoredPool[], ctx: FilterContext) => unknown;

interface CompiledPipeline {
  enabledIds: Set<string>;
  gates: Array<{ name: string; fn: CompiledGate }>;
  scorers: Array<{ name: string; fn: CompiledScore }>;
  allocator: CompiledAlloc;
}

const SHADOW_GLOBALS = [
  'fetch',
  'XMLHttpRequest',
  'WebSocket',
  'importScripts',
  'self',
  'globalThis',
  'postMessage',
  'onmessage',
  'close',
  'indexedDB',
  'caches',
  'navigator',
  'location',
  'crypto',
  'Function',
] as const;

const encoder = new TextEncoder();
const decoder = new TextDecoder();

let wasmExports: WasmExports | null = null;
let snapshotLoaded = false;
let activePipeline: CompiledPipeline | null = null;

function median(xs: number[]): number {
  const clean = xs.filter((v) => Number.isFinite(v));
  if (clean.length === 0) return 0;
  clean.sort((a, b) => a - b);
  const mid = Math.floor(clean.length / 2);
  return clean.length % 2 === 1
    ? clean[mid]
    : 0.5 * (clean[mid - 1] + clean[mid]);
}

function mean(xs: number[]): number {
  const clean = xs.filter((v) => Number.isFinite(v));
  if (clean.length === 0) return 0;
  return clean.reduce((a, b) => a + b, 0) / clean.length;
}

function stdev(xs: number[]): number {
  const clean = xs.filter((v) => Number.isFinite(v));
  if (clean.length < 2) return 0;
  const m = mean(clean);
  const sumSq = clean.reduce((acc, v) => acc + (v - m) * (v - m), 0);
  return Math.sqrt(Math.max(0, sumSq / (clean.length - 1)));
}

function clamp(x: number, lo: number, hi: number): number {
  if (!Number.isFinite(x)) return lo;
  return Math.min(hi, Math.max(lo, x));
}

function equalWeightTopN(
  scored: ScoredPool[],
  n: number,
): Record<string, number> {
  const k = Math.max(1, Math.floor(n));
  const top = scored.slice(0, k);
  if (top.length === 0) return {};
  const w = 1 / top.length;
  const out: Record<string, number> = {};
  for (const item of top) {
    out[item.pool.poolId] = w;
  }
  return out;
}

function waterFill(
  scored: ScoredPool[],
  stakeAero: number,
  stakeUsd: number,
  opts?: { maxWeight?: number; minWeight?: number; maxPools?: number },
): Record<string, number> {
  const maxPools = Math.max(1, Math.floor(opts?.maxPools ?? 25));
  const cands = scored.slice(0, maxPools);
  if (cands.length === 0 || stakeAero <= 0) return {};

  const effMaxW =
    stakeUsd < 2_500
      ? 1.0
      : stakeUsd < 6_500
        ? 0.5
        : clamp(opts?.maxWeight ?? 0.34, 0.05, 1.0);
  const capX = stakeAero * effMaxW;
  const minX = stakeAero * clamp(opts?.minWeight ?? 0.015, 0, 0.25);

  let lo = 1e-9;
  let hi = Math.max(1e-6, ...cands.map((c) => c.score));
  for (let iter = 0; iter < 65; iter++) {
    const mid = 0.5 * (lo + hi);
    let totX = 0;
    for (const c of cands) {
      const x = Math.min(
        capX,
        c.pool.totalVotesAero * Math.max(0, Math.sqrt(c.score / mid) - 1),
      );
      totX += x;
    }
    if (totX > stakeAero) lo = mid;
    else hi = mid;
  }
  const mu = 0.5 * (lo + hi);
  const out: Record<string, number> = {};
  let total = 0;
  for (const c of cands) {
    const x = Math.min(
      capX,
      c.pool.totalVotesAero * Math.max(0, Math.sqrt(c.score / mu) - 1),
    );
    if (x >= minX && x > 0) {
      out[c.pool.poolId] = x;
      total += x;
    }
  }
  if (total <= 0) {
    const k = stakeUsd < 2_500 ? 1 : stakeUsd < 6_500 ? 2 : 3;
    return equalWeightTopN(cands, k);
  }
  for (const pid of Object.keys(out)) {
    out[pid] /= total;
  }
  return out;
}

function compileSandboxed<T>(argNames: string[], body: string, label: string): T {
  try {
    const fn = new Function(
      ...argNames,
      ...SHADOW_GLOBALS,
      `"use strict";\n${body}`,
    );
    return ((...args: unknown[]) => fn(...args)) as unknown as T;
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    throw new Error(`[Filter "${label}" syntax error] ${msg}`);
  }
}

function compilePipeline(
  filters: StrategyFilter[],
  allocator: AllocatorConfig,
): CompiledPipeline {
  const enabledIds = new Set<string>();
  const gates: Array<{ name: string; fn: CompiledGate }> = [];
  const scorers: Array<{ name: string; fn: CompiledScore }> = [];

  for (const f of filters) {
    if (!f.enabled) continue;
    enabledIds.add(f.id);
    if (f.kind === 'gate') {
      gates.push({
        name: f.name,
        fn: compileSandboxed<CompiledGate>(['pool', 'ctx'], f.code, f.name),
      });
    } else {
      scorers.push({
        name: f.name,
        fn: compileSandboxed<CompiledScore>(
          ['pool', 'score', 'ctx'],
          f.code,
          f.name,
        ),
      });
    }
  }

  const compiledAlloc = compileSandboxed<CompiledAlloc>(
    ['scored', 'ctx'],
    allocator.code,
    'Allocator',
  );

  return { enabledIds, gates, scorers, allocator: compiledAlloc };
}

function evaluateDayWithPipeline(
  payload: FilterDayPayload,
  pipeline: CompiledPipeline,
): Record<string, number> {
  const ctx: FilterContext = {
    asOfDay: payload.asOfDay,
    aeroPriceUsd: payload.aeroPriceUsd,
    stakeAero: payload.stakeAero,
    stakeUsd: payload.stakeUsd,
    topN: payload.topN,
    lockDays: payload.lockDays,
    weekdaysAhead: payload.weekdaysAhead,
    weekendDaysAhead: payload.weekendDaysAhead,
    isEnabled: (id) => pipeline.enabledIds.has(id),
    median,
    mean,
    stdev,
    clamp,
    equalWeightTopN,
    waterFill: (scored, opts) =>
      waterFill(scored, payload.stakeAero, payload.stakeUsd, opts),
  };

  const scored: ScoredPool[] = [];
  for (const pool of payload.pools) {
    let passed = true;
    for (const g of pipeline.gates) {
      let keep: unknown;
      try {
        keep = g.fn(pool, ctx);
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        throw new Error(`[Filter "${g.name}" runtime error] ${msg}`);
      }
      if (!keep) {
        passed = false;
        break;
      }
    }
    if (!passed) continue;

    let score = pool.latestNetAprPct;
    for (const s of pipeline.scorers) {
      let next: unknown;
      try {
        next = s.fn(pool, score, ctx);
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        throw new Error(`[Filter "${s.name}" runtime error] ${msg}`);
      }
      if (typeof next !== 'number') {
        throw new Error(
          `[Filter "${s.name}"] must return a number (got ${typeof next})`,
        );
      }
      score = next;
    }

    if (Number.isFinite(score) && score > 0) {
      scored.push({ pool, score });
    }
  }

  scored.sort((a, b) => b.score - a.score);
  if (scored.length === 0) return {};

  let rawWeights: unknown;
  try {
    rawWeights = pipeline.allocator(scored, ctx);
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    throw new Error(`[Allocator runtime error] ${msg}`);
  }
  if (!rawWeights || typeof rawWeights !== 'object' || Array.isArray(rawWeights)) {
    throw new Error('[Allocator] must return a { [poolId]: weight } object');
  }

  const clean: Record<string, number> = {};
  for (const [pid, w] of Object.entries(rawWeights as Record<string, unknown>)) {
    if (typeof w === 'number' && Number.isFinite(w) && w > 0) {
      clean[pid] = w;
    }
  }
  return clean;
}

function writeWasmBytes(exports: WasmExports, bytes: Uint8Array): number {
  const ptr = exports.wasm_alloc(bytes.length);
  new Uint8Array(exports.memory.buffer, ptr, bytes.length).set(bytes);
  return ptr;
}

function readWasmResult(exports: WasmExports): string {
  const ptr = exports.wasm_result_ptr();
  const len = exports.wasm_result_len();
  return decoder.decode(new Uint8Array(exports.memory.buffer, ptr, len));
}

function setCallbackResponse(exports: WasmExports, text: string): void {
  const bytes = encoder.encode(text);
  const ptr = writeWasmBytes(exports, bytes);
  exports.wasm_set_callback_response(ptr, bytes.length);
  exports.wasm_dealloc(ptr, bytes.length);
}

async function ensureWasm(wasmUrl: string): Promise<WasmExports> {
  if (wasmExports) return wasmExports;
  const resp = await fetch(wasmUrl);
  if (!resp.ok) {
    throw new Error(
      `Failed to load browser WASM engine (${wasmUrl}: HTTP ${resp.status}). Run "npm run build:wasm".`,
    );
  }
  const bytes = await resp.arrayBuffer();
  const { instance } = await WebAssembly.instantiate(bytes, {
    env: {
      js_vote_day: (reqPtr: number, reqLen: number): number => {
        if (!wasmExports || !activePipeline) return 1;
        try {
          const jsonStr = decoder.decode(
            new Uint8Array(wasmExports.memory.buffer, reqPtr, reqLen),
          );
          const payload = JSON.parse(jsonStr) as FilterDayPayload;
          const weights = evaluateDayWithPipeline(payload, activePipeline);
          setCallbackResponse(wasmExports, JSON.stringify(weights));
          return 0;
        } catch (err) {
          const msg = err instanceof Error ? err.message : String(err);
          setCallbackResponse(wasmExports, msg);
          return 1;
        }
      },
    },
  });
  wasmExports = instance.exports as unknown as WasmExports;
  return wasmExports;
}

type WorkerRequest =
  | { id: number; type: 'init'; wasmUrl: string; snapshotBytes: ArrayBuffer }
  | {
      id: number;
      type: 'backtest';
      wasmUrl: string;
      filters: StrategyFilter[];
      allocator: AllocatorConfig;
      request: unknown;
    }
  | {
      id: number;
      type: 'recommend';
      wasmUrl: string;
      filters: StrategyFilter[];
      allocator: AllocatorConfig;
      request: unknown;
    };

self.onmessage = async (event: MessageEvent<WorkerRequest>) => {
  const msg = event.data;
  const started = performance.now();
  try {
    const exports = await ensureWasm(msg.wasmUrl);
    if (msg.type === 'init') {
      const bytes = new Uint8Array(msg.snapshotBytes);
      const ptr = writeWasmBytes(exports, bytes);
      const rc = exports.wasm_load_snapshot(ptr, bytes.length);
      exports.wasm_dealloc(ptr, bytes.length);
      const out = JSON.parse(readWasmResult(exports)) as {
        ok?: boolean;
        error?: string;
      };
      if (rc !== 0) {
        throw new Error(out.error ?? 'Failed to load snapshot into WASM');
      }
      snapshotLoaded = true;
      self.postMessage({
        id: msg.id,
        ok: true,
        data: out,
        elapsedMs: Math.round(performance.now() - started),
      });
      return;
    }

    if (!snapshotLoaded) {
      throw new Error('Snapshot not initialized in WASM Worker');
    }

    activePipeline = compilePipeline(msg.filters, msg.allocator);
    const reqBytes = encoder.encode(JSON.stringify(msg.request));
    const ptr = writeWasmBytes(exports, reqBytes);
    const rc =
      msg.type === 'backtest'
        ? exports.wasm_run_backtest(ptr, reqBytes.length)
        : exports.wasm_build_recommendation(ptr, reqBytes.length);
    exports.wasm_dealloc(ptr, reqBytes.length);
    activePipeline = null;

    const parsed = JSON.parse(readWasmResult(exports)) as { error?: string };
    if (rc !== 0) {
      throw new Error(parsed.error ?? 'WASM execution failed');
    }
    self.postMessage({
      id: msg.id,
      ok: true,
      data: parsed,
      elapsedMs: Math.round(performance.now() - started),
    });
  } catch (err) {
    activePipeline = null;
    self.postMessage({
      id: msg.id,
      ok: false,
      error: err instanceof Error ? err.message : String(err),
      elapsedMs: Math.round(performance.now() - started),
    });
  }
};
