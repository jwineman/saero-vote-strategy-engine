export type CompoundingMode = 'payout_usdc' | 'compound_aero';

export type StrategySpec =
  | { kind: 'trailing_apr'; top_n: number }
  | { kind: 'post_dilution_yield'; top_n: number }
  | {
      kind: 'persistent_organic_fee';
      top_n: number;
      lookback_days: number;
      filter_spikes: boolean;
    }
  | { kind: 'low_beta_core'; top_n: number; min_tvl_usd: number }
  | {
      kind: 'default_strategy';
      top_n: number;
      lookback_days: number;
      apr_cap_pct: number;
      vol_penalty: number;
      vote_flow_beta: number;
      vote_flow_7d_inflow_beta?: number;
      calendar_stock_haircut?: number;
      lock_days?: number;
      min_tvl_usd: number;
      min_votes_aero: number;
    }
  | {
      kind: 'water_fill_persistent';
      lookback_days: number;
      apr_cap_pct: number;
      vol_penalty: number;
      vote_flow_beta: number;
      vote_flow_7d_inflow_beta?: number;
      calendar_stock_haircut?: number;
      lock_days?: number;
      min_tvl_usd: number;
      min_votes_aero: number;
      max_weight_per_pool?: number;
      min_weight?: number;
      max_pools?: number;
    };

export type ObservedVoterId =
  | { kind: 'forty_acres' }
  | { kind: 'autopilot' }
  | { kind: 'wallet'; address: string; label: string };

export type CompetitorSpec =
  | {
      kind: 'simulated';
      id: string;
      label: string;
      policy: StrategySpec;
      tranches: number;
      cooldown_hours: number;
      compounding: CompoundingMode;
      protocol_fee: number;
    }
  | {
      kind: 'observed';
      id: string;
      label: string;
      voter: ObservedVoterId;
      compounding: CompoundingMode;
      protocol_fee: number;
    };

export interface LiquidationModel {
  apply_amm_slippage: boolean;
  gas_per_claim_usd: number;
  use_deepest_token_tvl: boolean;
}

export interface BacktestRequest {
  initial_aero: number;
  start_day: number | null;
  end_day: number | null;
  liquidation: LiquidationModel;
  competitors: CompetitorSpec[];
}

export interface DayResult {
  day: number;
  iso_date: string;
  aero_balance: number;
  usdc_claimed_cumulative: number;
  day_revenue_usd: number;
  annualized_apr_pct: number;
  allocations: Record<string, number>;
}

export interface CompetitorMetrics {
  realized_apr_pct: number;
  total_revenue_usd: number;
  final_aero_balance: number;
  apr_volatility_pct: number;
  days_evaluated: number;
}

export interface CompetitorResult {
  id: string;
  label: string;
  metrics: CompetitorMetrics;
  series: DayResult[];
}

export interface BacktestApiResponse {
  start_day: number;
  end_day: number;
  competitors: CompetitorResult[];
  pool_symbols: Record<string, string>;
}

export interface HealthResponse {
  status: string;
  market_days: number;
  voter_days: number;
  start_date: string | null;
  end_date: string | null;
  observed_voters: ObservedVoterId[];
}

export interface AuditReport {
  days_scanned: number;
  findings: Array<{ kind: string; [key: string]: unknown }>;
}

export type NftCustody = 'wallet' | 'forty_acres';

export interface LiveNftState {
  token_id: number;
  custody: NftCustody;
  holder_address: string | null;
  voting_power_aero: number;
  total_allocated_aero: number;
  last_allocated_ts: number | null;
  cooldown_secs: number | null;
  cooldown_unlock_ts: number | null;
  is_unlocked_now: boolean;
  current_allocations: Record<string, number>;
}

export interface WalletNftsResponse {
  wallet: string;
  as_of_ts: number;
  cached?: boolean;
  nfts: LiveNftState[];
  pool_symbols: Record<string, string>;
}

export interface RecommendApiRequest {
  token_id?: number;
  stake_aero?: number;
  current_allocations?: Record<string, number>;
  strategy?: StrategySpec;
  liquidation?: LiquidationModel;
  use_live_votes?: boolean;
}

export interface RecommendedPoolRow {
  pool_id: string;
  symbol: string;
  kind: 'slipstream_v3' | 'volatile_v2' | 'stable_v2';
  fee_tier_bps: number;
  tvl_usd: number;
  total_votes_aero: number;
  current_weight_pct: number;
  target_weight_pct: number;
  delta_weight_pct: number;
  est_net_apr_pct: number;
  est_gross_apr_pct: number;
  median_7d_net_apr_pct: number;
  apr_7d_series: number[];
  vote_flow_3d_pct: number | null;
}

export interface RejectedPoolRow {
  pool_id: string;
  symbol: string;
  latest_net_apr_pct: number;
  tvl_usd: number;
  total_votes_aero: number;
  vote_flow_3d_pct: number | null;
  reason: string;
}

export interface VoteRecommendation {
  as_of_day: string;
  aero_price_usd: number;
  stake_aero: number;
  stake_usd: number;
  strategy: StrategySpec;
  used_live_votes: boolean;
  lock_days?: number;
  weekend_days_in_lockup?: number;
  est_portfolio_net_apr_pct: number;
  est_portfolio_gross_apr_pct: number;
  observed_40a_apr_pct: number | null;
  delta_vs_40a_apr_pct: number | null;
  delta_vs_40a_usd_yr: number | null;
  target_pools: RecommendedPoolRow[];
  exit_pools: RecommendedPoolRow[];
  rejected_spikes: RejectedPoolRow[];
}

