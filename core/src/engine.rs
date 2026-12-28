use crate::liquidation::{
    LiquidationModel, deepest_token_tvl_map, liquidate_reward_to_usdc, liquidate_to_usdc,
};
use crate::market::{FinalizedMarketDay, PoolDayFacts, PoolKind};
use crate::policy::{StrategySpec, VoteDecision, VotingStrategy, normalize_weights, weights_match};
use crate::types::{Bps, PoolId, UtcDay};
use crate::voter::{FinalizedVoterDay, ObservedVoterId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::num::NonZeroUsize;

const HOURS_PER_YEAR: f64 = 24.0 * 365.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompoundingMode {
    PayoutUsdc,
    CompoundAero,
}

/// Unified competitor model: both simulated strategies and real on-chain
/// autovoters flow through the exact same pure settlement pipeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CompetitorSpec {
    Simulated {
        id: String,
        label: String,
        policy: StrategySpec,
        tranches: NonZeroUsize,
        cooldown_hours: u32,
        compounding: CompoundingMode,
        protocol_fee: Bps,
        /// When `true`, an unlocked tranche skips restarting the Allocation Cooldown
        /// if the target weights match its existing allocation (within `1e-6`).
        #[serde(default)]
        hold_if_unchanged: bool,
    },
    Observed {
        id: String,
        label: String,
        voter: ObservedVoterId,
        compounding: CompoundingMode,
        protocol_fee: Bps,
    },
}

impl CompetitorSpec {
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Simulated { id, .. } | Self::Observed { id, .. } => id,
        }
    }

    #[must_use]
    pub fn label(&self) -> &str {
        match self {
            Self::Simulated { label, .. } | Self::Observed { label, .. } => label,
        }
    }
}

/// Maximum fixed-term `sAERO` stake duration (`4 years = 1,460 days`), per `app.aero.xyz/docs`.
pub const MAX_STAKE_LOCK_DAYS: f64 = 4.0 * 365.0;

/// How an `sAERO` stake's **Allocation Power** evolves over a backtest window (`app.aero.xyz/docs`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StakeLockMode {
    /// Perpetual stake: `1:1` non-decaying Allocation Power.
    #[default]
    Perpetual,
    /// Fixed-term stake (`6m`–`4y`): linear decay `AERO × (remaining / 4y)` toward `0` at maturity.
    FixedTerm { remaining_days_at_start: f64 },
}

impl StakeLockMode {
    /// Returns effective **Allocation Power** (`sAERO`) for `staked_aero` after `elapsed_days`.
    #[must_use]
    pub fn allocation_power(self, staked_aero: f64, elapsed_days: f64) -> f64 {
        if !staked_aero.is_finite() || staked_aero <= 0.0 {
            return 0.0;
        }
        match self {
            Self::Perpetual => staked_aero,
            Self::FixedTerm {
                remaining_days_at_start,
            } => {
                if !remaining_days_at_start.is_finite() {
                    return 0.0;
                }
                let rem = (remaining_days_at_start - elapsed_days.max(0.0))
                    .clamp(0.0, MAX_STAKE_LOCK_DAYS);
                staked_aero * (rem / MAX_STAKE_LOCK_DAYS)
            }
        }
    }
}

/// Which protocol era corpus to evaluate in a backtest (`v3` default).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BacktestEra {
    /// Post-merger continuous `sAERO` era (`compacted_v1.json`).
    #[default]
    V3,
    /// Legacy Aerodrome V2 counterfactual replay (`compacted_v2.json`, no observed voters).
    V2,
    /// Sequential stitched replay (`V2` leg followed by `V3` leg, resetting weights at migration).
    All,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BacktestRequest {
    pub initial_aero: f64,
    pub start_day: Option<UtcDay>,
    pub end_day: Option<UtcDay>,
    pub liquidation: LiquidationModel,
    /// Stake lock decay mode; defaults to `Perpetual` (`1:1` non-decaying Allocation Power).
    #[serde(default)]
    pub stake_lock: StakeLockMode,
    /// Protocol era corpus to evaluate; defaults to `BacktestEra::V3`.
    #[serde(default)]
    pub era: BacktestEra,
    pub competitors: Vec<CompetitorSpec>,
}

