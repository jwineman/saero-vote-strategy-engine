export type FilterStageKind = 'gate' | 'score';

export interface StrategyFilter {
  id: string;
  name: string;
  description: string;
  kind: FilterStageKind;
  enabled: boolean;
  builtIn: boolean;
  /**
   * Function body executed inside the sandboxed Web Worker:
   * - `gate`:  receives `(pool, ctx)` -> returns `boolean` (`true` keeps pool)
   * - `score`: receives `(pool, score, ctx)` -> returns `number` (updated score)
   */
  code: string;
}

export type AllocatorPreset = 'equal_weight' | 'water_fill';

export interface AllocatorConfig {
  preset: AllocatorPreset;
  /**
   * Function body receiving `(scored, ctx)` where `scored` is
   * `Array<{ pool: FilterPool; score: number }>` sorted descending by `score`.
   * Returns `Record<poolId, weight>` (automatically normalized in Rust WASM).
   */
  code: string;
}

export interface FilterPipelineConfig {
  version: 1;
  filters: StrategyFilter[];
  allocator: AllocatorConfig;
}

export const DEFAULT_EQUAL_WEIGHT_CODE = `// Equal-weight across the Top N highest-scoring pools
return ctx.equalWeightTopN(scored, ctx.topN);`;

export const DEFAULT_WATERFILL_CODE = `// Concave KKT WaterFill by pool vote depth (best for 250k+ fleets)
return ctx.waterFill(scored, {
  maxWeight: 0.34,
  minWeight: 0.015,
  maxPools: 25,
});`;

export const DEFAULT_FILTERS: StrategyFilter[] = [
  {
    id: 'liquidity_floor',
    name: 'Liquidity & Depth Floor',
    description:
      'Requires >=$50k TVL, >=200k votes, and an uncapped gauge to block microcap bribe traps.',
    kind: 'gate',
    enabled: true,
    builtIn: true,
    code: `// Keep liquid, uncapped gauges with sufficient vote depth
return !pool.isCapped && pool.tvlUsd >= 50_000 && pool.totalVotesAero >= 200_000;`,
  },
  {
    id: 'spike_capped_median',
    name: '7-Day Spike-Capped Median (40%)',
    description:
      'Caps daily Net APR at 40% and takes the 7-day median so 1-day spikes and Q5 bubbles cannot trap votes.',
    kind: 'score',
    enabled: true,
    builtIn: true,
    code: `// Base yield: 7-day median Net APR capped at 40%
if (pool.aprs7d.length === 0) return 0;
return ctx.median(pool.aprs7d.map((a) => Math.min(a, 40)));`,
  },
  {
    id: 'wall_street_calendar',
    name: 'Wall-Street Equity Calendar',
    description:
      'Scores tokenized US-stock pools (*c) on Mon–Fri medians and trims them entering Sat/Sun lockups.',
    kind: 'score',
    enabled: true,
    builtIn: true,
    code: `// Tokenized stocks (*c): use trailing Mon–Fri median & haircut upcoming weekends
if (!pool.isTokenizedStock) return score;
const cap = ctx.isEnabled('spike_capped_median') ? 40 : Infinity;
const wd = pool.weekdayAprs10d.map((a) => Math.min(a, cap));
const base = wd.length >= 3 ? ctx.median(wd) : score;
const calMult = (ctx.weekdaysAhead + ctx.weekendDaysAhead * 0.5) / ctx.lockDays;
return base * calMult;`,
  },
  {
    id: 'volatility_penalty',
    name: 'Volatility Penalty',
    description:
      'Subtracts 0.25x APR standard deviation from each pool score, cutting daily swings roughly in half.',
    kind: 'score',
    enabled: true,
    builtIn: true,
    code: `// Penalize unstable fee-spike pools using trailing APR stdev
const cap = ctx.isEnabled('spike_capped_median') ? 40 : Infinity;
const useWeekday =
  pool.isTokenizedStock &&
  pool.weekdayAprs10d.length >= 3 &&
  ctx.isEnabled('wall_street_calendar');
const series = (useWeekday ? pool.weekdayAprs10d : pool.aprs7d).map((a) =>
  Math.min(a, cap),
);
return score - 0.25 * ctx.stdev(series);`,
  },
  {
    id: 'crowding_fade',
    name: 'Crowding Fade (3d + 7d Inflow)',
    description:
      'Fades 3-day vote surges and guards against 7-day crowding inflows without boosting dying outflow pools.',
    kind: 'score',
    enabled: true,
    builtIn: true,
    code: `// Fade 3d vote surges and guard against slow 7d crowding inflows
let s = score;
if (pool.voteRatio3d) {
  s *= Math.exp(-0.20 * Math.log(ctx.clamp(pool.voteRatio3d, 0.25, 4.0)));
}
if (pool.voteRatio7d) {
  s *= Math.exp(-0.15 * Math.log(ctx.clamp(pool.voteRatio7d, 1.0, 4.0)));
}
return s;`,
  },
  {
    id: 'smart_money_40a',
    name: '40acres Conviction Boost (Opt-In)',
    description:
      'Alpha v2 overlay: boosts pools where 40acres holds a high vote share (+Sharpe & large-fleet APR).',
    kind: 'score',
    enabled: false,
    builtIn: true,
    code: `// Boost pools with high prior-day 40acres ownership share (zero look-ahead)
return score * (1 + 1.5 * Math.min(pool.fortyAcresShare, 0.35));`,
  },
];

