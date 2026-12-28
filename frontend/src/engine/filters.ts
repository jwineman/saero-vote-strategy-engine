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

export const DEFAULT_EQUAL_WEIGHT_CODE = `// Config — tweak these numbers to test different combos
const poolCount = ctx.topN; // Number of top pools to split votes across (or set a fixed number like 3)

return ctx.equalWeightTopN(scored, poolCount);`;

export const DEFAULT_WATERFILL_CODE = `// Config — tweak these numbers to test different combos
const maxWeightPerPool = 0.34; // Max 34% of your votes in any single pool
const minWeightPerPool = 0.015; // Skip pools under 1.5% weight
const maxPoolsConsidered = 25; // Only optimize across the top 25 pools

return ctx.waterFill(scored, {
  maxWeight: maxWeightPerPool,
  minWeight: minWeightPerPool,
  maxPools: maxPoolsConsidered,
});`;

export const DEFAULT_FILTERS: StrategyFilter[] = [
  {
    id: 'liquidity_floor',
    name: 'Liquidity & Depth Floor',
    description:
      'Requires >=$50k TVL and >=200k votes to block microcap bribe traps. Optionally excludes LP-emission-capped gauges.',
    kind: 'gate',
    enabled: true,
    builtIn: true,
    code: `// Config — tweak these numbers to test different combos
const minTvlUsd = 50_000; // Minimum pool TVL in USD ($50k)
const minVotesAero = 200_000; // Minimum total sAERO votes on the gauge (200k)
const requireUncappedGauge = false; // Optional: exclude gauges at their LP AERO emission cap (voters still earn Exchange Revenue)

if (requireUncappedGauge && pool.isCapped) return false;
return pool.tvlUsd >= minTvlUsd && pool.totalVotesAero >= minVotesAero;`,
  },
  {
    id: 'spike_capped_median',
    name: '7-Day Spike-Capped Mean (40%)',
    description:
      'Caps daily Net APR at 40% and takes the 7-day mean — stronger next-47h predictor and lower volatility than median.',
    kind: 'score',
    enabled: true,
    builtIn: true,
    code: `// Config — tweak these numbers to test different combos
const maxDailyAprPct = 40; // Cap each day's Net APR at 40% before taking the mean

if (pool.aprs7d.length === 0) return 0;
const cappedDays = pool.aprs7d.map((apr) => Math.min(apr, maxDailyAprPct));
return ctx.mean(cappedDays);`,
  },
  {
    id: 'wall_street_calendar',
    name: 'Wall-Street Equity Calendar',
    description:
      'Scores tokenized US-stock pools (*c) on Mon–Fri means and trims them entering Sat/Sun lockups.',
    kind: 'score',
    enabled: true,
    builtIn: true,
    code: `// Config — tweak these numbers to test different combos
const weekendHaircut = 0.5; // Trim tokenized stock (*c) scores by 50% on Sat/Sun days
const minWeekdaySamples = 3; // Require at least 3 trailing Mon–Fri days for the weekday mean
const dailyAprCapPct = 40; // Daily APR cap when the 7-Day Mean filter is active

if (!pool.isTokenizedStock) return score;

const cap = ctx.isEnabled('spike_capped_median') ? dailyAprCapPct : Infinity;
const weekdayAprs = pool.weekdayAprs10d.map((apr) => Math.min(apr, cap));
const baseScore =
  weekdayAprs.length >= minWeekdaySamples ? ctx.mean(weekdayAprs) : score;

const weekendWeight = 1 - weekendHaircut;
const calendarMultiplier =
  (ctx.weekdaysAhead + ctx.weekendDaysAhead * weekendWeight) / ctx.lockDays;

return baseScore * calendarMultiplier;`,
  },
  {
    id: 'volatility_penalty',
    name: 'Volatility Penalty (CV)',
    description:
      'Applies a scale-free coefficient-of-variation penalty (stdev / mean) instead of raw stdev.',
    kind: 'score',
    enabled: true,
    builtIn: true,
    code: `// Config — tweak these numbers to test different combos
const volatilityPenaltyWeight = 0.25; // Multiply score by max(0, 1 - weight * (stdev / mean))
const dailyAprCapPct = 40; // Daily APR cap when the 7-Day Mean filter is active

const cap = ctx.isEnabled('spike_capped_median') ? dailyAprCapPct : Infinity;
const useWeekdaySeries =
  pool.isTokenizedStock &&
  pool.weekdayAprs10d.length >= 3 &&
  ctx.isEnabled('wall_street_calendar');

const rawSeries = useWeekdaySeries ? pool.weekdayAprs10d : pool.aprs7d;
const cappedSeries = rawSeries.map((apr) => Math.min(apr, cap));
const avg = ctx.mean(cappedSeries);
const cv = avg > 0 ? ctx.stdev(cappedSeries) / avg : 0;

return score * Math.max(0, 1 - volatilityPenaltyWeight * cv);`,
  },
  {
    id: 'crowding_fade',
    name: 'Crowding Fade (3d + 7d Inflow)',
    description:
      'Fades 3-day vote surges and guards against 7-day crowding inflows without boosting dying outflow pools.',
    kind: 'score',
    enabled: true,
    builtIn: true,
    code: `// Config — tweak these numbers to test different combos
const threeDayFadeStrength = 0.2; // Fade 3-day vote surges (higher = stronger fade)
const sevenDayInflowGuard = 0.15; // Guard against 7-day vote inflows (inflow-only)
const min3dRatio = 0.25; // Lower clamp on 3d vote ratio
const maxRatio = 4.0; // Upper clamp on 3d & 7d vote ratios

let adjustedScore = score;

if (pool.voteRatio3d) {
  const ratio3d = ctx.clamp(pool.voteRatio3d, min3dRatio, maxRatio);
  adjustedScore *= Math.exp(-threeDayFadeStrength * Math.log(ratio3d));
}

if (pool.voteRatio7d) {
  const inflow7d = ctx.clamp(pool.voteRatio7d, 1.0, maxRatio);
  adjustedScore *= Math.exp(-sevenDayInflowGuard * Math.log(inflow7d));
}

return adjustedScore;`,
  },
  {
    id: 'smart_money_40a',
    name: '40acres Conviction Boost (Opt-In)',
    description:
      'Alpha v2 overlay: boosts pools where 40acres holds a high vote share (+Sharpe & large-fleet APR).',
    kind: 'score',
    enabled: false,
    builtIn: true,
    code: `// Config — tweak these numbers to test different combos
const convictionBoostStrength = 1.5; // Multiplier on 40acres's vote share
const maxShareCounted = 0.35; // Cap counted 40acres share at 35% of the gauge

const cappedShare = Math.min(pool.fortyAcresShare, maxShareCounted);
return score * (1 + convictionBoostStrength * cappedShare);`,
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
    code: `// Config — tweak this value to test different combos
const blockedSymbol = 'MEME'; // Exclude any pool whose symbol contains this text

return !pool.symbol.toUpperCase().includes(blockedSymbol.toUpperCase());`,
  },
  {
    label: 'Gate: Blue-Chip TVL Only',
    kind: 'gate',
    name: 'High TVL Gate ($500k+)',
    description: 'Only allow deeper pools with at least $500k TVL.',
    code: `// Config — tweak this number to test different combos
const minTvlUsd = 500_000; // Minimum pool TVL in USD ($500k)

return pool.tvlUsd >= minTvlUsd;`,
  },
  {
    label: 'Score: Bribe Bonus',
    kind: 'score',
    name: 'Active Bribe Tilt',
    description: 'Small bonus when a gauge has active bribe incentives.',
    code: `// Config — tweak this number to test different combos
const bribeBonusWeight = 0.1; // Up to +10% bonus for 100%-bribe gauges

const totalRewardsUsd = Math.max(pool.feeUsd + pool.bribeUsd, 1);
const bribeShare = pool.bribeUsd / totalRewardsUsd;
return score * (1 + bribeBonusWeight * bribeShare);`,
  },
  {
    label: 'Score: Fee Velocity & Acceleration Tilt',
    kind: 'score',
    name: 'Fee Velocity Tilt',
    description: 'Mildly boosts Slipstream V3 pools with elevated fee-to-TVL velocity and 1d/7d fee acceleration.',
    code: `// Config — tweak these numbers to test different combos
const velocityWeight = 0.05; // Bonus for elevated 1d fee / TVL velocity
const accelWeight = 0.05; // Bonus when 1d fees exceed trailing 7d median
const maxAccel = 3.0; // Cap acceleration ratio to avoid single-day spike chasing

const accel = pool.feeAccel1d7d != null ? ctx.clamp(pool.feeAccel1d7d, 0.5, maxAccel) : 1.0;
const velBoost = 1 + velocityWeight * Math.min(pool.feeToTvl1d * 100, 2.0);
const accelBoost = 1 + accelWeight * (accel - 1.0);
return score * velBoost * accelBoost;`,
  },
  {
    label: 'Score: Mid-Cap Sweet Spot',
    kind: 'score',
    name: 'Mid-Cap Vote Bonus',
    description: 'Slightly favors under-crowded 250k–5M vote gauges.',
    code: `// Config — tweak these numbers to test different combos
const minVotesAero = 250_000; // Lower bound of mid-cap sweet spot (250k votes)
const maxVotesAero = 5_000_000; // Upper bound of mid-cap sweet spot (5M votes)
const bonusMultiplier = 1.05; // +5% score boost inside the sweet spot

const inSweetSpot =
  pool.totalVotesAero >= minVotesAero &&
  pool.totalVotesAero <= maxVotesAero;

return inSweetSpot ? score * bonusMultiplier : score;`,
  },
];