export interface PoolMiningRow {
  day: string;
  pool_id: string;
  symbol: string;
  kind: 'slipstream_v3' | 'volatile_v2' | 'stable_v2';
  fee_tier_bps: number;
  tvl_usd: number;
  total_votes_aero: number;
  fee_usd: number;
  bribe_usd: number;
  latest_net_apr_pct: number;
  median_7d_net_apr_pct: number;
  apr_7d_stdev_pct: number;
  apr_7d_series: number[];
  vote_flow_3d_pct: number | null;
  forty_acres_weight_pct: number;
  autopilot_weight_pct: number;
}

export const DEFAULT_STAKE_AERO = 10_000;

/**
 * Recommends `(top_n, tranches)` for a given `sAERO` voting power to balance
 * claim-gas drag (small stacks) against mid-cap self-dilution (large stacks).
 */
export function recommendedScaleParams(stakeAero: number): {
  top_n: number;
  tranches: number;
} {
  if (stakeAero < 6_000) return { top_n: 1, tranches: 1 };
  if (stakeAero < 15_000) return { top_n: 2, tranches: 1 };
  if (stakeAero < 50_000) return { top_n: 3, tranches: 1 };
  if (stakeAero < 150_000) return { top_n: 4, tranches: 1 };
  if (stakeAero < 400_000) return { top_n: 6, tranches: 3 };
  if (stakeAero < 800_000) return { top_n: 8, tranches: 3 };
  return { top_n: 12, tranches: 3 };
}

export const DEFAULT_COOLDOWN_HOURS = 47;
export const DEFAULT_LOCK_DAYS = 2;

export const DEFAULT_STRATEGY: StrategySpec = {
  kind: 'default_strategy',
  top_n: 3,
  lookback_days: 7,
  apr_cap_pct: 40,
  vol_penalty: 0.25,
  vote_flow_beta: 0.2,
  vote_flow_7d_inflow_beta: 0.15,
  calendar_stock_haircut: 0.5,
  lock_days: DEFAULT_LOCK_DAYS,
  min_tvl_usd: 50_000,
  min_votes_aero: 200_000,
};

export const DEFAULT_WATERFILL_STRATEGY: StrategySpec = {
  kind: 'water_fill_persistent',
  lookback_days: 7,
  apr_cap_pct: 40,
  vol_penalty: 0.25,
  vote_flow_beta: 0.2,
  vote_flow_7d_inflow_beta: 0.15,
  calendar_stock_haircut: 0.5,
  lock_days: DEFAULT_LOCK_DAYS,
  min_tvl_usd: 50_000,
  min_votes_aero: 200_000,
  max_weight_per_pool: 0.34,
  min_weight: 0.015,
  max_pools: 25,
};

export const COMPETITOR_PALETTE = [
  '#10b981', // emerald
  '#f97316', // orange
  '#3b82f6', // blue
  '#8b5cf6', // violet
  '#ec4899', // pink
  '#06b6d4', // cyan
] as const;

export function getCompetitorColor(id: string, idx: number): string {
  if (id === 'forty_acres') return '#f97316'; // orange
  if (id === 'autopilot') return '#3b82f6'; // blue
  return COMPETITOR_PALETTE[idx % COMPETITOR_PALETTE.length];
}

function formatCompactUsd(usd: number): string {
  if (usd >= 1_000_000) {
    const m = usd / 1_000_000;
    return `$${Number.isInteger(m) ? m : m.toFixed(1)}M`;
  }
  if (usd >= 1_000) {
    const k = usd / 1_000;
    return `$${Number.isInteger(k) ? k : k.toFixed(0)}k`;
  }
  return `$${usd}`;
}

function formatFeeBps(bps: number): string | null {
  if (bps <= 0) return null;
  const pct = bps / 100;
  return `${Number.isInteger(pct) ? pct : pct.toFixed(1)}% fee`;
}

/**
 * Deterministically derives a competitor's display label purely from its
 * strategy/voter parameters.
 */
export function formatCompetitorLabel(spec: CompetitorSpec): string {
  const mode = spec.compounding === 'compound_aero' ? 'Compound AERO' : 'USDC';
  const fee = formatFeeBps(spec.protocol_fee);

  if (spec.kind === 'observed') {
    const base =
      spec.voter.kind === 'forty_acres'
        ? '40acres'
        : spec.voter.kind === 'autopilot'
          ? 'Autopilot'
          : spec.voter.label;
    const extras = [
      'Observed',
      spec.compounding === 'compound_aero' ? mode : null,
      fee,
    ].filter((x): x is string => x !== null);
    return `${base} (${extras.join(', ')})`;
  }

  let policyLabel: string;
  switch (spec.policy.kind) {
    case 'post_dilution_yield':
      policyLabel = `Post-Dilution Top ${spec.policy.top_n}`;
      break;
    case 'trailing_apr':
      policyLabel = `Trailing APR Top ${spec.policy.top_n}`;
      break;
    case 'persistent_organic_fee':
      policyLabel = `Organic Fee Top ${spec.policy.top_n} ${spec.policy.lookback_days}d${spec.policy.filter_spikes ? ' Filtered' : ''}`;
      break;
    case 'low_beta_core':
      policyLabel = `Low-Beta Core Top ${spec.policy.top_n} ${formatCompactUsd(spec.policy.min_tvl_usd)}+`;
      break;
    case 'default_strategy':
      return 'Wingman';
    case 'water_fill_persistent':
      return 'Wingman WaterFill';
  }

  const cadence = `${spec.tranches}T/${spec.cooldown_hours}h`;
  const details = [mode, fee].filter((x): x is string => x !== null).join(', ');
  return `${policyLabel} ${cadence} (${details})`;
}
