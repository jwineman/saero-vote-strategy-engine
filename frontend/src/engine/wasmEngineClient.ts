import type {
  BacktestApiResponse,
  CompoundingMode,
  LiquidationModel,
  VoteRecommendation,
} from '../types';
import type { AllocatorConfig, StrategyFilter } from './filters';

const WORKER_TIMEOUT_MS = 2_500;
const WASM_URL = '/wingman_wasm.wasm';

interface PendingCall {
  resolve: (val: { data: unknown; elapsedMs: number }) => void;
  reject: (err: Error) => void;
  timer: number;
}

class WasmEngineClient {
  private worker: Worker | null = null;
  private snapshotCache: ArrayBuffer | null = null;
  private initPromise: Promise<void> | null = null;
  private liveVotesCache: { asOfTs: number; votes: Record<string, number> } | null = null;
  private nextId = 1;
  private pending = new Map<number, PendingCall>();

  private spawnWorker(): Worker {
    const w = new Worker(new URL('./strategyWorker.ts', import.meta.url), {
      type: 'module',
    });
    w.onmessage = (e: MessageEvent<{ id: number; ok: boolean; data?: unknown; error?: string; elapsedMs?: number }>) => {
      const { id, ok, data, error, elapsedMs } = e.data;
      const entry = this.pending.get(id);
      if (!entry) return;
      this.pending.delete(id);
      window.clearTimeout(entry.timer);
      if (ok) {
        entry.resolve({ data, elapsedMs: elapsedMs ?? 0 });
      } else {
        entry.reject(new Error(error ?? 'Local WASM worker error'));
      }
    };
    w.onerror = (e: ErrorEvent) => {
      this.resetWorker(new Error(e.message || 'WASM Worker crashed'));
    };
    this.worker = w;
    return w;
  }

  private resetWorker(reason: Error): void {
    if (this.worker) {
      this.worker.terminate();
      this.worker = null;
    }
    this.initPromise = null;
    for (const [, entry] of this.pending) {
      window.clearTimeout(entry.timer);
      entry.reject(reason);
    }
    this.pending.clear();
  }

  private postToWorker(
    payload: Record<string, unknown>,
    transfer?: Transferable[],
    timeoutMs = WORKER_TIMEOUT_MS,
  ): Promise<{ data: unknown; elapsedMs: number }> {
    const worker = this.worker ?? this.spawnWorker();
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      const timer = window.setTimeout(() => {
        this.pending.delete(id);
        this.resetWorker(
          new Error(
            `Filter execution timed out (>${timeoutMs}ms) — check your JS filters for infinite loops.`,
          ),
        );
      }, timeoutMs);
      this.pending.set(id, { resolve, reject, timer });
      if (transfer && transfer.length > 0) {
        worker.postMessage({ id, ...payload }, transfer);
      } else {
        worker.postMessage({ id, ...payload });
      }
    });
  }

  async ensureInitialized(): Promise<void> {
    if (this.initPromise) return this.initPromise;
    this.initPromise = (async () => {
      if (!this.snapshotCache) {
        const resp = await fetch('/api/snapshot');
        if (!resp.ok) {
          throw new Error(`Failed to fetch snapshot (/api/snapshot: HTTP ${resp.status})`);
        }
        this.snapshotCache = await resp.arrayBuffer();
      }
      // Clone buffer so we retain a local copy in case we ever respawn a timed-out worker.
      const copy = this.snapshotCache.slice(0);
      await this.postToWorker(
        { type: 'init', wasmUrl: WASM_URL, snapshotBytes: copy },
        [copy],
        15_000,
      );
    })();
    try {
      await this.initPromise;
    } catch (err) {
      this.initPromise = null;
      throw err;
    }
  }

  async fetchLiveVotesCached(): Promise<Record<string, number>> {
    const now = Math.floor(Date.now() / 1000);
    if (this.liveVotesCache && now - this.liveVotesCache.asOfTs < 120) {
      return this.liveVotesCache.votes;
    }
    try {
      const resp = await fetch('/api/live-votes');
      if (!resp.ok) return {};
      const parsed = (await resp.json()) as {
        as_of_ts?: number;
        votes?: Record<string, number>;
      };
      const votes = parsed.votes ?? {};
      this.liveVotesCache = { asOfTs: parsed.as_of_ts ?? now, votes };
      return votes;
    } catch {
      return {};
    }
  }

  async runLocalBacktest(params: {
    initialAero: number;
    startDay: number | null;
    endDay: number | null;
    liquidation: LiquidationModel;
    label: string;
    tranches: number;
    cooldownHours: number;
    compounding: CompoundingMode;
    protocolFee: number;
    topN: number;
    lockDays: number;
    probeMode: boolean;
    includeFortyAcres: boolean;
    includeAutopilot: boolean;
    filters: StrategyFilter[];
    allocator: AllocatorConfig;
  }): Promise<{ response: BacktestApiResponse; elapsedMs: number }> {
    await this.ensureInitialized();
    const res = await this.postToWorker({
      type: 'backtest',
      wasmUrl: WASM_URL,
      filters: params.filters,
      allocator: params.allocator,
      request: {
        initial_aero: params.initialAero,
        start_day: params.startDay,
        end_day: params.endDay,
        liquidation: params.liquidation,
        label: params.label,
        tranches: params.tranches,
        cooldown_hours: params.cooldownHours,
        compounding: params.compounding,
        protocol_fee: params.protocolFee,
        top_n: params.topN,
        lock_days: params.lockDays,
        probe_mode: params.probeMode,
        include_forty_acres: params.includeFortyAcres,
        include_autopilot: params.includeAutopilot,
      },
    });
    return {
      response: res.data as BacktestApiResponse,
      elapsedMs: res.elapsedMs,
    };
  }

  async runLocalRecommendation(params: {
    stakeAero: number;
    currentAllocations: Record<string, number>;
    liquidation: LiquidationModel;
    topN: number;
    lockDays: number;
    probeMode: boolean;
    useLiveVotes: boolean;
    filters: StrategyFilter[];
    allocator: AllocatorConfig;
  }): Promise<{ recommendation: VoteRecommendation; elapsedMs: number }> {
    await this.ensureInitialized();
    const liveVotes = params.useLiveVotes
      ? await this.fetchLiveVotesCached()
      : null;
    const res = await this.postToWorker({
      type: 'recommend',
      wasmUrl: WASM_URL,
      filters: params.filters,
      allocator: params.allocator,
      request: {
        stake_aero: params.stakeAero,
        current_allocations: params.currentAllocations,
        liquidation: params.liquidation,
        top_n: params.topN,
        lock_days: params.lockDays,
        probe_mode: params.probeMode,
        live_votes: liveVotes && Object.keys(liveVotes).length > 0 ? liveVotes : null,
      },
    });
    return {
      recommendation: res.data as VoteRecommendation,
      elapsedMs: res.elapsedMs,
    };
  }
}

export const wasmEngineClient = new WasmEngineClient();

const hot = (
  import.meta as ImportMeta & {
    hot?: { dispose: (cb: () => void) => void };
  }
).hot;
if (hot) {
  hot.dispose(() => {
    // Ensure Vite HMR updates to strategyWorker.ts respawn a fresh Web Worker.
    (wasmEngineClient as unknown as { resetWorker: (e: Error) => void }).resetWorker(
      new Error('HMR worker reload'),
    );
  });
}