/**
 * Legacy built-in default code snippets from before configurable top-of-file variables
 * were introduced. Used strictly to seamlessly upgrade unmodified stored filters in
 * `localStorage` without touching any user-edited custom code.
 */
const LEGACY_BUILTIN_CODE: Record<string, string> = {
  __equal_weight__: `// Equal-weight across the Top N highest-scoring pools
return ctx.equalWeightTopN(scored, ctx.topN);`,
  __water_fill__: `// Concave KKT WaterFill by pool vote depth (best for 250k+ fleets)
return ctx.waterFill(scored, {
  maxWeight: 0.34,
  minWeight: 0.015,
  maxPools: 25,
});`,
  liquidity_floor: `// Keep liquid, uncapped gauges with sufficient vote depth
return !pool.isCapped && pool.tvlUsd >= 50_000 && pool.totalVotesAero >= 200_000;`,
  spike_capped_median: `// Base yield: 7-day median Net APR capped at 40%
if (pool.aprs7d.length === 0) return 0;
return ctx.median(pool.aprs7d.map((a) => Math.min(a, 40)));`,
  wall_street_calendar: `// Tokenized stocks (*c): use trailing Mon–Fri median & haircut upcoming weekends
if (!pool.isTokenizedStock) return score;
const cap = ctx.isEnabled('spike_capped_median') ? 40 : Infinity;
const wd = pool.weekdayAprs10d.map((a) => Math.min(a, cap));
const base = wd.length >= 3 ? ctx.median(wd) : score;
const calMult = (ctx.weekdaysAhead + ctx.weekendDaysAhead * 0.5) / ctx.lockDays;
return base * calMult;`,
  volatility_penalty: `// Penalize unstable fee-spike pools using trailing APR stdev
const cap = ctx.isEnabled('spike_capped_median') ? 40 : Infinity;
const useWeekday =
  pool.isTokenizedStock &&
  pool.weekdayAprs10d.length >= 3 &&
  ctx.isEnabled('wall_street_calendar');
const series = (useWeekday ? pool.weekdayAprs10d : pool.aprs7d).map((a) =>
  Math.min(a, cap),
);
return score - 0.25 * ctx.stdev(series);`,
  crowding_fade: `// Fade 3d vote surges and guard against slow 7d crowding inflows
let s = score;
if (pool.voteRatio3d) {
  s *= Math.exp(-0.20 * Math.log(ctx.clamp(pool.voteRatio3d, 0.25, 4.0)));
}
if (pool.voteRatio7d) {
  s *= Math.exp(-0.15 * Math.log(ctx.clamp(pool.voteRatio7d, 1.0, 4.0)));
}
return s;`,
  smart_money_40a: `// Boost pools with high prior-day 40acres ownership share (zero look-ahead)
return score * (1 + 1.5 * Math.min(pool.fortyAcresShare, 0.35));`,
};