export const CUSTOM_FILTER_TEMPLATES: Array<{
  label: string;
  kind: FilterStageKind;
  name: string;
  description: string;
  code: string;
}> = [
  {
    label: 'Gate: Exclude Token / Symbol',
    kind: 'gate',
    name: 'Exclude Symbol Filter',
    description: 'Exclude pools containing a specific token ticker.',
    code: `// Exclude pools matching a symbol substring
return !pool.symbol.toUpperCase().includes('MEME');`,
  },
  {
    label: 'Gate: Blue-Chip TVL Only',
    kind: 'gate',
    name: 'High TVL Gate ($500k+)',
    description: 'Only allow deeper pools with at least $500k TVL.',
    code: `return pool.tvlUsd >= 500_000;`,
  },
  {
    label: 'Score: Bribe Bonus',
    kind: 'score',
    name: 'Active Bribe Tilt',
    description: 'Small bonus when a gauge has active bribe incentives.',
    code: `const bribeShare = pool.bribeUsd / Math.max(pool.feeUsd + pool.bribeUsd, 1);
return score * (1 + 0.1 * bribeShare);`,
  },
  {
    label: 'Score: Mid-Cap Sweet Spot',
    kind: 'score',
    name: 'Mid-Cap Vote Bonus',
    description: 'Slightly favors under-crowded 250k–5M vote gauges.',
    code: `const inSweetSpot = pool.totalVotesAero >= 250_000 && pool.totalVotesAero <= 5_000_000;
return inSweetSpot ? score * 1.05 : score;`,
  },
];

export function createDefaultPipeline(): FilterPipelineConfig {
  return {
    version: 1,
    filters: DEFAULT_FILTERS.map((f) => ({ ...f })),
    allocator: {
      preset: 'equal_weight',
      code: DEFAULT_EQUAL_WEIGHT_CODE,
    },
  };
}

export function isFilterModified(filter: StrategyFilter): boolean {
  const def = DEFAULT_FILTERS.find((d) => d.id === filter.id);
  if (!def) return true;
  return filter.code.trim() !== def.code.trim();
}

export function isAllocatorModified(alloc: AllocatorConfig): boolean {
  const def =
    alloc.preset === 'water_fill'
      ? DEFAULT_WATERFILL_CODE
      : DEFAULT_EQUAL_WEIGHT_CODE;
  return alloc.code.trim() !== def.trim();
}

const STORAGE_KEY = 'wingman.filter_pipeline.v1';

export function loadStoredPipeline(): FilterPipelineConfig {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) return createDefaultPipeline();
    const parsed = JSON.parse(raw) as Partial<FilterPipelineConfig>;
    if (
      parsed &&
      parsed.version === 1 &&
      Array.isArray(parsed.filters) &&
      parsed.allocator &&
      typeof parsed.allocator.code === 'string'
    ) {
      const validFilters: StrategyFilter[] = parsed.filters.filter(
        (f): f is StrategyFilter =>
          Boolean(
            f &&
              typeof f.id === 'string' &&
              typeof f.name === 'string' &&
              (f.kind === 'gate' || f.kind === 'score') &&
              typeof f.enabled === 'boolean' &&
              typeof f.code === 'string',
          ),
      );
      if (validFilters.length > 0) {
        return {
          version: 1,
          filters: validFilters,
          allocator: {
            preset:
              parsed.allocator.preset === 'water_fill'
                ? 'water_fill'
                : 'equal_weight',
            code: parsed.allocator.code,
          },
        };
      }
    }
  } catch {
    // ignore storage errors
  }
  return createDefaultPipeline();
}

export function saveStoredPipeline(pipeline: FilterPipelineConfig): void {
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(pipeline));
  } catch {
    // ignore storage quota errors
  }
}

export function parseImportedPipeline(rawJson: string): FilterPipelineConfig {
  const parsed = JSON.parse(rawJson) as Partial<FilterPipelineConfig>;
  if (!parsed || !Array.isArray(parsed.filters) || !parsed.allocator) {
    throw new Error('JSON must contain "filters" array and "allocator" object.');
  }
  const filters: StrategyFilter[] = parsed.filters.map((f, idx) => {
    if (
      !f ||
      typeof f.name !== 'string' ||
      (f.kind !== 'gate' && f.kind !== 'score') ||
      typeof f.code !== 'string'
    ) {
      throw new Error(`Invalid filter at index ${idx}.`);
    }
    return {
      id: typeof f.id === 'string' && f.id ? f.id : `custom_${idx}_${Date.now()}`,
      name: f.name,
      description: typeof f.description === 'string' ? f.description : 'Custom filter',
      kind: f.kind,
      enabled: Boolean(f.enabled),
      builtIn: Boolean(DEFAULT_FILTERS.some((d) => d.id === f.id)),
      code: f.code,
    };
  });
  return {
    version: 1,
    filters,
    allocator: {
      preset:
        parsed.allocator.preset === 'water_fill' ? 'water_fill' : 'equal_weight',
      code:
        typeof parsed.allocator.code === 'string' && parsed.allocator.code.trim()
          ? parsed.allocator.code
          : DEFAULT_EQUAL_WEIGHT_CODE,
    },
  };
}