fn default_duration_hours() -> f64 {
    24.0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DayResult {
    pub day: UtcDay,
    pub iso_date: String,
    #[serde(default = "default_duration_hours")]
    pub duration_hours: f64,
    pub aero_balance: f64,
    pub usdc_claimed_cumulative: f64,
    pub day_revenue_usd: f64,
    pub annualized_apr_pct: f64,
    /// L1 overlap (`0..=100%`) between this interval's allocation weights and
    /// realized fee-stream (`TradingFee` + `Mev`) pool shares.
    #[serde(default)]
    pub fee_match_pct: f64,
    pub allocations: BTreeMap<PoolId, f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompetitorMetrics {
    pub realized_apr_pct: f64,
    pub total_revenue_usd: f64,
    pub final_aero_balance: f64,
    pub apr_volatility_pct: f64,
    /// Duration-weighted mean `fee_match_pct` (`0..=100%`) across all evaluated intervals.
    #[serde(default)]
    pub fee_match_ratio_pct: f64,
    pub days_evaluated: usize,
    #[serde(default)]
    pub rotations: usize,
    #[serde(default)]
    pub holds: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompetitorResult {
    pub id: String,
    pub label: String,
    pub metrics: CompetitorMetrics,
    pub series: Vec<DayResult>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BacktestResult {
    pub start_day: UtcDay,
    pub end_day: UtcDay,
    pub competitors: Vec<CompetitorResult>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BacktestError {
    NonPositiveInitialAero,
    NoCompetitors,
    InsufficientHistory,
}

impl fmt::Display for BacktestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonPositiveInitialAero => write!(f, "initial_aero must be positive"),
            Self::NoCompetitors => write!(f, "at least one competitor must be specified"),
            Self::InsufficientHistory => {
                write!(f, "at least 2 finalized market days are required")
            }
        }
    }
}

impl std::error::Error for BacktestError {}

/// Computes the scale-invariant **Fee-Match Ratio** (`0..=100%`):
/// `100 × Σ_i min(w_i, fee_i / Σ_j fee_j)` across `day.pools`.
#[must_use]
pub fn fee_match_pct(day: &FinalizedMarketDay, allocations: &BTreeMap<PoolId, f64>) -> f64 {
    if allocations.is_empty() {
        return 0.0;
    }
    let total_fees: f64 = day.pools.iter().map(PoolDayFacts::fee_stream_usd).sum();
    if total_fees <= 0.0 || !total_fees.is_finite() {
        return 0.0;
    }
    let overlap: f64 = day
        .pools
        .iter()
        .filter_map(|p| {
            let w = allocations.get(&p.pool_id).copied()?;
            if w <= 0.0 {
                return None;
            }
            let fee_share = p.fee_stream_usd() / total_fees;
            Some(w.min(fee_share))
        })
        .sum();
    (overlap * 100.0).clamp(0.0, 100.0)
}

/// Pure settlement shared identically by `CompetitorSpec::Simulated` and
/// `CompetitorSpec::Observed` — guarantees apples-to-apples net USD & APR math.
#[must_use]
pub fn settle_day(
    day: &FinalizedMarketDay,
    allocations: &BTreeMap<PoolId, f64>,
    stake_aero: f64,
    include_marginal_dilution: bool,
    liquidation: &LiquidationModel,
    protocol_fee: Bps,
) -> f64 {
    if stake_aero <= 0.0 || allocations.is_empty() {
        return 0.0;
    }

    let pools_by_id: HashMap<&PoolId, &PoolDayFacts> =
        day.pools.iter().map(|p| (&p.pool_id, p)).collect();
    let token_tvls = deepest_token_tvl_map(&day.pools);

    let mut total_net_usd = 0.0_f64;
    for (pool_id, &weight) in allocations {
        if weight <= 0.0 {
            continue;
        }
        let Some(pool) = pools_by_id.get(pool_id) else {
            continue;
        };
        let votes = stake_aero * weight;
        let denom = if include_marginal_dilution {
            pool.total_votes_aero + votes
        } else {
            pool.total_votes_aero
        };
        if denom <= 0.0 {
            continue;
        }
        let share = (votes / denom).min(1.0);

        for rew in &pool.rewards {
            let gross = rew.gross_usd() * share;
            let eff_tvl = if liquidation.use_deepest_token_tvl {
                token_tvls
                    .get(&rew.token)
                    .copied()
                    .unwrap_or(pool.tvl_usd)
                    .max(pool.tvl_usd)
            } else {
                pool.tvl_usd
            };
            let quote_curve = day.token_quote_curves.get(&rew.token).map(Vec::as_slice);
            total_net_usd += liquidate_reward_to_usdc(
                gross,
                eff_tvl,
                pool.fee_tier,
                pool.kind,
                quote_curve,
                liquidation,
            );
        }
    }

    let fee_keep = (1.0 - protocol_fee.as_fraction()).max(0.0);
    total_net_usd * fee_keep
}

/// Configuration for evaluating any custom `VotingStrategy` (struct, closure, or WASM adapter)
/// through the exact same settlement, dilution, tranche, and compounding pipeline as built-in specs.
#[derive(Debug, Clone, PartialEq)]
pub struct SimulatedConfig {
    pub id: String,
    pub label: String,
    pub initial_aero: f64,
    pub start_day: Option<UtcDay>,
    pub end_day: Option<UtcDay>,
    pub tranches: NonZeroUsize,
    pub cooldown_hours: u32,
    pub compounding: CompoundingMode,
    pub protocol_fee: Bps,
    pub liquidation: LiquidationModel,
    /// Stake lock decay mode; defaults to `Perpetual` (`1:1` non-decaying Allocation Power).
    pub stake_lock: StakeLockMode,
    /// When `true`, an unlocked tranche skips restarting the Allocation Cooldown
    /// if the target weights match its existing allocation (within `1e-6`).
    pub hold_if_unchanged: bool,
}

const WEIGHT_MATCH_TOL: f64 = 1e-6;

/// Applies unlocked tranche rotation/hold decisions without restarting the Allocation
/// Cooldown when a strategy holds or returns unchanged weights (`hold_if_unchanged`).
/// Returns `(rotations_applied, holds_taken)`.
#[allow(clippy::too_many_arguments)]
fn update_tranches(
    tranche_weights: &mut [BTreeMap<PoolId, f64>],
    tranche_last_rebalance: &mut [i64],
    prior_days: &[FinalizedMarketDay],
    strategy: &dyn VotingStrategy,
    alloc_power: f64,
    liquidation: &LiquidationModel,
    cur_ts: i64,
    cooldown_secs: i64,
    idx: usize,
    hold_if_unchanged: bool,
) -> (usize, usize) {
    if alloc_power <= 0.0 {
        return (0, 0);
    }
    let mut rotations = 0usize;
    let mut holds = 0usize;
    for t in 0..tranche_weights.len() {
        let is_empty = tranche_weights[t].is_empty();
        let is_unlocked = cur_ts - tranche_last_rebalance[t] >= cooldown_secs;
        if !is_empty && !is_unlocked {
            continue;
        }
        if is_empty {
            let target = normalize_weights(strategy.vote(prior_days, alloc_power, liquidation));
            if !target.is_empty() {
                tranche_weights[t] = target;
                if idx > 1 || t == 0 {
                    tranche_last_rebalance[t] = cur_ts;
                }
                rotations += 1;
            }
            continue;
        }
        match strategy.decide(prior_days, alloc_power, liquidation, &tranche_weights[t]) {
            VoteDecision::Hold => {
                holds += 1;
            }
            VoteDecision::Rotate(raw_target) => {
                let target = normalize_weights(raw_target);
                if target.is_empty()
                    || (hold_if_unchanged
                        && weights_match(&tranche_weights[t], &target, WEIGHT_MATCH_TOL))
                {
                    holds += 1;
                } else {
                    tranche_weights[t] = target;
                    if idx > 1 || t == 0 {
                        tranche_last_rebalance[t] = cur_ts;
                    }
                    rotations += 1;
                }
            }
        }
    }
    (rotations, holds)
}

fn combine_tranche_weights(tranche_weights: &[BTreeMap<PoolId, f64>]) -> BTreeMap<PoolId, f64> {
    let tranche_count = tranche_weights.len();
    let mut combined: BTreeMap<PoolId, f64> = BTreeMap::new();
    for tw in tranche_weights {
        for (pid, &w) in tw {
            *combined.entry(pid.clone()).or_insert(0.0) += w / (tranche_count as f64);
        }
    }
    combined
}

/// Evaluates any custom [`VotingStrategy`] implementation against immutable `FinalizedMarketDay`
/// history using the exact same settlement, dilution, tranche, and compounding rules as `run_backtest`.
pub fn evaluate_strategy(
    market_days: &[FinalizedMarketDay],
    strategy: &dyn VotingStrategy,
    config: &SimulatedConfig,
) -> Result<CompetitorResult, BacktestError> {
    if !config.initial_aero.is_finite() || config.initial_aero <= 0.0 {
        return Err(BacktestError::NonPositiveInitialAero);
    }
    let window: Vec<&FinalizedMarketDay> = market_days
        .iter()
        .filter(|d| config.start_day.is_none_or(|s| d.day >= s))
        .filter(|d| config.end_day.is_none_or(|e| d.day <= e))
        .collect();
    if window.len() < 2 {
        return Err(BacktestError::InsufficientHistory);
    }
    Ok(evaluate_simulated_window(&window, strategy, config))
}

fn evaluate_simulated_window(
    window: &[&FinalizedMarketDay],
    strategy: &dyn VotingStrategy,
    config: &SimulatedConfig,
) -> CompetitorResult {
    let mut aero_balance = config.initial_aero;
    let mut usdc_claimed = 0.0_f64;
    let mut series = Vec::with_capacity(window.len().saturating_sub(1));

    let tranche_count = config.tranches.get();
    let cooldown_secs = i64::from(config.cooldown_hours) * 3_600;
    let first_end_ts = window[1].interval_end_ts();
    let mut tranche_weights: Vec<BTreeMap<PoolId, f64>> = vec![BTreeMap::new(); tranche_count];
    let mut tranche_last_rebalance: Vec<i64> = (0..tranche_count)
        .map(|t| {
            first_end_ts - cooldown_secs + ((t as i64) * cooldown_secs) / (tranche_count as i64)
        })
        .collect();

    let mut prior_days: Vec<FinalizedMarketDay> = Vec::with_capacity(window.len());
    prior_days.push(window[0].clone());
    let mut rotations = 0usize;
    let mut holds = 0usize;

    for (offset, &current) in window[1..].iter().enumerate() {
        let idx = offset + 1;
        let cur_ts = current.interval_end_ts();
        let elapsed_days = (cur_ts - first_end_ts) as f64 / 86_400.0;
        let alloc_power = config
            .stake_lock
            .allocation_power(aero_balance, elapsed_days);
        let (r, h) = update_tranches(
            &mut tranche_weights,
            &mut tranche_last_rebalance,
            &prior_days,
            strategy,
            alloc_power,
            &config.liquidation,
            cur_ts,
            cooldown_secs,
            idx,
            config.hold_if_unchanged,
        );
        rotations += r;
        holds += h;

        let allocations = combine_tranche_weights(&tranche_weights);

        let day_revenue_usd = settle_day(
            current,
            &allocations,
            alloc_power,
            true,
            &config.liquidation,
            config.protocol_fee,
        );

        let annual_factor = HOURS_PER_YEAR / current.duration_hours.max(1.0);
        let aero_px = current.aero_price_usd.max(1e-6);
        let annualized_apr_pct =
            (day_revenue_usd / (aero_balance * aero_px).max(1e-9)) * annual_factor * 100.0;

        match config.compounding {
            CompoundingMode::PayoutUsdc => {
                usdc_claimed += day_revenue_usd;
            }
            CompoundingMode::CompoundAero => {
                let net_for_aero = liquidate_to_usdc(
                    day_revenue_usd,
                    5_000_000.0,
                    Bps::new(5).unwrap_or(Bps::ZERO),
                    PoolKind::SlipstreamV3,
                    &config.liquidation,
                );
                aero_balance += net_for_aero / aero_px;
            }
        }

        let day_fee_match_pct = fee_match_pct(current, &allocations);
        series.push(DayResult {
            day: current.day,
            iso_date: current.day.to_iso(),
            duration_hours: current.duration_hours.max(1e-6),
            aero_balance,
            usdc_claimed_cumulative: usdc_claimed,
            day_revenue_usd,
            annualized_apr_pct,
            fee_match_pct: day_fee_match_pct,
            allocations,
        });

        prior_days.push(current.clone());
    }

    let metrics = compute_metrics(&series, aero_balance, rotations, holds);
    CompetitorResult {
        id: config.id.clone(),
        label: config.label.clone(),
        metrics,
        series,
    }
}

/// Pure era-aware entry point routing `BacktestEra::{V3, V2, All}` over strictly
/// separated `LegacyV2` and `V3` market arrays.
///
/// For `BacktestEra::All`, runs V2 and V3 as two sequential legs (preventing cross-era
/// pool-ID collisions and lookback bleed across the `2026-10-20 -> 2026-10-21` merger),
/// carrying forward `aero_balance` and `usdc_claimed_cumulative` while recomputing
/// unified duration-weighted metrics.
pub fn run_backtest_with_eras(
    v2_market_days: &[FinalizedMarketDay],
    v3_market_days: &[FinalizedMarketDay],
    voter_days: &BTreeMap<ObservedVoterId, Vec<FinalizedVoterDay>>,
    request: &BacktestRequest,
) -> Result<BacktestResult, BacktestError> {
    match request.era {
        BacktestEra::V3 => run_backtest(v3_market_days, voter_days, request),
        BacktestEra::V2 => run_backtest(v2_market_days, &BTreeMap::new(), request),
        BacktestEra::All => {
            let v2_filtered: Vec<FinalizedMarketDay> = v2_market_days
                .iter()
                .filter(|d| request.start_day.is_none_or(|s| d.day >= s))
                .filter(|d| request.end_day.is_none_or(|e| d.day <= e))
                .cloned()
                .collect();
            let v3_filtered: Vec<FinalizedMarketDay> = v3_market_days
                .iter()
                .filter(|d| request.start_day.is_none_or(|s| d.day >= s))
                .filter(|d| request.end_day.is_none_or(|e| d.day <= e))
                .cloned()
                .collect();

            if v2_filtered.len() < 2 {
                return run_backtest(&v3_filtered, voter_days, request);
            }
            if v3_filtered.len() < 2 {
                return run_backtest(&v2_filtered, &BTreeMap::new(), request);
            }

            let empty_voters = BTreeMap::new();
            let leg1 = run_backtest(&v2_filtered, &empty_voters, request)?;
            let mut stitched = Vec::with_capacity(request.competitors.len());
            for (spec, c1) in request.competitors.iter().zip(leg1.competitors) {
                let leg2_req = BacktestRequest {
                    initial_aero: c1.metrics.final_aero_balance.max(request.initial_aero),
                    start_day: None,
                    end_day: None,
                    liquidation: request.liquidation,
                    stake_lock: request.stake_lock,
                    era: BacktestEra::V3,
                    competitors: vec![spec.clone()],
                };
                let leg2 = run_backtest(&v3_filtered, voter_days, &leg2_req)?;
                let Some(c2) = leg2.competitors.into_iter().next() else {
                    stitched.push(c1);
                    continue;
                };
                let carry_usdc = c1
                    .series
                    .last()
                    .map(|d| d.usdc_claimed_cumulative)
                    .unwrap_or(0.0);
                let mut series = c1.series;
                for mut row in c2.series {
                    row.usdc_claimed_cumulative += carry_usdc;
                    series.push(row);
                }
                let metrics = compute_metrics(
                    &series,
                    c2.metrics.final_aero_balance,
                    c1.metrics.rotations + c2.metrics.rotations,
                    c1.metrics.holds + c2.metrics.holds,
                );
                stitched.push(CompetitorResult {
                    id: c1.id,
                    label: c1.label,
                    metrics,
                    series,
                });
            }

            let start_day = stitched
                .iter()
                .filter_map(|c| c.series.first().map(|d| d.day))
                .min()
                .unwrap_or(leg1.start_day);
            let end_day = stitched
                .iter()
                .filter_map(|c| c.series.last().map(|d| d.day))
                .max()
                .unwrap_or(leg1.end_day);

            Ok(BacktestResult {
                start_day,
                end_day,
                competitors: stitched,
            })
        }
    }
}

/// Single pure, stateless entry point evaluating all competitors (Simulated + Observed)
/// against immutable `FinalizedMarketDay` and `FinalizedVoterDay` facts.
pub fn run_backtest(
    market_days: &[FinalizedMarketDay],
    voter_days: &BTreeMap<ObservedVoterId, Vec<FinalizedVoterDay>>,
    request: &BacktestRequest,
) -> Result<BacktestResult, BacktestError> {
    if !request.initial_aero.is_finite() || request.initial_aero <= 0.0 {
        return Err(BacktestError::NonPositiveInitialAero);
    }
    if request.competitors.is_empty() {
        return Err(BacktestError::NoCompetitors);
    }

    let window: Vec<&FinalizedMarketDay> = market_days
        .iter()
        .filter(|d| request.start_day.is_none_or(|s| d.day >= s))
        .filter(|d| request.end_day.is_none_or(|e| d.day <= e))
        .collect();
    if window.len() < 2 {
        return Err(BacktestError::InsufficientHistory);
    }

    let start_day = window[1].day;
    let end_day = window[window.len() - 1].day;

    let competitors = request
        .competitors
        .iter()
        .map(|spec| evaluate_competitor(&window, voter_days, spec, request))
        .collect();

    Ok(BacktestResult {
        start_day,
        end_day,
        competitors,
    })
}

fn evaluate_competitor(
    window: &[&FinalizedMarketDay],
    voter_days: &BTreeMap<ObservedVoterId, Vec<FinalizedVoterDay>>,
    spec: &CompetitorSpec,
    request: &BacktestRequest,
) -> CompetitorResult {
    let mut aero_balance = request.initial_aero;
    let mut usdc_claimed = 0.0_f64;
    let mut series = Vec::with_capacity(window.len().saturating_sub(1));

    // Tranche state is only used by `CompetitorSpec::Simulated`.
    let (tranche_count, cooldown_secs) = match spec {
        CompetitorSpec::Simulated {
            tranches,
            cooldown_hours,
            ..
        } => (tranches.get(), i64::from(*cooldown_hours) * 3_600),
        CompetitorSpec::Observed { .. } => (1, 0),
    };
    let first_end_ts = window[1].interval_end_ts();
    let mut tranche_weights: Vec<BTreeMap<PoolId, f64>> = vec![BTreeMap::new(); tranche_count];
    let mut tranche_last_rebalance: Vec<i64> = (0..tranche_count)
        .map(|t| {
            first_end_ts - cooldown_secs + ((t as i64) * cooldown_secs) / (tranche_count as i64)
        })
        .collect();

    // Owned history slice for policy scoring (built incrementally, strictly < idx).
    let mut prior_days: Vec<FinalizedMarketDay> = Vec::with_capacity(window.len());
    prior_days.push(window[0].clone());
    let mut rotations = 0usize;
    let mut holds = 0usize;

    for (offset, &current) in window[1..].iter().enumerate() {
        let idx = offset + 1;
        let cur_ts = current.interval_end_ts();
        let elapsed_days = (cur_ts - first_end_ts) as f64 / 86_400.0;
        let alloc_power = request
            .stake_lock
            .allocation_power(aero_balance, elapsed_days);
        let (allocations, include_dilution, observed_scale, compounding, protocol_fee) = match spec
        {
            CompetitorSpec::Simulated {
                policy,
                compounding,
                protocol_fee,
                hold_if_unchanged,
                ..
            } => {
                let (r, h) = update_tranches(
                    &mut tranche_weights,
                    &mut tranche_last_rebalance,
                    &prior_days,
                    policy,
                    alloc_power,
                    &request.liquidation,
                    cur_ts,
                    cooldown_secs,
                    idx,
                    *hold_if_unchanged,
                );
                rotations += r;
                holds += h;
                (
                    combine_tranche_weights(&tranche_weights),
                    true,
                    None,
                    *compounding,
                    *protocol_fee,
                )
            }
            CompetitorSpec::Observed {
                voter,
                compounding,
                protocol_fee,
                ..
            } => {
                let active_voter = voter_days
                    .get(voter)
                    .and_then(|list| list.iter().rev().find(|v| v.day <= current.day));
                let (weights, observed_scale) = match active_voter {
                    Some(v) => (v.weights.clone(), Some(v.total_allocated_aero)),
                    None => (BTreeMap::new(), None),
                };
                (weights, false, observed_scale, *compounding, *protocol_fee)
            }
        };

        let day_revenue_usd = match observed_scale {
            Some(scale) if scale > 0.0 => {
                // Settle slippage & claim gas at the observed autovoter's real on-chain scale
                // (e.g. 53M AERO pooled vault), then scale net payout to the user's `alloc_power`.
                let pooled_net = settle_day(
                    current,
                    &allocations,
                    scale,
                    false,
                    &request.liquidation,
                    protocol_fee,
                );
                pooled_net * (alloc_power / scale)
            }
            _ => settle_day(
                current,
                &allocations,
                alloc_power,
                include_dilution,
                &request.liquidation,
                protocol_fee,
            ),
        };

        let annual_factor = HOURS_PER_YEAR / current.duration_hours.max(1.0);
        let aero_px = current.aero_price_usd.max(1e-6);
        let annualized_apr_pct =
            (day_revenue_usd / (aero_balance * aero_px).max(1e-9)) * annual_factor * 100.0;

        match compounding {
            CompoundingMode::PayoutUsdc => {
                usdc_claimed += day_revenue_usd;
            }
            CompoundingMode::CompoundAero => {
                let net_for_aero = liquidate_to_usdc(
                    day_revenue_usd,
                    5_000_000.0,
                    Bps::new(5).unwrap_or(Bps::ZERO),
                    PoolKind::SlipstreamV3,
                    &request.liquidation,
                );
                aero_balance += net_for_aero / aero_px;
            }
        }

        let day_fee_match_pct = fee_match_pct(current, &allocations);
        series.push(DayResult {
            day: current.day,
            iso_date: current.day.to_iso(),
            duration_hours: current.duration_hours.max(1e-6),
            aero_balance,
            usdc_claimed_cumulative: usdc_claimed,
            day_revenue_usd,
            annualized_apr_pct,
            fee_match_pct: day_fee_match_pct,
            allocations,
        });

        prior_days.push(current.clone());
    }

    let metrics = compute_metrics(&series, aero_balance, rotations, holds);
    CompetitorResult {
        id: spec.id().to_string(),
        label: spec.label().to_string(),
        metrics,
        series,
    }
}

fn compute_metrics(
    series: &[DayResult],
    final_aero_balance: f64,
    rotations: usize,
    holds: usize,
) -> CompetitorMetrics {
    if series.is_empty() {
        return CompetitorMetrics {
            realized_apr_pct: 0.0,
            total_revenue_usd: 0.0,
            final_aero_balance,
            apr_volatility_pct: 0.0,
            fee_match_ratio_pct: 0.0,
            days_evaluated: 0,
            rotations,
            holds,
        };
    }

    let total_hours: f64 = series.iter().map(|d| d.duration_hours.max(1e-6)).sum();
    let total_revenue_usd: f64 = series.iter().map(|d| d.day_revenue_usd).sum();
    // Duration-weighted mean and variance so mixed adaptive intervals (e.g. 24h calm + 3h surge)
    // do not overweight high-frequency slices.
    let realized_apr_pct = series
        .iter()
        .map(|d| d.annualized_apr_pct * d.duration_hours.max(1e-6))
        .sum::<f64>()
        / total_hours;
    let variance = series
        .iter()
        .map(|d| (d.annualized_apr_pct - realized_apr_pct).powi(2) * d.duration_hours.max(1e-6))
        .sum::<f64>()
        / total_hours;
    let fee_match_ratio_pct = series
        .iter()
        .map(|d| d.fee_match_pct * d.duration_hours.max(1e-6))
        .sum::<f64>()
        / total_hours;

    CompetitorMetrics {
        realized_apr_pct,
        total_revenue_usd,
        final_aero_balance,
        apr_volatility_pct: variance.sqrt(),
        fee_match_ratio_pct,
        days_evaluated: series.len(),
        rotations,
        holds,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::market::{
        PoolDayFacts, PoolKind, ProtocolEra, RewardSource, SCHEMA_VERSION, TokenReward,
    };
    use crate::types::TokenId;

    fn make_day(
        iso: &str,
        deep_rev_usd: f64,
        thin_rev_usd: f64,
        aero_px: f64,
    ) -> FinalizedMarketDay {
        let day = UtcDay::parse_iso(iso).unwrap();
        let deep_pool = PoolId::parse("0x1111111111111111111111111111111111111111").unwrap();
        let thin_pool = PoolId::parse("0x2222222222222222222222222222222222222222").unwrap();
        let usdc = TokenId::parse("0x833589fcd6edb6e08f4c7c32d4f71b54bda02913").unwrap();
        let weth = TokenId::parse("0x4200000000000000000000000000000000000006").unwrap();
        let laptop = TokenId::parse("0xb095274743941e953c746f9c228da9c18bb6ec29").unwrap();

        FinalizedMarketDay {
            schema_version: SCHEMA_VERSION,
            day,
            era: ProtocolEra::V3,
            start_block: None,
            start_timestamp: None,
            block_number: 55_000_000,
            block_timestamp: day.end_ts() - 60,
            duration_hours: 24.0,
            aero_price_usd: aero_px,
            token_quote_curves: BTreeMap::new(),
            pools: vec![
                PoolDayFacts {
                    pool_id: deep_pool,
                    gauge_id: None,
                    symbol: "WETH / USDC (CL)".to_string(),
                    token0: weth,
                    token1: usdc.clone(),
                    kind: PoolKind::SlipstreamV3,
                    fee_tier: Bps::new(5).unwrap(),
                    tvl_usd: 20_000_000.0,
                    aero_earning_share: None,
                    total_votes_aero: 1_000_000.0,
                    gauge_cap_votes: None,
                    rewards: vec![TokenReward {
                        token: usdc.clone(),
                        symbol: "USDC".to_string(),
                        amount: deep_rev_usd,
                        spot_price_usd: 1.0,
                        source: RewardSource::TradingFee,
                    }],
                },
                PoolDayFacts {
                    pool_id: thin_pool,
                    gauge_id: None,
                    symbol: "LAPTOP / USDC (V2)".to_string(),
                    token0: laptop.clone(),
                    token1: usdc,
                    kind: PoolKind::VolatileV2,
                    fee_tier: Bps::new(30).unwrap(),
                    tvl_usd: 1_000.0,
                    aero_earning_share: None,
                    total_votes_aero: 1_000_000.0,
                    gauge_cap_votes: None,
                    rewards: vec![TokenReward {
                        token: laptop,
                        symbol: "LAPTOP".to_string(),
                        amount: thin_rev_usd,
                        spot_price_usd: 1.0,
                        source: RewardSource::BribeIncentive,
                    }],
                },
            ],
        }
    }

    #[test]
    fn simulated_and_observed_competitors_use_identical_settlement_math() {
        let days = vec![
            make_day("2026-11-01", 5_000.0, 100.0, 0.50),
            make_day("2026-11-02", 6_000.0, 100.0, 0.50),
        ];
        let deep_pool = days[0].pools[0].pool_id.clone();
        let mut voter_days = BTreeMap::new();
        voter_days.insert(
            ObservedVoterId::FortyAcres,
            vec![FinalizedVoterDay {
                schema_version: SCHEMA_VERSION,
                voter: ObservedVoterId::FortyAcres,
                day: days[0].day,
                era: ProtocolEra::V3,
                block_number: days[0].block_number,
                block_timestamp: days[0].block_timestamp,
                total_allocated_aero: 100.0,
                weights: BTreeMap::from([(deep_pool, 1.0)]),
            }],
        );

        let req = BacktestRequest {
            initial_aero: 100.0,
            start_day: None,
            end_day: None,
            liquidation: LiquidationModel::default(),
            stake_lock: StakeLockMode::Perpetual,
            era: BacktestEra::V3,
            competitors: vec![
                CompetitorSpec::Simulated {
                    id: "sim".to_string(),
                    label: "Sim Top 1".to_string(),
                    policy: StrategySpec::DefaultStrategy {
                        top_n: 1,
                        lookback_days: 1,
                        apr_cap_pct: 0.0,
                        vol_penalty: 0.0,
                        vote_flow_beta: 0.0,
                        vote_flow_7d_inflow_beta: 0.0,
                        calendar_stock_haircut: 0.0,
                        lock_days: 2,
                        min_tvl_usd: 0.0,
                        min_votes_aero: 0.0,
                        fee_to_tvl_beta: 0.0,
                        fee_accel_beta: 0.0,
                    },
                    tranches: NonZeroUsize::new(1).unwrap(),
                    cooldown_hours: 24,
                    compounding: CompoundingMode::PayoutUsdc,
                    protocol_fee: Bps::ZERO,
                    hold_if_unchanged: false,
                },
                CompetitorSpec::Observed {
                    id: "obs".to_string(),
                    label: "40acres".to_string(),
                    voter: ObservedVoterId::FortyAcres,
                    compounding: CompoundingMode::PayoutUsdc,
                    protocol_fee: Bps::ZERO,
                },
            ],
        };

        let res = run_backtest(&days, &voter_days, &req).unwrap();
        assert_eq!(res.competitors.len(), 2);
        let sim_apr = res.competitors[0].metrics.realized_apr_pct;
        let obs_apr = res.competitors[1].metrics.realized_apr_pct;
        // Tiny 0.01% difference only from simulated marginal dilution (100 / 1,000,100 vs 100 / 1,000,000)
        assert!(
            (sim_apr - obs_apr).abs() < 0.1,
            "expected near-identical APRs: sim={sim_apr:.4}, obs={obs_apr:.4}"
        );
    }

    #[test]
    fn zero_look_ahead_bias_mutating_future_day_does_not_alter_prior_allocations() {
        let base_days = vec![
            make_day("2026-11-01", 5_000.0, 100.0, 0.50),
            make_day("2026-11-02", 5_000.0, 100.0, 0.50),
            make_day("2026-11-03", 5_000.0, 100.0, 0.50),
        ];
        let mut mutated_days = base_days.clone();
        // Massive spike on day 3 in thin_pool must NOT change day 2's allocations
        mutated_days[2].pools[1].rewards[0].amount = 10_000_000.0;

        let req = BacktestRequest {
            initial_aero: 10_000.0,
            start_day: None,
            end_day: None,
            liquidation: LiquidationModel::default(),
            stake_lock: StakeLockMode::Perpetual,
            era: BacktestEra::V3,
            competitors: vec![CompetitorSpec::Simulated {
                id: "sim".to_string(),
                label: "Wingman".to_string(),
                policy: crate::policy::default_strategy(),
                tranches: NonZeroUsize::new(1).unwrap(),
                cooldown_hours: 24,
                compounding: CompoundingMode::PayoutUsdc,
                protocol_fee: Bps::ZERO,
                hold_if_unchanged: false,
            }],
        };

        let r1 = run_backtest(&base_days, &BTreeMap::new(), &req).unwrap();
        let r2 = run_backtest(&mutated_days, &BTreeMap::new(), &req).unwrap();
        assert_eq!(
            r1.competitors[0].series[0].allocations,
            r2.competitors[0].series[0].allocations
        );
    }

    #[test]
    fn observed_voter_carries_forward_active_allocations_across_unsampled_days() {
        let days = vec![
            make_day("2026-12-02", 5_000.0, 100.0, 0.50),
            make_day("2026-12-03", 20_000.0, 100.0, 0.50), // unsampled spike day
            make_day("2026-12-04", 25_000.0, 100.0, 0.50), // unsampled spike day
        ];
        let deep_pool = days[0].pools[0].pool_id.clone();
        let mut voter_days = BTreeMap::new();
        // Only anchored on Dec 2
        voter_days.insert(
            ObservedVoterId::FortyAcres,
            vec![FinalizedVoterDay {
                schema_version: SCHEMA_VERSION,
                voter: ObservedVoterId::FortyAcres,
                day: days[0].day,
                era: ProtocolEra::V3,
                block_number: days[0].block_number,
                block_timestamp: days[0].block_timestamp,
                total_allocated_aero: 10_000.0,
                weights: BTreeMap::from([(deep_pool, 1.0)]),
            }],
        );

        let req = BacktestRequest {
            initial_aero: 10_000.0,
            start_day: None,
            end_day: None,
            liquidation: LiquidationModel::gross(),
            stake_lock: StakeLockMode::Perpetual,
            era: BacktestEra::V3,
            competitors: vec![CompetitorSpec::Observed {
                id: "40a".to_string(),
                label: "40acres".to_string(),
                voter: ObservedVoterId::FortyAcres,
                compounding: CompoundingMode::PayoutUsdc,
                protocol_fee: Bps::ZERO,
            }],
        };

        let res = run_backtest(&days, &voter_days, &req).unwrap();
        // Series covers Dec 3 and Dec 4 (2 days), capturing both unsampled spike days!
        assert_eq!(res.competitors[0].series.len(), 2);
        // 1% share of $20,000 + 1% share of $25,000 = $450.00
        assert!((res.competitors[0].metrics.total_revenue_usd - 450.0).abs() < 1e-6);
    }

    #[test]
    fn gross_vs_net_liquidation_and_protocol_fee_recompute_purely_without_mutating_facts() {
        let days = vec![
            make_day("2026-09-09", 100.0, 50_000.0, 0.50),
            make_day("2026-09-10", 100.0, 50_000.0, 0.50),
        ];
        let thin_pool = days[0].pools[1].pool_id.clone();
        let mut voter_days = BTreeMap::new();
        voter_days.insert(
            ObservedVoterId::FortyAcres,
            vec![FinalizedVoterDay {
                schema_version: SCHEMA_VERSION,
                voter: ObservedVoterId::FortyAcres,
                day: days[0].day,
                era: ProtocolEra::V3,
                block_number: days[0].block_number,
                block_timestamp: days[0].block_timestamp,
                total_allocated_aero: 100_000.0,
                weights: BTreeMap::from([(thin_pool, 1.0)]),
            }],
        );

        let gross_req = BacktestRequest {
            initial_aero: 100_000.0,
            start_day: None,
            end_day: None,
            liquidation: LiquidationModel::gross(),
            stake_lock: StakeLockMode::Perpetual,
            era: BacktestEra::V3,
            competitors: vec![
                CompetitorSpec::Observed {
                    id: "zero_fee".to_string(),
                    label: "0% fee".to_string(),
                    voter: ObservedVoterId::FortyAcres,
                    compounding: CompoundingMode::PayoutUsdc,
                    protocol_fee: Bps::ZERO,
                },
                CompetitorSpec::Observed {
                    id: "five_pct_fee".to_string(),
                    label: "5% fee".to_string(),
                    voter: ObservedVoterId::FortyAcres,
                    compounding: CompoundingMode::PayoutUsdc,
                    protocol_fee: Bps::new(500).unwrap(),
                },
            ],
        };
        let net_req = BacktestRequest {
            liquidation: LiquidationModel::default(),
            stake_lock: StakeLockMode::Perpetual,
            ..gross_req.clone()
        };

        let gross_res = run_backtest(&days, &voter_days, &gross_req).unwrap();
        let net_res = run_backtest(&days, &voter_days, &net_req).unwrap();

        // 10% share of $50k LAPTOP bribe = $5,000 gross, compressed to ~$454 net on $1,000 TVL
        let gross_rev = gross_res.competitors[0].metrics.total_revenue_usd;
        let fee_rev = gross_res.competitors[1].metrics.total_revenue_usd;
        let net_rev = net_res.competitors[0].metrics.total_revenue_usd;
        assert!((gross_rev - 5_000.0).abs() < 1e-6);
        assert!((fee_rev - 4_750.0).abs() < 1e-6);
        assert!(
            net_rev < 500.0,
            "expected severe AMM slippage on $1k TVL pool, got {net_rev:.2}"
        );
    }

    #[test]
    fn custom_voting_strategy_trait_and_closure_match_builtin_settlement() {
        let days = vec![
            make_day("2026-10-20", 1_000.0, 500.0, 0.50),
            make_day("2026-10-21", 1_000.0, 500.0, 0.50),
            make_day("2026-10-22", 1_000.0, 500.0, 0.50),
        ];

        struct AlwaysFirstPool;
        impl VotingStrategy for AlwaysFirstPool {
            fn vote(
                &self,
                history: &[FinalizedMarketDay],
                _stake_aero: f64,
                _liquidation: &LiquidationModel,
            ) -> BTreeMap<PoolId, f64> {
                history
                    .last()
                    .and_then(|d| d.pools.first())
                    .map(|p| BTreeMap::from([(p.pool_id.clone(), 1.0)]))
                    .unwrap_or_default()
            }
        }

        let cfg = SimulatedConfig {
            id: "custom_first".to_string(),
            label: "Custom First Pool".to_string(),
            initial_aero: 23_000.0,
            start_day: None,
            end_day: None,
            tranches: NonZeroUsize::new(1).unwrap(),
            cooldown_hours: crate::policy::DEFAULT_COOLDOWN_HOURS,
            compounding: CompoundingMode::PayoutUsdc,
            protocol_fee: Bps::ZERO,
            liquidation: LiquidationModel::default(),
            stake_lock: StakeLockMode::Perpetual,
            hold_if_unchanged: false,
        };

        let struct_res = evaluate_strategy(&days, &AlwaysFirstPool, &cfg).unwrap();
        // Closure returning unnormalized weight `42.0` should auto-normalize to `1.0` and match identically.
        let closure_strategy =
            |history: &[FinalizedMarketDay], _stake: f64, _liq: &LiquidationModel| {
                history
                    .last()
                    .and_then(|d| d.pools.first())
                    .map(|p| BTreeMap::from([(p.pool_id.clone(), 42.0)]))
                    .unwrap_or_default()
            };
        let closure_res = evaluate_strategy(&days, &closure_strategy, &cfg).unwrap();

        assert_eq!(struct_res.metrics.days_evaluated, 2);
        assert!(struct_res.metrics.total_revenue_usd > 0.0);
        assert!(
            (struct_res.metrics.total_revenue_usd - closure_res.metrics.total_revenue_usd).abs()
                < 1e-9
        );
    }

    #[test]
    fn cooldown_47h_blocks_next_day_and_rebalances_after_two_utc_days() {
        let days = vec![
            make_day("2026-11-01", 5_000.0, 100.0, 0.50), // prior day 0: pool 0 wins
            make_day("2026-11-02", 100.0, 5_000.0, 0.50), // eval idx 1 (t=0h): picks pool 0, locks
            make_day("2026-11-03", 100.0, 5_000.0, 0.50), // eval idx 2 (t=24h): <47h, holds pool 0
            make_day("2026-11-04", 100.0, 5_000.0, 0.50), // eval idx 3 (t=48h): >=47h, switches to pool 1
        ];
        let p0 = days[0].pools[0].pool_id.clone();
        let p1 = days[0].pools[1].pool_id.clone();

        let cfg = SimulatedConfig {
            id: "cd47".to_string(),
            label: "47h Cooldown".to_string(),
            initial_aero: 10_000.0,
            start_day: None,
            end_day: None,
            tranches: NonZeroUsize::new(1).unwrap(),
            cooldown_hours: crate::policy::DEFAULT_COOLDOWN_HOURS,
            compounding: CompoundingMode::PayoutUsdc,
            protocol_fee: Bps::ZERO,
            liquidation: LiquidationModel::gross(),
            stake_lock: StakeLockMode::Perpetual,
            hold_if_unchanged: false,
        };

        let strat = StrategySpec::DefaultStrategy {
            top_n: 1,
            lookback_days: 1,
            apr_cap_pct: 0.0,
            vol_penalty: 0.0,
            vote_flow_beta: 0.0,
            vote_flow_7d_inflow_beta: 0.0,
            calendar_stock_haircut: 0.0,
            lock_days: crate::policy::DEFAULT_LOCK_DAYS,
            min_tvl_usd: 0.0,
            min_votes_aero: 0.0,
            fee_to_tvl_beta: 0.0,
            fee_accel_beta: 0.0,
        };
        let res = evaluate_strategy(&days, &strat, &cfg).unwrap();
        assert_eq!(res.series.len(), 3);
        assert!(res.series[0].allocations.contains_key(&p0));
        assert!(
            res.series[1].allocations.contains_key(&p0),
            "at +24h (<47h cooldown), tranche must remain in pool 0"
        );
        assert!(
            res.series[2].allocations.contains_key(&p1),
            "at +48h (>=47h cooldown), tranche must rotate to pool 1"
        );
    }

    #[test]
    fn fixed_term_stake_decays_allocation_power_linearly_to_zero() {
        let perp = StakeLockMode::Perpetual;
        assert!((perp.allocation_power(10_000.0, 0.0) - 10_000.0).abs() < 1e-9);
        assert!((perp.allocation_power(10_000.0, 1_000.0) - 10_000.0).abs() < 1e-9);

        let two_yr = StakeLockMode::FixedTerm {
            remaining_days_at_start: 730.0,
        };
        assert!((two_yr.allocation_power(10_000.0, 0.0) - 5_000.0).abs() < 1e-9);
        assert!((two_yr.allocation_power(10_000.0, 365.0) - 2_500.0).abs() < 1e-9);
        assert!((two_yr.allocation_power(10_000.0, 730.0) - 0.0).abs() < 1e-9);
        assert!((two_yr.allocation_power(10_000.0, 900.0) - 0.0).abs() < 1e-9);

        // Verify full backtest scales revenue and APR on principal down when fixed-term decays.
        let days = vec![
            make_day("2026-11-01", 5_000.0, 100.0, 0.50),
            make_day("2026-11-02", 5_000.0, 100.0, 0.50),
            make_day("2026-11-03", 5_000.0, 100.0, 0.50),
        ];
        let p0 = days[0].pools[0].pool_id.clone();
        let mut voter_days = BTreeMap::new();
        voter_days.insert(
            ObservedVoterId::FortyAcres,
            vec![FinalizedVoterDay {
                schema_version: SCHEMA_VERSION,
                voter: ObservedVoterId::FortyAcres,
                day: days[0].day,
                era: ProtocolEra::V3,
                block_number: days[0].block_number,
                block_timestamp: days[0].block_timestamp,
                total_allocated_aero: 1_000_000.0,
                weights: BTreeMap::from([(p0, 1.0)]),
            }],
        );
        let mk_req = |stake_lock: StakeLockMode| BacktestRequest {
            initial_aero: 10_000.0,
            start_day: None,
            end_day: None,
            liquidation: LiquidationModel::gross(),
            stake_lock,
            era: BacktestEra::V3,
            competitors: vec![CompetitorSpec::Observed {
                id: "40a".to_string(),
                label: "40acres".to_string(),
                voter: ObservedVoterId::FortyAcres,
                compounding: CompoundingMode::PayoutUsdc,
                protocol_fee: Bps::ZERO,
            }],
        };
        let r_perp = run_backtest(&days, &voter_days, &mk_req(perp)).unwrap();
        let r_2y = run_backtest(&days, &voter_days, &mk_req(two_yr)).unwrap();
        let r_exp = run_backtest(
            &days,
            &voter_days,
            &mk_req(StakeLockMode::FixedTerm {
                remaining_days_at_start: 0.0,
            }),
        )
        .unwrap();

        let rev_perp = r_perp.competitors[0].series[0].day_revenue_usd;
        let rev_2y = r_2y.competitors[0].series[0].day_revenue_usd;
        assert!((rev_2y - rev_perp * 0.5).abs() < 1e-6);
        assert!(
            r_2y.competitors[0].series[1].day_revenue_usd < rev_2y,
            "fixed-term revenue must decline each day as Allocation Power decays"
        );
        assert_eq!(r_exp.competitors[0].metrics.total_revenue_usd, 0.0);
    }

    #[test]
    fn adaptive_mixed_24h_and_3h_intervals_weight_metrics_by_duration_hours() {
        let day0 = make_day("2026-11-01", 2_400.0, 0.0, 0.50);
        let day1_24h = make_day("2026-11-02", 2_400.0, 0.0, 0.50);

        // Split day 2026-11-03 into 8 × 3h intervals with equal total revenue ($2,400/24h = $300/3h).
        let base_ts = UtcDay::parse_iso("2026-11-03").unwrap().start_ts();
        let mut mixed = vec![day0.clone(), day1_24h.clone()];
        for k in 0..8 {
            let mut slice = make_day("2026-11-03", 300.0, 0.0, 0.50);
            slice.duration_hours = 3.0;
            slice.start_timestamp = Some(base_ts + k * 3 * 3_600);
            slice.block_timestamp = base_ts + (k + 1) * 3 * 3_600;
            mixed.push(slice);
        }

        let mut uniform = vec![day0, day1_24h, make_day("2026-11-03", 2_400.0, 0.0, 0.50)];
        // Normalize uniform day timestamps cleanly.
        uniform[2].duration_hours = 24.0;

        let p0 = mixed[0].pools[0].pool_id.clone();
        let mut voter_days = BTreeMap::new();
        voter_days.insert(
            ObservedVoterId::FortyAcres,
            vec![FinalizedVoterDay {
                schema_version: SCHEMA_VERSION,
                voter: ObservedVoterId::FortyAcres,
                day: mixed[0].day,
                era: ProtocolEra::V3,
                block_number: mixed[0].block_number,
                block_timestamp: mixed[0].block_timestamp,
                total_allocated_aero: 1_000_000.0,
                weights: BTreeMap::from([(p0, 1.0)]),
            }],
        );
        let req = BacktestRequest {
            initial_aero: 10_000.0,
            start_day: None,
            end_day: None,
            liquidation: LiquidationModel::gross(),
            stake_lock: StakeLockMode::Perpetual,
            era: BacktestEra::V3,
            competitors: vec![CompetitorSpec::Observed {
                id: "40a".to_string(),
                label: "40acres".to_string(),
                voter: ObservedVoterId::FortyAcres,
                compounding: CompoundingMode::PayoutUsdc,
                protocol_fee: Bps::ZERO,
            }],
        };

        let r_uni = run_backtest(&uniform, &voter_days, &req).unwrap();
        let r_mix = run_backtest(&mixed, &voter_days, &req).unwrap();
        let m_uni = &r_uni.competitors[0].metrics;
        let m_mix = &r_mix.competitors[0].metrics;
        assert!((m_uni.total_revenue_usd - m_mix.total_revenue_usd).abs() < 1e-6);
        assert!((m_uni.realized_apr_pct - m_mix.realized_apr_pct).abs() < 1e-6);
        assert!(m_mix.apr_volatility_pct < 1e-6);
    }

    #[test]
    fn unlocked_hold_keeps_earning_without_restarting_cooldown() {
        let days = vec![
            make_day("2026-11-01", 5_000.0, 100.0, 0.50), // day 0 (prior to idx 1)
            make_day("2026-11-02", 5_000.0, 100.0, 0.50), // idx 1 (t=0h): initial -> p0, locks
            make_day("2026-11-03", 5_000.0, 100.0, 0.50), // idx 2 (t=24h): locked -> p0
            make_day("2026-11-04", 5_000.0, 100.0, 0.50), // idx 3 (t=48h): unlocked -> Hold (stays unlocked!)
            make_day("2026-11-05", 100.0, 5_000.0, 0.50), // idx 4 (t=72h): still unlocked -> Rotate to p1!
        ];
        let p0 = days[0].pools[0].pool_id.clone();
        let p1 = days[0].pools[1].pool_id.clone();

        struct HoldOnceThenRotate {
            p0: PoolId,
            p1: PoolId,
        }
        impl VotingStrategy for HoldOnceThenRotate {
            fn vote(
                &self,
                _history: &[FinalizedMarketDay],
                _stake_aero: f64,
                _liquidation: &LiquidationModel,
            ) -> BTreeMap<PoolId, f64> {
                BTreeMap::from([(self.p0.clone(), 1.0)])
            }
            fn decide(
                &self,
                history: &[FinalizedMarketDay],
                _stake_aero: f64,
                _liquidation: &LiquidationModel,
                _current_weights: &BTreeMap<PoolId, f64>,
            ) -> VoteDecision {
                if history.len() == 3 {
                    VoteDecision::Hold
                } else {
                    VoteDecision::Rotate(BTreeMap::from([(self.p1.clone(), 1.0)]))
                }
            }
        }

        let cfg = SimulatedConfig {
            id: "hold_hook".to_string(),
            label: "Hold Hook".to_string(),
            initial_aero: 10_000.0,
            start_day: None,
            end_day: None,
            tranches: NonZeroUsize::new(1).unwrap(),
            cooldown_hours: crate::policy::DEFAULT_COOLDOWN_HOURS,
            compounding: CompoundingMode::PayoutUsdc,
            protocol_fee: Bps::ZERO,
            liquidation: LiquidationModel::gross(),
            stake_lock: StakeLockMode::Perpetual,
            hold_if_unchanged: false,
        };

        let strat = HoldOnceThenRotate {
            p0: p0.clone(),
            p1: p1.clone(),
        };
        let res = evaluate_strategy(&days, &strat, &cfg).unwrap();
        assert_eq!(res.series.len(), 4);
        assert!(res.series[0].allocations.contains_key(&p0));
        assert!(res.series[1].allocations.contains_key(&p0));
        assert!(res.series[2].allocations.contains_key(&p0));
        assert!(res.series[2].day_revenue_usd > 0.0);
        assert!(
            res.series[3].allocations.contains_key(&p1),
            "after VoteDecision::Hold at +48h, stake must remain unlocked and rotate immediately at +72h"
        );
        assert_eq!(res.metrics.holds, 1);
        assert_eq!(res.metrics.rotations, 2);
    }

    #[test]
    fn hold_if_unchanged_skips_cooldown_when_weights_match() {
        let days = vec![
            make_day("2026-11-01", 5_000.0, 100.0, 0.50), // prior idx 0: p0
            make_day("2026-11-02", 5_000.0, 100.0, 0.50), // idx 1 (t=0h): picks p0, locks
            make_day("2026-11-03", 5_000.0, 100.0, 0.50), // idx 2 (t=24h): locked, p0
            make_day("2026-11-04", 100.0, 5_000.0, 0.50), // idx 3 (t=48h): unlocked, prior still p0!
            make_day("2026-11-05", 100.0, 5_000.0, 0.50), // idx 4 (t=72h): prior is now p1!
        ];
        let p0 = days[0].pools[0].pool_id.clone();
        let p1 = days[0].pools[1].pool_id.clone();
        let policy = StrategySpec::DefaultStrategy {
            top_n: 1,
            lookback_days: 1,
            apr_cap_pct: 0.0,
            vol_penalty: 0.0,
            vote_flow_beta: 0.0,
            vote_flow_7d_inflow_beta: 0.0,
            calendar_stock_haircut: 0.0,
            lock_days: crate::policy::DEFAULT_LOCK_DAYS,
            min_tvl_usd: 0.0,
            min_votes_aero: 0.0,
            fee_to_tvl_beta: 0.0,
            fee_accel_beta: 0.0,
        };
        let mk_req = |hold_if_unchanged: bool| BacktestRequest {
            initial_aero: 10_000.0,
            start_day: None,
            end_day: None,
            liquidation: LiquidationModel::gross(),
            stake_lock: StakeLockMode::Perpetual,
            era: BacktestEra::V3,
            competitors: vec![CompetitorSpec::Simulated {
                id: "sim".to_string(),
                label: "Sim".to_string(),
                policy: policy.clone(),
                tranches: NonZeroUsize::new(1).unwrap(),
                cooldown_hours: crate::policy::DEFAULT_COOLDOWN_HOURS,
                compounding: CompoundingMode::PayoutUsdc,
                protocol_fee: Bps::ZERO,
                hold_if_unchanged,
            }],
        };

        let forced = run_backtest(&days, &BTreeMap::new(), &mk_req(false)).unwrap();
        let smart = run_backtest(&days, &BTreeMap::new(), &mk_req(true)).unwrap();
        assert!(
            forced.competitors[0].series[3]
                .allocations
                .contains_key(&p0),
            "without hold_if_unchanged, re-voting p0 at +48h restarted the 47h cooldown"
        );
        assert!(
            smart.competitors[0].series[3].allocations.contains_key(&p1),
            "with hold_if_unchanged, unchanged p0 at +48h stayed unlocked and flipped to p1 at +72h"
        );
        assert_eq!(smart.competitors[0].metrics.holds, 1);
        assert_eq!(smart.competitors[0].metrics.rotations, 2);
    }

    #[test]
    fn fee_match_pct_measures_overlap_with_realized_fee_shares() {
        // Pool 0 generates $900 TradingFee (100% of fee stream); Pool 1 generates $100 BribeIncentive (0% fee stream).
        let day = make_day("2026-11-01", 900.0, 100.0, 0.50);
        let p0 = day.pools[0].pool_id.clone();
        let p1 = day.pools[1].pool_id.clone();

        let perfect = BTreeMap::from([(p0.clone(), 1.0)]);
        let half = BTreeMap::from([(p0, 0.5), (p1.clone(), 0.5)]);
        let miss = BTreeMap::from([(p1, 1.0)]);

        assert!((fee_match_pct(&day, &perfect) - 100.0).abs() < 1e-9);
        assert!((fee_match_pct(&day, &half) - 50.0).abs() < 1e-9);
        assert!((fee_match_pct(&day, &miss) - 0.0).abs() < 1e-9);
    }

    #[test]
    fn run_backtest_with_eras_stitches_v2_and_v3_sequentially_without_pool_bleed() {
        let mut v2_d0 = make_day("2026-10-19", 1_000.0, 0.0, 0.50);
        let mut v2_d1 = make_day("2026-10-20", 1_000.0, 0.0, 0.50);
        v2_d0.era = ProtocolEra::LegacyV2;
        v2_d1.era = ProtocolEra::LegacyV2;

        // Distinct pool_id addresses in V3, mimicking real merger contract redeployment.
        let v3_d0 = make_day("2026-10-21", 2_000.0, 0.0, 0.50);
        let v3_d1 = make_day("2026-10-22", 2_000.0, 0.0, 0.50);

        let policy = StrategySpec::DefaultStrategy {
            top_n: 1,
            lookback_days: 1,
            apr_cap_pct: 0.0,
            vol_penalty: 0.0,
            vote_flow_beta: 0.0,
            vote_flow_7d_inflow_beta: 0.0,
            calendar_stock_haircut: 0.0,
            lock_days: 2,
            min_tvl_usd: 0.0,
            min_votes_aero: 0.0,
            fee_to_tvl_beta: 0.0,
            fee_accel_beta: 0.0,
        };
        let req = BacktestRequest {
            initial_aero: 10_000.0,
            start_day: None,
            end_day: None,
            liquidation: LiquidationModel::gross(),
            stake_lock: StakeLockMode::Perpetual,
            era: BacktestEra::All,
            competitors: vec![CompetitorSpec::Simulated {
                id: "sim".to_string(),
                label: "Sim".to_string(),
                policy,
                tranches: NonZeroUsize::new(1).unwrap(),
                cooldown_hours: 47,
                compounding: CompoundingMode::PayoutUsdc,
                protocol_fee: Bps::ZERO,
                hold_if_unchanged: false,
            }],
        };

        let res = run_backtest_with_eras(&[v2_d0, v2_d1], &[v3_d0, v3_d1], &BTreeMap::new(), &req)
            .unwrap();
        let c = &res.competitors[0];
        assert_eq!(c.series.len(), 2);
        assert_eq!(c.series[0].iso_date, "2026-10-20");
        assert_eq!(c.series[1].iso_date, "2026-10-22");
        assert!(
            c.series[1].usdc_claimed_cumulative > c.series[0].usdc_claimed_cumulative,
            "cumulative USDC must carry across V2 -> V3 era boundary"
        );
        assert!(c.metrics.total_revenue_usd > c.series[0].day_revenue_usd);
    }
}