function migrateLegacyFilterCode(id: string, code: string): string {
  const legacy = LEGACY_BUILTIN_CODE[id];
  if (legacy && code.trim() === legacy.trim()) {
    const def = DEFAULT_FILTERS.find((d) => d.id === id);
    if (def) return def.code;
  }
  return code;
}

function migrateLegacyAllocatorCode(
  preset: AllocatorPreset,
  code: string,
): string {
  const trimmed = code.trim();
  if (
    preset === 'equal_weight' &&
    trimmed === LEGACY_BUILTIN_CODE.__equal_weight__.trim()
  ) {
    return DEFAULT_EQUAL_WEIGHT_CODE;
  }
  if (
    preset === 'water_fill' &&
    trimmed === LEGACY_BUILTIN_CODE.__water_fill__.trim()
  ) {
    return DEFAULT_WATERFILL_CODE;
  }
  return code;
}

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
      const validFilters: StrategyFilter[] = parsed.filters
        .filter(
          (f): f is StrategyFilter =>
            Boolean(
              f &&
                typeof f.id === 'string' &&
                typeof f.name === 'string' &&
                (f.kind === 'gate' || f.kind === 'score') &&
                typeof f.enabled === 'boolean' &&
                typeof f.code === 'string',
            ),
        )
        .map((f) => ({
          ...f,
          code: migrateLegacyFilterCode(f.id, f.code),
        }));
      if (validFilters.length > 0) {
        const preset: AllocatorPreset =
          parsed.allocator.preset === 'water_fill'
            ? 'water_fill'
            : 'equal_weight';
        return {
          version: 1,
          filters: validFilters,
          allocator: {
            preset,
            code: migrateLegacyAllocatorCode(preset, parsed.allocator.code),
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
