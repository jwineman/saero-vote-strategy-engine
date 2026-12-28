use crate::liquidation::{LiquidationModel, deepest_token_tvl_map, liquidate_reward_to_usdc};
use crate::market::{
    FinalizedMarketDay, PoolDayFacts, PoolKind, QuotePoint, RewardSource, snapshot_days_ago,
    trailing_window_days,
};
use crate::types::{PoolId, TokenId, UtcDay};
use crate::voter::{FinalizedVoterDay, ObservedVoterId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

const HOURS_PER_YEAR: f64 = 24.0 * 365.0;

/// Neutral default stake (sAERO) used when a caller does not specify one.
pub const DEFAULT_STAKE_AERO: f64 = 10_000.0;

/// Protocol Allocation Cooldown in hours per `app.aero.xyz/docs` (~47h).
pub const DEFAULT_COOLDOWN_HOURS: u32 = 47;

/// Daily-grid lockup horizon corresponding to the ~47h Allocation Cooldown (`ceil(47 / 24) = 2`).
pub const DEFAULT_LOCK_DAYS: usize = 2;

/// Default protocol-native tilt on relative `fee_stream_daily_usd / tvl_usd`.
pub const DEFAULT_FEE_TO_TVL_BETA: f64 = 0.10;

/// Default protocol-native tilt on `latest_daily_fee / median_7d_daily_fee`.
pub const DEFAULT_FEE_ACCEL_BETA: f64 = 0.10;

const fn default_vf_7d_inflow_beta() -> f64 {
    0.15
}

const fn default_fee_to_tvl_beta() -> f64 {
    DEFAULT_FEE_TO_TVL_BETA
}

const fn default_fee_accel_beta() -> f64 {
    DEFAULT_FEE_ACCEL_BETA
}

const fn default_calendar_stock_haircut() -> f64 {
    0.50
}

const fn default_lock_days() -> usize {
    DEFAULT_LOCK_DAYS
}

const fn default_wf_max_weight() -> f64 {
    0.34
}

const fn default_wf_min_weight() -> f64 {
    0.015
}

const fn default_wf_max_pools() -> usize {
    25
}

/// Recommends `(top_n, tranches)` for a given `sAERO` voting power to balance
/// claim-gas drag on small NFTs (`<15k sAERO`) against self-dilution on large fleets.
#[must_use]
pub fn recommended_scale_params(stake_aero: f64) -> (usize, usize) {
    if stake_aero < 6_000.0 {
        (1, 1)
    } else if stake_aero < 15_000.0 {
        (2, 1)
    } else if stake_aero < 50_000.0 {
        (3, 1)
    } else if stake_aero < 150_000.0 {
        (4, 1)
    } else if stake_aero < 400_000.0 {
        (6, 3)
    } else if stake_aero < 800_000.0 {
        (8, 3)
    } else {
        (12, 3)
    }
}

/// Returns `true` when a pool symbol contains a tokenized US-equity ticker ending
/// in lowercase `'c'` preceded by >=2 ASCII uppercase characters (e.g. `NVDAc`, `ANTc`, `MSTRc`).
#[must_use]
pub fn is_tokenized_stock_symbol(symbol: &str) -> bool {
    let clean = symbol.split('(').next().unwrap_or(symbol).trim();
    for part in clean.split('/').map(str::trim) {
        let bytes = part.as_bytes();
        if bytes.len() >= 3
            && bytes[bytes.len() - 1] == b'c'
            && bytes[..bytes.len() - 1]
                .iter()
                .all(|b| b.is_ascii_uppercase())
        {
            return true;
        }
    }
    false
}

/// Counts `(weekdays, weekend_days)` in the upcoming `lock_days` UTC days strictly
/// following `as_of_day` (`as_of_day + 1 ..= as_of_day + lock_days`).
#[must_use]
pub fn forward_lockup_calendar(as_of_day: UtcDay, lock_days: usize) -> (usize, usize) {
    let ld = lock_days.max(1);
    let mut weekend = 0usize;
    for k in 1..=ld {
        if as_of_day.add_days(k as i32).is_weekend() {
            weekend += 1;
        }
    }
    (ld - weekend, weekend)
}

/// Canonical default voting strategy (`Wingman V2 Pure`) shared by backtesting, CLI, and live recommendations.
#[must_use]
pub const fn default_strategy() -> StrategySpec {
    StrategySpec::DefaultStrategy {
        top_n: 3,
        lookback_days: 7,
        apr_cap_pct: 40.0,
        vol_penalty: 0.25,
        vote_flow_beta: 0.20,
        vote_flow_7d_inflow_beta: default_vf_7d_inflow_beta(),
        calendar_stock_haircut: default_calendar_stock_haircut(),
        lock_days: default_lock_days(),
        min_tvl_usd: 50_000.0,
        min_votes_aero: 200_000.0,
        fee_to_tvl_beta: default_fee_to_tvl_beta(),
        fee_accel_beta: default_fee_accel_beta(),
    }
}

/// Risk-budgeted capped KKT water-filling strategy optimized for large multi-NFT fleets (`250k+ sAERO`).
#[must_use]
pub const fn default_waterfill_strategy() -> StrategySpec {
    StrategySpec::WaterFillPersistent {
        lookback_days: 7,
        apr_cap_pct: 40.0,
        vol_penalty: 0.25,
        vote_flow_beta: 0.20,
        vote_flow_7d_inflow_beta: default_vf_7d_inflow_beta(),
        calendar_stock_haircut: default_calendar_stock_haircut(),
        lock_days: default_lock_days(),
        min_tvl_usd: 50_000.0,
        min_votes_aero: 200_000.0,
        max_weight_per_pool: default_wf_max_weight(),
        min_weight: default_wf_min_weight(),
        max_pools: default_wf_max_pools(),
        fee_to_tvl_beta: default_fee_to_tvl_beta(),
        fee_accel_beta: default_fee_accel_beta(),
    }
}

/// Decision returned by a [`VotingStrategy`] when an existing tranche's
/// **Allocation Cooldown** (`~47h`) has lifted.
#[derive(Debug, Clone, PartialEq)]
pub enum VoteDecision {
    /// Modify allocations to the given pool weights (restarts the Allocation Cooldown).
    Rotate(BTreeMap<PoolId, f64>),
    /// Keep existing allocations untouched so they continue earning while staying unlocked.
    Hold,
}

/// Returns `true` when two normalized allocation maps cover the same pools within `tol`.
#[must_use]
pub fn weights_match(a: &BTreeMap<PoolId, f64>, b: &BTreeMap<PoolId, f64>, tol: f64) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .all(|(pid, &wa)| b.get(pid).is_some_and(|&wb| (wa - wb).abs() <= tol))
}

/// Pluggable voting strategy interface (`vote(history, stake_aero, liquidation) -> weights`).
///
/// Implementations receive strictly finalized market days *prior* to the evaluation day
/// (zero look-ahead bias) and return target pool weights (`PoolId -> fraction`).
/// Works identically for built-in `StrategySpec` variants, custom Rust structs, closures,
/// and future WASM/scripted strategy adapters.
pub trait VotingStrategy {
    fn vote(
        &self,
        history: &[FinalizedMarketDay],
        stake_aero: f64,
        liquidation: &LiquidationModel,
    ) -> BTreeMap<PoolId, f64>;

    /// Called when an existing non-empty tranche is unlocked (`Allocation Cooldown` lifted).
    /// Returning [`VoteDecision::Hold`] keeps `current_weights` earning fees without
    /// restarting the cooldown; returning [`VoteDecision::Rotate`] applies new weights.
    fn decide(
        &self,
        history: &[FinalizedMarketDay],
        stake_aero: f64,
        liquidation: &LiquidationModel,
        _current_weights: &BTreeMap<PoolId, f64>,
    ) -> VoteDecision {
        let target = normalize_weights(self.vote(history, stake_aero, liquidation));
        if target.is_empty() {
            VoteDecision::Hold
        } else {
            VoteDecision::Rotate(target)
        }
    }
}

impl VotingStrategy for StrategySpec {
    fn vote(
        &self,
        history: &[FinalizedMarketDay],
        stake_aero: f64,
        liquidation: &LiquidationModel,
    ) -> BTreeMap<PoolId, f64> {
        recommend_weights(history, self, stake_aero, liquidation)
    }
}

impl<F> VotingStrategy for F
where
    F: Fn(&[FinalizedMarketDay], f64, &LiquidationModel) -> BTreeMap<PoolId, f64>,
{
    fn vote(
        &self,
        history: &[FinalizedMarketDay],
        stake_aero: f64,
        liquidation: &LiquidationModel,
    ) -> BTreeMap<PoolId, f64> {
        normalize_weights((self)(history, stake_aero, liquidation))
    }
}

/// Drops non-finite or non-positive weights and normalizes remaining weights to sum to `1.0`.
#[must_use]
pub fn normalize_weights(raw: BTreeMap<PoolId, f64>) -> BTreeMap<PoolId, f64> {
    let filtered: Vec<(PoolId, f64)> = raw
        .into_iter()
        .filter(|(_, w)| w.is_finite() && *w > 0.0)
        .collect();
    let total: f64 = filtered.iter().map(|(_, w)| *w).sum();
    if total <= 0.0 {
        return BTreeMap::new();
    }
    filtered
        .into_iter()
        .map(|(pid, w)| (pid, w / total))
        .collect()
}

/// Declarative, URL-serializable voting strategy specification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StrategySpec {
    /// Wingman V2 Pure: spike-capped multi-day mean Net APR with scale-free CV volatility
    /// penalty, tokenized-stock forward-lockup calendar adjustment, 3-day vote-flow crowding fade,
    /// and 7-day inflow-only crowding guard, equal-weighted across the top `top_n` liquid pools.
    #[serde(alias = "risk_adjusted_persistent")]
    DefaultStrategy {
        top_n: usize,
        lookback_days: usize,
        apr_cap_pct: f64,
        vol_penalty: f64,
        vote_flow_beta: f64,
        #[serde(default = "default_vf_7d_inflow_beta")]
        vote_flow_7d_inflow_beta: f64,
        #[serde(default = "default_calendar_stock_haircut")]
        calendar_stock_haircut: f64,
        #[serde(default = "default_lock_days")]
        lock_days: usize,
        min_tvl_usd: f64,
        min_votes_aero: f64,
        /// Optional protocol-native tilt on relative `fee_stream_daily_usd / tvl_usd` (default `0.10`).
        #[serde(default = "default_fee_to_tvl_beta")]
        fee_to_tvl_beta: f64,
        /// Optional protocol-native tilt on `latest_daily_fee / median_7d_daily_fee` (default `0.10`).
        #[serde(default = "default_fee_accel_beta")]
        fee_accel_beta: f64,
    },
    /// Risk-budgeted capped KKT convex water-filling over Wingman V2 Pure pool scores.
    /// Automatically weights votes proportional to pool vote depth `V_i` up to `max_weight_per_pool`,
    /// delivering maximum Sharpe and ~30% fewer pools for large multi-NFT fleets (`250k+ sAERO`).
    WaterFillPersistent {
        lookback_days: usize,
        apr_cap_pct: f64,
        vol_penalty: f64,
        vote_flow_beta: f64,
        #[serde(default = "default_vf_7d_inflow_beta")]
        vote_flow_7d_inflow_beta: f64,
        #[serde(default = "default_calendar_stock_haircut")]
        calendar_stock_haircut: f64,
        #[serde(default = "default_lock_days")]
        lock_days: usize,
        min_tvl_usd: f64,
        min_votes_aero: f64,
        #[serde(default = "default_wf_max_weight")]
        max_weight_per_pool: f64,
        #[serde(default = "default_wf_min_weight")]
        min_weight: f64,
        #[serde(default = "default_wf_max_pools")]
        max_pools: usize,
        /// Optional protocol-native tilt on relative `fee_stream_daily_usd / tvl_usd` (default `0.10`).
        #[serde(default = "default_fee_to_tvl_beta")]
        fee_to_tvl_beta: f64,
        /// Optional protocol-native tilt on `latest_daily_fee / median_7d_daily_fee` (default `0.10`).
        #[serde(default = "default_fee_accel_beta")]
        fee_accel_beta: f64,
    },
}

fn mean_f64(vals: &[f64]) -> Option<f64> {
    if vals.is_empty() {
        return None;
    }
    Some(vals.iter().sum::<f64>() / (vals.len() as f64))
}

fn median_f64(vals: &mut [f64]) -> Option<f64> {
    if vals.is_empty() {
        return None;
    }
    vals.sort_by(f64::total_cmp);
    let mid = vals.len() / 2;
    Some(if vals.len() % 2 == 1 {
        vals[mid]
    } else {
        0.5 * (vals[mid - 1] + vals[mid])
    })
}

fn sample_stdev_f64(vals: &[f64]) -> f64 {
    if vals.len() < 2 {
        return 0.0;
    }
    let n = vals.len() as f64;
    let mean = vals.iter().sum::<f64>() / n;
    let var = vals.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (n - 1.0);
    var.max(0.0).sqrt()
}

#[must_use]
pub fn net_pool_revenue_for_share(
    pool: &PoolDayFacts,
    vote_share: f64,
    token_tvls: &HashMap<TokenId, f64>,
    quote_curves: &BTreeMap<TokenId, Vec<QuotePoint>>,
    liquidation: &LiquidationModel,
) -> f64 {
    if vote_share <= 0.0 {
        return 0.0;
    }
    pool.rewards
        .iter()
        .map(|rew| {
            let gross = rew.gross_usd() * vote_share;
            let eff_tvl = if liquidation.use_deepest_token_tvl {
                token_tvls
                    .get(&rew.token)
                    .copied()
                    .unwrap_or(pool.tvl_usd)
                    .max(pool.tvl_usd)
            } else {
                pool.tvl_usd
            };
            let curve = quote_curves.get(&rew.token).map(Vec::as_slice);
            liquidate_reward_to_usdc(gross, eff_tvl, pool.fee_tier, pool.kind, curve, liquidation)
        })
        .sum()
}

struct V2ScoreParams {
    lookback_days: usize,
    apr_cap_pct: f64,
    vol_penalty: f64,
    vote_flow_beta: f64,
    vote_flow_7d_inflow_beta: f64,
    calendar_stock_haircut: f64,
    lock_days: usize,
    min_tvl_usd: f64,
    min_votes_aero: f64,
    fee_to_tvl_beta: f64,
    fee_accel_beta: f64,
}

fn score_v2_candidates<'a>(
    history: &'a [FinalizedMarketDay],
    slice_votes: f64,
    params: &V2ScoreParams,
    liquidation: &LiquidationModel,
) -> Vec<(&'a PoolDayFacts, f64)> {
    let Some(latest) = history.last() else {
        return Vec::new();
    };
    let lookback = params.lookback_days.max(1);
    let cal_window_len = lookback.max(10);
    let full_window = trailing_window_days(history, cal_window_len);
    let full_tvls: Vec<HashMap<TokenId, f64>> = full_window
        .iter()
        .map(|day| deepest_token_tvl_map(&day.pools))
        .collect();
    let window = trailing_window_days(history, lookback);
    let base_offset = full_window.len().saturating_sub(window.len());
    let window_tvls = &full_tvls[base_offset..];

    let votes_3d_ago: HashMap<&PoolId, f64> = snapshot_days_ago(history, 3)
        .map(|d| {
            d.pools
                .iter()
                .map(|p| (&p.pool_id, p.total_votes_aero))
                .collect()
        })
        .unwrap_or_default();
    let votes_7d_ago: HashMap<&PoolId, f64> = snapshot_days_ago(history, 7)
        .map(|d| {
            d.pools
                .iter()
                .map(|p| (&p.pool_id, p.total_votes_aero))
                .collect()
        })
        .unwrap_or_default();

    let ld = params.lock_days.max(1);
    let (n_wd_ahead, n_we_ahead) = forward_lockup_calendar(latest.day, ld);
    let stock_haircut = params.calendar_stock_haircut.clamp(0.0, 1.0);

    // Market median daily fee/TVL across eligible pools for scale-free `fee_to_tvl_beta` tilting.
    let mut eligible_fttvls: Vec<f64> = if params.fee_to_tvl_beta != 0.0 {
        latest
            .pools
            .iter()
            .filter(|p| {
                p.tvl_usd >= params.min_tvl_usd
                    && p.total_votes_aero >= params.min_votes_aero
                    && (p.total_votes_aero + slice_votes) > 0.0
            })
            .map(|p| p.fee_to_tvl_daily(latest.duration_hours))
            .filter(|&v| v.is_finite() && v > 0.0)
            .collect()
    } else {
        Vec::new()
    };
    let median_fee_to_tvl = median_f64(&mut eligible_fttvls).unwrap_or(0.0);
    let fee_window_7d = if params.fee_accel_beta != 0.0 {
        trailing_window_days(history, 7)
    } else {
        &[]
    };

    let compute_day_apr = |day: &FinalizedMarketDay,
                           day_tvls: &HashMap<TokenId, f64>,
                           pool_id: &PoolId|
     -> Option<f64> {
        let cand = day.pools.iter().find(|c| &c.pool_id == pool_id)?;
        let denom = cand.total_votes_aero + slice_votes;
        if denom <= 0.0 {
            return None;
        }
        let share = (slice_votes / denom).min(1.0);
        let net_usd =
            net_pool_revenue_for_share(cand, share, day_tvls, &day.token_quote_curves, liquidation);
        let day_af = HOURS_PER_YEAR / day.duration_hours.max(1.0);
        let day_px = day.aero_price_usd.max(1e-6);
        let raw_apr_pct = (net_usd / (slice_votes * day_px)) * day_af * 100.0;
        let capped = if params.apr_cap_pct > 0.0 {
            raw_apr_pct.min(params.apr_cap_pct)
        } else {
            raw_apr_pct
        };
        Some(capped)
    };

    latest
        .pools
        .iter()
        .filter(|p| {
            p.tvl_usd >= params.min_tvl_usd
                && p.total_votes_aero >= params.min_votes_aero
                && (p.total_votes_aero + slice_votes) > 0.0
        })
        .filter_map(|p| {
            let aprs: Vec<f64> = window
                .iter()
                .zip(window_tvls)
                .filter_map(|(day, day_tvls)| compute_day_apr(day, day_tvls, &p.pool_id))
                .collect();

            let avg = mean_f64(&aprs)?;
            let sd = sample_stdev_f64(&aprs);

            let (base_mean, base_sd, cal_mult) =
                if stock_haircut > 0.0 && is_tokenized_stock_symbol(&p.symbol) {
                    let wd_aprs: Vec<f64> = full_window
                        .iter()
                        .zip(&full_tvls)
                        .filter(|(day, _)| !day.day.is_weekend())
                        .filter_map(|(day, day_tvls)| compute_day_apr(day, day_tvls, &p.pool_id))
                        .collect();
                    let (m, s) = if wd_aprs.len() >= 3 {
                        (
                            mean_f64(&wd_aprs).unwrap_or(avg),
                            sample_stdev_f64(&wd_aprs),
                        )
                    } else {
                        (avg, sd)
                    };
                    let mult = (n_wd_ahead as f64 + (n_we_ahead as f64) * (1.0 - stock_haircut))
                        / (ld as f64);
                    (m, s, mult)
                } else {
                    (avg, sd, 1.0)
                };

            // Scale-free coefficient-of-variation penalty (stdev / mean) avoids penalizing
            // high-APR pools solely for larger absolute swings.
            let cv = if base_mean > 0.0 {
                base_sd / base_mean
            } else {
                0.0
            };
            let mut score = base_mean * cal_mult * (1.0 - params.vol_penalty * cv).max(0.0);

            if params.vote_flow_beta != 0.0
                && let Some(&old_votes) = votes_3d_ago.get(&p.pool_id)
                && old_votes > 0.0
            {
                let v_ratio = (p.total_votes_aero / old_votes).clamp(0.25, 4.0);
                score *= (-params.vote_flow_beta * v_ratio.ln()).exp();
            }

            // 7-day inflow-only crowding guard: penalizes slow crowding surges without
            // artificially boosting dying pools with large vote outflows.
            if params.vote_flow_7d_inflow_beta > 0.0
                && let Some(&old_7d) = votes_7d_ago.get(&p.pool_id)
                && old_7d > 0.0
            {
                let v_ratio_7d = (p.total_votes_aero / old_7d).clamp(1.0, 4.0);
                score *= (-params.vote_flow_7d_inflow_beta * v_ratio_7d.ln()).exp();
            }

            // Optional pure protocol-native fee-velocity signals (zero third-party coupling).
            // On weekends, compare tokenized equities using their latest finalized weekday fee
            // stream so closed-market hours don't falsely depress Monday-open rankings.
            let (effective_daily_fee, effective_fee_to_tvl) = if stock_haircut > 0.0
                && is_tokenized_stock_symbol(&p.symbol)
                && latest.day.is_weekend()
            {
                let wd_fee = full_window
                    .iter()
                    .rev()
                    .filter(|d| !d.day.is_weekend())
                    .find_map(|d| {
                        d.pools
                            .iter()
                            .find(|c| c.pool_id == p.pool_id)
                            .map(|c| c.fee_stream_daily_usd(d.duration_hours))
                    })
                    .unwrap_or_else(|| p.fee_stream_daily_usd(latest.duration_hours));
                let wd_ft = if p.tvl_usd > 0.0 && p.tvl_usd.is_finite() {
                    wd_fee / p.tvl_usd
                } else {
                    0.0
                };
                (wd_fee, wd_ft)
            } else {
                (
                    p.fee_stream_daily_usd(latest.duration_hours),
                    p.fee_to_tvl_daily(latest.duration_hours),
                )
            };

            if params.fee_to_tvl_beta != 0.0
                && median_fee_to_tvl > 0.0
                && effective_fee_to_tvl > 0.0
            {
                let ratio = (effective_fee_to_tvl / median_fee_to_tvl).clamp(0.25, 4.0);
                score *= (params.fee_to_tvl_beta * ratio.ln()).exp();
            }
            if params.fee_accel_beta != 0.0 {
                let is_stock_cal = stock_haircut > 0.0 && is_tokenized_stock_symbol(&p.symbol);
                let mut daily_fees_7d: Vec<f64> = fee_window_7d
                    .iter()
                    .filter(|d| !is_stock_cal || !d.day.is_weekend())
                    .filter_map(|day| {
                        day.pools
                            .iter()
                            .find(|c| c.pool_id == p.pool_id)
                            .map(|c| c.fee_stream_daily_usd(day.duration_hours))
                    })
                    .filter(|&v| v.is_finite() && v > 0.0)
                    .collect();
                if daily_fees_7d.len() >= 3
                    && let Some(med_fee) = median_f64(&mut daily_fees_7d)
                    && med_fee > 0.0
                    && effective_daily_fee > 0.0
                {
                    let accel = (effective_daily_fee / med_fee).clamp(0.25, 4.0);
                    score *= (params.fee_accel_beta * accel.ln()).exp();
                }
            }

            Some((p, score))
        })
        .collect()
}

/// Computes target pool weights (`PoolId -> fraction summing to 1.0`) using ONLY
/// `history` strictly prior to the evaluation day (zero look-ahead bias).
#[must_use]
pub fn recommend_weights(
    history: &[FinalizedMarketDay],
    spec: &StrategySpec,
    stake_aero: f64,
    liquidation: &LiquidationModel,
) -> BTreeMap<PoolId, f64> {
    let Some(latest) = history.last() else {
        return BTreeMap::new();
    };
    if latest.pools.is_empty() || stake_aero <= 0.0 {
        return BTreeMap::new();
    }

    if let StrategySpec::WaterFillPersistent {
        lookback_days,
        apr_cap_pct,
        vol_penalty,
        vote_flow_beta,
        vote_flow_7d_inflow_beta,
        calendar_stock_haircut,
        lock_days,
        min_tvl_usd,
        min_votes_aero,
        max_weight_per_pool,
        min_weight,
        max_pools,
        fee_to_tvl_beta,
        fee_accel_beta,
    } = *spec
    {
        let mp = max_pools.max(1);
        let probe_slice = (stake_aero * 0.05).clamp(1.0, 5_000.0);
        let params = V2ScoreParams {
            lookback_days,
            apr_cap_pct,
            vol_penalty,
            vote_flow_beta,
            vote_flow_7d_inflow_beta,
            calendar_stock_haircut,
            lock_days,
            min_tvl_usd,
            min_votes_aero,
            fee_to_tvl_beta,
            fee_accel_beta,
        };
        let mut cands: Vec<(&PoolDayFacts, f64)> =
            score_v2_candidates(history, probe_slice, &params, liquidation);
        cands.retain(|(_, s)| s.is_finite() && *s > 0.0);
        cands.sort_by(|a, b| b.1.total_cmp(&a.1));
        cands.truncate(mp);
        if cands.is_empty() {
            return BTreeMap::new();
        }

        let stake_usd = stake_aero * latest.aero_price_usd.max(1e-6);
        let eff_max_w = if stake_usd < 2_500.0 {
            1.0
        } else if stake_usd < 6_500.0 {
            0.50
        } else {
            max_weight_per_pool.clamp(0.05, 1.0)
        };
        let cap_x = stake_aero * eff_max_w;
        let min_x = stake_aero * min_weight.clamp(0.0, 0.25);

        let mut lo = 1e-9_f64;
        let mut hi = cands
            .iter()
            .map(|(_, s)| *s)
            .fold(0.0_f64, f64::max)
            .max(1e-6);
        for _ in 0..65 {
            let mid = 0.5 * (lo + hi);
            let tot_x: f64 = cands
                .iter()
                .map(|(p, s)| {
                    let x = p.total_votes_aero * ((*s / mid).sqrt() - 1.0).max(0.0);
                    x.min(cap_x)
                })
                .sum();
            if tot_x > stake_aero {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let mu = 0.5 * (lo + hi);
        let mut raw = BTreeMap::new();
        for (p, s) in &cands {
            let x = (p.total_votes_aero * ((*s / mu).sqrt() - 1.0).max(0.0)).min(cap_x);
            if x >= min_x && x > 0.0 {
                raw.insert(p.pool_id.clone(), x);
            }
        }
        if raw.is_empty() {
            let fallback_k = if stake_usd < 2_500.0 {
                1
            } else if stake_usd < 6_500.0 {
                2
            } else {
                3
            };
            for (p, _) in cands.into_iter().take(fallback_k) {
                raw.insert(p.pool_id.clone(), 1.0);
            }
        }
        return normalize_weights(raw);
    }

    let StrategySpec::DefaultStrategy {
        top_n,
        lookback_days,
        apr_cap_pct,
        vol_penalty,
        vote_flow_beta,
        vote_flow_7d_inflow_beta,
        calendar_stock_haircut,
        lock_days,
        min_tvl_usd,
        min_votes_aero,
        fee_to_tvl_beta,
        fee_accel_beta,
    } = *spec
    else {
        unreachable!("WaterFillPersistent handled above");
    };
    let n = top_n.max(1);
    let slice_votes = stake_aero / (n as f64);
    let params = V2ScoreParams {
        lookback_days,
        apr_cap_pct,
        vol_penalty,
        vote_flow_beta,
        vote_flow_7d_inflow_beta,
        calendar_stock_haircut,
        lock_days,
        min_tvl_usd,
        min_votes_aero,
        fee_to_tvl_beta,
        fee_accel_beta,
    };
    let mut scored = score_v2_candidates(history, slice_votes, &params, liquidation);
    scored.retain(|(_, score)| score.is_finite() && *score > 0.0);
    scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    scored.truncate(n);

    if scored.is_empty() {
        return BTreeMap::new();
    }

    let w = 1.0 / (scored.len() as f64);
    scored
        .into_iter()
        .map(|(pool, _)| (pool.pool_id.clone(), w))
        .collect()
}

/// A single `sAERO` NFT's voting power for joint multi-NFT allocation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NftStake {
    pub token_id: u64,
    pub voting_power_aero: f64,
}

/// Per-NFT normalized pool weights (`PoolId -> fraction summing to 1.0`) whose
/// vote-weighted aggregate matches the exact global target weights while
/// minimizing distinct pools per NFT to reduce claim gas.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NftAllocation {
    pub token_id: u64,
    pub voting_power_aero: f64,
    pub weights: BTreeMap<PoolId, f64>,
}

/// Distributes `global_weights` across multiple NFTs so that:
/// 1. The sum of votes across all NFTs for every pool matches `global_weights * total_stake`.
/// 2. Each NFT votes on as few distinct pools as possible (at most `N + K - 1` total
///    `(nft, pool)` entries instead of `N * K`), minimizing claim + swap gas.
#[must_use]
pub fn assign_weights_across_nfts(
    nfts: &[NftStake],
    global_weights: &BTreeMap<PoolId, f64>,
) -> Vec<NftAllocation> {
    let active_nfts: Vec<&NftStake> = nfts
        .iter()
        .filter(|n| n.voting_power_aero.is_finite() && n.voting_power_aero > 0.0)
        .collect();
    if active_nfts.is_empty() || global_weights.is_empty() {
        return Vec::new();
    }

    let total_stake: f64 = active_nfts.iter().map(|n| n.voting_power_aero).sum();
    let total_w: f64 = global_weights
        .values()
        .copied()
        .filter(|w| w.is_finite() && *w > 0.0)
        .sum();
    if total_stake <= 0.0 || total_w <= 0.0 {
        return Vec::new();
    }

    let mut pools_rem: Vec<(PoolId, f64)> = global_weights
        .iter()
        .filter(|(_, w)| w.is_finite() && **w > 0.0)
        .map(|(pid, w)| (pid.clone(), (*w / total_w) * total_stake))
        .collect();
    pools_rem.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut nft_order: Vec<(usize, &NftStake)> = active_nfts.iter().copied().enumerate().collect();
    nft_order.sort_by(|a, b| {
        b.1.voting_power_aero
            .total_cmp(&a.1.voting_power_aero)
            .then_with(|| a.1.token_id.cmp(&b.1.token_id))
    });

    let mut per_nft_votes: Vec<BTreeMap<PoolId, f64>> = vec![BTreeMap::new(); active_nfts.len()];
    let mut pool_idx = 0usize;

    for (orig_idx, nft) in nft_order {
        let mut rem_nft = nft.voting_power_aero;
        while rem_nft > 1e-9 && pool_idx < pools_rem.len() {
            let (pid, rem_pool) = &mut pools_rem[pool_idx];
            if *rem_pool <= 1e-9 {
                pool_idx += 1;
                continue;
            }
            let take = rem_nft.min(*rem_pool);
            *per_nft_votes[orig_idx].entry(pid.clone()).or_insert(0.0) += take;
            rem_nft -= take;
            *rem_pool -= take;
            if *rem_pool <= 1e-9 {
                pool_idx += 1;
            }
        }
    }

    active_nfts
        .into_iter()
        .zip(per_nft_votes)
        .map(|(nft, votes_map)| {
            let sum_v: f64 = votes_map.values().sum();
            let weights = if sum_v > 0.0 {
                votes_map
                    .into_iter()
                    .filter(|(_, v)| *v / sum_v > 1e-6)
                    .map(|(pid, v)| (pid, v / sum_v))
                    .collect()
            } else {
                BTreeMap::new()
            };
            NftAllocation {
                token_id: nft.token_id,
                voting_power_aero: nft.voting_power_aero,
                weights,
            }
        })
        .collect()
}

/// Converts fractional weights (`0.0..=1.0`) into integer percentages summing to
/// **exactly `100`** using largest-remainder (Hamilton) rounding for error-free manual entry.
#[must_use]
pub fn weights_to_integer_pct(weights: &BTreeMap<PoolId, f64>) -> BTreeMap<PoolId, u8> {
    let positive: Vec<(&PoolId, f64)> = weights
        .iter()
        .filter(|&(_, &w)| w.is_finite() && w > 0.0)
        .map(|(id, &w)| (id, w))
        .collect();
    if positive.is_empty() {
        return BTreeMap::new();
    }
    let total: f64 = positive.iter().map(|(_, w)| *w).sum();
    if total <= 0.0 {
        return BTreeMap::new();
    }

    let mut floors: Vec<(&PoolId, u8, f64)> = positive
        .into_iter()
        .map(|(id, w)| {
            let exact = (w / total) * 100.0;
            let fl = exact.floor().clamp(0.0, 100.0) as u8;
            let rem = exact - f64::from(fl);
            (id, fl, rem)
        })
        .collect();

    let mut sum: u16 = floors.iter().map(|(_, fl, _)| u16::from(*fl)).sum();
    // Sort by largest remainder descending (tie-break deterministically by PoolId).
    floors.sort_by(|a, b| {
        b.2.total_cmp(&a.2)
            .then_with(|| a.0.as_str().cmp(b.0.as_str()))
    });

    for item in &mut floors {
        if sum >= 100 {
            break;
        }
        item.1 = item.1.saturating_add(1);
        sum += 1;
    }

    floors
        .into_iter()
        .filter(|(_, pct, _)| *pct > 0)
        .map(|(id, pct, _)| (id.clone(), pct))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecommendedPoolRow {
    pub pool_id: PoolId,
    pub symbol: String,
    pub kind: PoolKind,
    pub fee_tier_bps: u32,
    pub tvl_usd: f64,
    pub total_votes_aero: f64,
    pub current_weight_pct: u8,
    pub target_weight_pct: u8,
    pub delta_weight_pct: i16,
    pub est_net_apr_pct: f64,
    pub est_gross_apr_pct: f64,
    pub median_7d_net_apr_pct: f64,
    pub apr_7d_series: Vec<f64>,
    pub vote_flow_3d_pct: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RejectedPoolRow {
    pub pool_id: PoolId,
    pub symbol: String,
    pub latest_net_apr_pct: f64,
    pub tvl_usd: f64,
    pub total_votes_aero: f64,
    pub vote_flow_3d_pct: Option<f64>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoteRecommendation {
    pub as_of_day: String,
    pub aero_price_usd: f64,
    pub stake_aero: f64,
    pub stake_usd: f64,
    pub strategy: StrategySpec,
    pub used_live_votes: bool,
    pub lock_days: usize,
    pub weekend_days_in_lockup: usize,
    pub est_portfolio_net_apr_pct: f64,
    pub est_portfolio_gross_apr_pct: f64,
    pub observed_40a_apr_pct: Option<f64>,
    pub delta_vs_40a_apr_pct: Option<f64>,
    pub delta_vs_40a_usd_yr: Option<f64>,
    pub target_pools: Vec<RecommendedPoolRow>,
    pub exit_pools: Vec<RecommendedPoolRow>,
    pub rejected_spikes: Vec<RejectedPoolRow>,
}

/// Computes a rich, manual-entry-ready `VoteRecommendation` for any [`VotingStrategy`]
/// implementation (built-in `StrategySpec`, Rust closure, or browser WASM JS Filter pipeline).
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn build_vote_recommendation_with_strategy(
    history: &[FinalizedMarketDay],
    live_votes: Option<&HashMap<PoolId, f64>>,
    strategy: &dyn VotingStrategy,
    display_spec: &StrategySpec,
    stake_aero: f64,
    current_allocations: &BTreeMap<PoolId, f64>,
    liquidation: &LiquidationModel,
    observed_40a_apr_pct: Option<f64>,
    lock_days_override: Option<usize>,
) -> Option<VoteRecommendation> {
    let latest_orig = history.last()?;
    if latest_orig.pools.is_empty() || stake_aero <= 0.0 {
        return None;
    }

    // Clone only the final day if live votes are supplied so history stays zero-lookahead.
    let mut patched_history: Vec<FinalizedMarketDay> = history.to_vec();
    let used_live_votes = if let Some(lv) = live_votes
        && !lv.is_empty()
        && let Some(last) = patched_history.last_mut()
    {
        for p in &mut last.pools {
            if let Some(&v) = lv.get(&p.pool_id)
                && v.is_finite()
                && v >= 0.0
            {
                p.total_votes_aero = v;
            }
        }
        true
    } else {
        false
    };

    let latest = patched_history.last()?;
    let raw_weights = normalize_weights(strategy.vote(&patched_history, stake_aero, liquidation));
    let target_ints = weights_to_integer_pct(&raw_weights);
    let current_ints = weights_to_integer_pct(current_allocations);

    let window = trailing_window_days(&patched_history, 7);
    let window_tvls: Vec<HashMap<TokenId, f64>> = window
        .iter()
        .map(|d| deepest_token_tvl_map(&d.pools))
        .collect();
    let latest_tvls = deepest_token_tvl_map(&latest.pools);
    let votes_3d_ago: HashMap<&PoolId, f64> = snapshot_days_ago(&patched_history, 3)
        .map(|d| {
            d.pools
                .iter()
                .map(|p| (&p.pool_id, p.total_votes_aero))
                .collect()
        })
        .unwrap_or_default();
    let votes_7d_ago: HashMap<&PoolId, f64> = snapshot_days_ago(&patched_history, 7)
        .map(|d| {
            d.pools
                .iter()
                .map(|p| (&p.pool_id, p.total_votes_aero))
                .collect()
        })
        .unwrap_or_default();
    let (spec_lock_days, stock_haircut) = match *display_spec {
        StrategySpec::DefaultStrategy {
            lock_days,
            calendar_stock_haircut,
            ..
        }
        | StrategySpec::WaterFillPersistent {
            lock_days,
            calendar_stock_haircut,
            ..
        } => (lock_days.max(1), calendar_stock_haircut),
    };
    let lock_days = lock_days_override.unwrap_or(spec_lock_days).max(1);
    let (_, weekend_days_in_lockup) = forward_lockup_calendar(latest.day, lock_days);

    let annual_factor = HOURS_PER_YEAR / latest.duration_hours.max(1.0);
    let aero_px = latest.aero_price_usd.max(1e-6);
    let stake_usd = stake_aero * aero_px;

    let pool_net_gross_aprs = |p: &PoolDayFacts, slice_votes: f64| -> (f64, f64, f64, Vec<f64>) {
        let denom = p.total_votes_aero + slice_votes;
        let share = if denom > 0.0 {
            (slice_votes / denom).min(1.0)
        } else {
            0.0
        };
        let net_usd = net_pool_revenue_for_share(
            p,
            share,
            &latest_tvls,
            &latest.token_quote_curves,
            liquidation,
        );
        let gross_usd = p.gross_revenue_usd() * share;
        let est_net = if slice_votes > 0.0 {
            (net_usd / (slice_votes * aero_px)) * annual_factor * 100.0
        } else {
            0.0
        };
        let est_gross = if slice_votes > 0.0 {
            (gross_usd / (slice_votes * aero_px)) * annual_factor * 100.0
        } else {
            0.0
        };

        let mut series = Vec::with_capacity(window.len());
        for (day, day_tvls) in window.iter().zip(&window_tvls) {
            if let Some(cand) = day.pools.iter().find(|c| c.pool_id == p.pool_id) {
                let d_denom = cand.total_votes_aero + slice_votes;
                if d_denom > 0.0 {
                    let d_share = (slice_votes / d_denom).min(1.0);
                    let d_net = net_pool_revenue_for_share(
                        cand,
                        d_share,
                        day_tvls,
                        &day.token_quote_curves,
                        liquidation,
                    );
                    let d_af = HOURS_PER_YEAR / day.duration_hours.max(1.0);
                    let d_px = day.aero_price_usd.max(1e-6);
                    series.push((d_net / (slice_votes * d_px)) * d_af * 100.0);
                }
            }
        }
        let mut sorted = series.clone();
        let med = median_f64(&mut sorted).unwrap_or(est_net);
        (est_net, est_gross, med, series)
    };

    let mut target_pools = Vec::new();
    let mut port_net = 0.0_f64;
    let mut port_gross = 0.0_f64;

    for (pool_id, &t_pct) in &target_ints {
        let Some(p) = latest.pools.iter().find(|x| &x.pool_id == pool_id) else {
            continue;
        };
        let slice_votes = stake_aero * (f64::from(t_pct) / 100.0);
        let (est_net, est_gross, med_7d, series_7d) = pool_net_gross_aprs(p, slice_votes);
        let c_pct = current_ints.get(pool_id).copied().unwrap_or(0);
        let vf_3d = votes_3d_ago.get(pool_id).and_then(|&old| {
            if old > 0.0 {
                Some(((p.total_votes_aero - old) / old) * 100.0)
            } else {
                None
            }
        });
        port_net += med_7d * (f64::from(t_pct) / 100.0);
        port_gross += est_gross * (f64::from(t_pct) / 100.0);

        target_pools.push(RecommendedPoolRow {
            pool_id: pool_id.clone(),
            symbol: p.symbol.clone(),
            kind: p.kind,
            fee_tier_bps: p.fee_tier.get(),
            tvl_usd: p.tvl_usd,
            total_votes_aero: p.total_votes_aero,
            current_weight_pct: c_pct,
            target_weight_pct: t_pct,
            delta_weight_pct: i16::from(t_pct) - i16::from(c_pct),
            est_net_apr_pct: est_net,
            est_gross_apr_pct: est_gross,
            median_7d_net_apr_pct: med_7d,
            apr_7d_series: series_7d,
            vote_flow_3d_pct: vf_3d,
        });
    }
    target_pools.sort_by(|a, b| {
        b.target_weight_pct
            .cmp(&a.target_weight_pct)
            .then_with(|| b.median_7d_net_apr_pct.total_cmp(&a.median_7d_net_apr_pct))
    });

    // Pools currently voted by the NFT that drop to 0%.
    let mut exit_pools = Vec::new();
    for (pool_id, &c_pct) in &current_ints {
        if target_ints.contains_key(pool_id) {
            continue;
        }
        let symbol = latest
            .pools
            .iter()
            .find(|x| &x.pool_id == pool_id)
            .map_or_else(|| pool_id.as_str().to_string(), |p| p.symbol.clone());
        let p_opt = latest.pools.iter().find(|x| &x.pool_id == pool_id);
        let (est_net, est_gross, med_7d, series_7d) = p_opt
            .map_or((0.0, 0.0, 0.0, Vec::new()), |p| {
                pool_net_gross_aprs(p, stake_aero * (f64::from(c_pct) / 100.0))
            });
        let vf_3d = p_opt.and_then(|p| {
            votes_3d_ago.get(pool_id).and_then(|&old| {
                if old > 0.0 {
                    Some(((p.total_votes_aero - old) / old) * 100.0)
                } else {
                    None
                }
            })
        });
        exit_pools.push(RecommendedPoolRow {
            pool_id: pool_id.clone(),
            symbol,
            kind: p_opt.map_or(PoolKind::SlipstreamV3, |p| p.kind),
            fee_tier_bps: p_opt.map_or(0, |p| p.fee_tier.get()),
            tvl_usd: p_opt.map_or(0.0, |p| p.tvl_usd),
            total_votes_aero: p_opt.map_or(0.0, |p| p.total_votes_aero),
            current_weight_pct: c_pct,
            target_weight_pct: 0,
            delta_weight_pct: -i16::from(c_pct),
            est_net_apr_pct: est_net,
            est_gross_apr_pct: est_gross,
            median_7d_net_apr_pct: med_7d,
            apr_7d_series: series_7d,
            vote_flow_3d_pct: vf_3d,
        });
    }

    // Surface top 5 rejected high-headline-APR pools so voters see what traps were avoided.
    let (min_tvl, min_votes) = match *display_spec {
        StrategySpec::DefaultStrategy {
            min_tvl_usd,
            min_votes_aero,
            ..
        }
        | StrategySpec::WaterFillPersistent {
            min_tvl_usd,
            min_votes_aero,
            ..
        } => (min_tvl_usd, min_votes_aero),
    };
    let slice_ref = stake_aero / (target_pools.len().max(1) as f64);
    let mut rejected_spikes: Vec<RejectedPoolRow> = latest
        .pools
        .iter()
        .filter(|p| !target_ints.contains_key(&p.pool_id))
        .filter_map(|p| {
            let (est_net, _, med_7d, _) = pool_net_gross_aprs(p, slice_ref);
            if !est_net.is_finite() || est_net <= port_net.max(20.0) {
                return None;
            }
            let vf_3d = votes_3d_ago.get(&p.pool_id).and_then(|&old| {
                if old > 0.0 {
                    Some(((p.total_votes_aero - old) / old) * 100.0)
                } else {
                    None
                }
            });
            let vf_7d = votes_7d_ago.get(&p.pool_id).and_then(|&old| {
                if old > 0.0 {
                    Some(((p.total_votes_aero - old) / old) * 100.0)
                } else {
                    None
                }
            });
            let reason = if p.tvl_usd < min_tvl {
                format!(
                    "Below TVL floor (${:.0}k < ${:.0}k)",
                    p.tvl_usd / 1e3,
                    min_tvl / 1e3
                )
            } else if p.total_votes_aero < min_votes {
                format!(
                    "Below vote floor ({:.0}k < {:.0}k)",
                    p.total_votes_aero / 1e3,
                    min_votes / 1e3
                )
            } else if stock_haircut > 0.0
                && weekend_days_in_lockup > 0
                && is_tokenized_stock_symbol(&p.symbol)
            {
                format!(
                    "Weekend equity fee drop ({weekend_days_in_lockup}/{lock_days}d weekend lockup)"
                )
            } else if vf_3d.is_some_and(|vf| vf > 30.0) {
                format!(
                    "3d vote-flow crowding surge (+{:.0}%)",
                    vf_3d.unwrap_or(0.0)
                )
            } else if vf_7d.is_some_and(|vf| vf > 35.0) {
                format!(
                    "7d vote-flow crowding surge (+{:.0}%)",
                    vf_7d.unwrap_or(0.0)
                )
            } else if est_net > med_7d * 1.4 {
                format!("1d fee spike (7d med {:.1}%)", med_7d)
            } else {
                "Filtered / lower score in active pipeline".to_string()
            };
            Some(RejectedPoolRow {
                pool_id: p.pool_id.clone(),
                symbol: p.symbol.clone(),
                latest_net_apr_pct: est_net,
                tvl_usd: p.tvl_usd,
                total_votes_aero: p.total_votes_aero,
                vote_flow_3d_pct: vf_3d,
                reason,
            })
        })
        .collect();
    rejected_spikes.sort_by(|a, b| b.latest_net_apr_pct.total_cmp(&a.latest_net_apr_pct));
    rejected_spikes.truncate(5);

    let delta_vs_40a_apr_pct = observed_40a_apr_pct.map(|a| port_net - a);
    let delta_vs_40a_usd_yr = delta_vs_40a_apr_pct.map(|d| stake_usd * (d / 100.0));

    Some(VoteRecommendation {
        as_of_day: latest.day.to_iso(),
        aero_price_usd: aero_px,
        stake_aero,
        stake_usd,
        strategy: display_spec.clone(),
        used_live_votes,
        lock_days,
        weekend_days_in_lockup,
        est_portfolio_net_apr_pct: port_net,
        est_portfolio_gross_apr_pct: port_gross,
        observed_40a_apr_pct,
        delta_vs_40a_apr_pct,
        delta_vs_40a_usd_yr,
        target_pools,
        exit_pools,
        rejected_spikes,
    })
}

/// Computes a rich, manual-entry-ready `VoteRecommendation` for a given `stake_aero`
/// and optional `current_allocations` (`PoolId -> allocated AERO`), optionally overriding
/// the latest day's pool vote totals with live on-chain `totalSupply()` reads.
#[must_use]
pub fn build_vote_recommendation(
    history: &[FinalizedMarketDay],
    live_votes: Option<&HashMap<PoolId, f64>>,
    spec: &StrategySpec,
    stake_aero: f64,
    current_allocations: &BTreeMap<PoolId, f64>,
    liquidation: &LiquidationModel,
    observed_40a_apr_pct: Option<f64>,
) -> Option<VoteRecommendation> {
    build_vote_recommendation_with_strategy(
        history,
        live_votes,
        spec,
        spec,
        stake_aero,
        current_allocations,
        liquidation,
        observed_40a_apr_pct,
        None,
    )
}

/// Engineered pool-day row for the `Backtest & Mine` signal explorer and CSV export.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PoolMiningRow {
    pub day: String,
    pub pool_id: PoolId,
    pub symbol: String,
    pub kind: PoolKind,
    pub fee_tier_bps: u32,
    pub tvl_usd: f64,
    pub total_votes_aero: f64,
    pub fee_usd: f64,
    pub bribe_usd: f64,
    pub latest_net_apr_pct: f64,
    pub median_7d_net_apr_pct: f64,
    pub apr_7d_stdev_pct: f64,
    pub apr_7d_series: Vec<f64>,
    pub vote_flow_3d_pct: Option<f64>,
    pub forty_acres_weight_pct: f64,
    pub autopilot_weight_pct: f64,
}

#[must_use]
pub fn build_mining_rows(
    history: &[FinalizedMarketDay],
    voter_map: &BTreeMap<ObservedVoterId, Vec<FinalizedVoterDay>>,
    stake_aero: f64,
    liquidation: &LiquidationModel,
) -> Vec<PoolMiningRow> {
    let Some(latest) = history.last() else {
        return Vec::new();
    };
    let slice_votes = (stake_aero / 3.0).max(1.0);
    let window = trailing_window_days(history, 7);
    let window_tvls: Vec<HashMap<TokenId, f64>> = window
        .iter()
        .map(|d| deepest_token_tvl_map(&d.pools))
        .collect();
    let latest_tvls = deepest_token_tvl_map(&latest.pools);
    let votes_3d_ago: HashMap<&PoolId, f64> = snapshot_days_ago(history, 3)
        .map(|d| {
            d.pools
                .iter()
                .map(|p| (&p.pool_id, p.total_votes_aero))
                .collect()
        })
        .unwrap_or_default();

    let latest_voter_alloc = |vid: ObservedVoterId| -> BTreeMap<PoolId, f64> {
        voter_map
            .get(&vid)
            .and_then(|days| days.last())
            .map(|d| d.weights.clone())
            .unwrap_or_default()
    };
    let a40 = latest_voter_alloc(ObservedVoterId::FortyAcres);
    let auto = latest_voter_alloc(ObservedVoterId::Autopilot);

    let af = HOURS_PER_YEAR / latest.duration_hours.max(1.0);
    let px = latest.aero_price_usd.max(1e-6);

    let mut rows: Vec<PoolMiningRow> = latest
        .pools
        .iter()
        .map(|p| {
            let denom = p.total_votes_aero + slice_votes;
            let share = if denom > 0.0 {
                (slice_votes / denom).min(1.0)
            } else {
                0.0
            };
            let net_usd = net_pool_revenue_for_share(
                p,
                share,
                &latest_tvls,
                &latest.token_quote_curves,
                liquidation,
            );
            let latest_net = (net_usd / (slice_votes * px)) * af * 100.0;

            let mut series = Vec::with_capacity(window.len());
            for (day, day_tvls) in window.iter().zip(&window_tvls) {
                if let Some(cand) = day.pools.iter().find(|c| c.pool_id == p.pool_id) {
                    let d_denom = cand.total_votes_aero + slice_votes;
                    if d_denom > 0.0 {
                        let d_share = (slice_votes / d_denom).min(1.0);
                        let d_net = net_pool_revenue_for_share(
                            cand,
                            d_share,
                            day_tvls,
                            &day.token_quote_curves,
                            liquidation,
                        );
                        let d_af = HOURS_PER_YEAR / day.duration_hours.max(1.0);
                        let d_px = day.aero_price_usd.max(1e-6);
                        series.push((d_net / (slice_votes * d_px)) * d_af * 100.0);
                    }
                }
            }
            let mut sorted = series.clone();
            let med = median_f64(&mut sorted).unwrap_or(latest_net);
            let sd = sample_stdev_f64(&series);

            let fee_usd: f64 = p
                .rewards
                .iter()
                .filter(|r| r.source.is_fee_stream())
                .map(crate::market::TokenReward::gross_usd)
                .sum();
            let bribe_usd: f64 = p
                .rewards
                .iter()
                .filter(|r| matches!(r.source, RewardSource::BribeIncentive))
                .map(crate::market::TokenReward::gross_usd)
                .sum();
            let vf_3d = votes_3d_ago.get(&p.pool_id).and_then(|&old| {
                if old > 0.0 {
                    Some(((p.total_votes_aero - old) / old) * 100.0)
                } else {
                    None
                }
            });

            PoolMiningRow {
                day: latest.day.to_iso(),
                pool_id: p.pool_id.clone(),
                symbol: p.symbol.clone(),
                kind: p.kind,
                fee_tier_bps: p.fee_tier.get(),
                tvl_usd: p.tvl_usd,
                total_votes_aero: p.total_votes_aero,
                fee_usd,
                bribe_usd,
                latest_net_apr_pct: latest_net,
                median_7d_net_apr_pct: med,
                apr_7d_stdev_pct: sd,
                apr_7d_series: series,
                vote_flow_3d_pct: vf_3d,
                forty_acres_weight_pct: a40.get(&p.pool_id).copied().unwrap_or(0.0) * 100.0,
                autopilot_weight_pct: auto.get(&p.pool_id).copied().unwrap_or(0.0) * 100.0,
            }
        })
        .collect();

    rows.sort_by(|a, b| b.median_7d_net_apr_pct.total_cmp(&a.median_7d_net_apr_pct));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::market::{PoolKind, ProtocolEra, SCHEMA_VERSION, TokenReward};
    use crate::types::{Bps, GaugeId, UtcDay};

    fn make_pool(id: &str, votes: f64, tvl: f64, fee_usd: f64) -> PoolDayFacts {
        let usdc = TokenId::parse("0x833589fcd6edb6e08f4c7c32d4f71b54bdA02913").unwrap();
        let weth = TokenId::parse("0x4200000000000000000000000000000000000006").unwrap();
        PoolDayFacts {
            pool_id: PoolId::parse(id).unwrap(),
            gauge_id: Some(GaugeId::parse(id).unwrap()),
            symbol: format!("POOL-{id}"),
            token0: usdc.clone(),
            token1: weth,
            kind: PoolKind::SlipstreamV3,
            fee_tier: Bps::new(5).unwrap(),
            tvl_usd: tvl,
            aero_earning_share: None,
            total_votes_aero: votes,
            gauge_cap_votes: None,
            rewards: vec![TokenReward {
                token: usdc,
                symbol: "USDC".to_string(),
                amount: fee_usd,
                spot_price_usd: 1.0,
                source: RewardSource::TradingFee,
            }],
        }
    }

    fn make_day(day: i32, pools: Vec<PoolDayFacts>) -> FinalizedMarketDay {
        let ts = i64::from(day) * 86_400;
        FinalizedMarketDay {
            schema_version: SCHEMA_VERSION,
            day: UtcDay::from_unix_secs(ts),
            era: ProtocolEra::V3,
            start_block: None,
            start_timestamp: None,
            block_number: 1_000_000 + day as u64,
            block_timestamp: ts,
            duration_hours: 24.0,
            aero_price_usd: 0.50,
            pools,
            token_quote_curves: BTreeMap::new(),
        }
    }

    #[test]
    fn risk_adjusted_persistent_avoids_one_day_spikes_and_crowded_vote_surges() {
        let steady_id = "0x0000000000000000000000000000000000000001";
        let spiky_id = "0x0000000000000000000000000000000000000002";
        let crowded_id = "0x0000000000000000000000000000000000000003";

        // 5 days of history:
        // - steady: 1M votes, $400/day every day (~29% APR, 0 vol)
        // - spiky: 1M votes, $150/day for 4 days then $3000 spike on latest day
        // - crowded: $400/day every day, but votes surged 3x (500k -> 1.5M) over last 3 days
        let mut history = Vec::new();
        for d in 0..5 {
            let spiky_fee = if d == 4 { 3_000.0 } else { 150.0 };
            let crowded_votes = if d <= 1 { 500_000.0 } else { 1_500_000.0 };
            history.push(make_day(
                20_750 + d,
                vec![
                    make_pool(steady_id, 1_000_000.0, 200_000.0, 400.0),
                    make_pool(spiky_id, 1_000_000.0, 200_000.0, spiky_fee),
                    make_pool(crowded_id, crowded_votes, 200_000.0, 400.0),
                ],
            ));
        }

        let spec = StrategySpec::DefaultStrategy {
            top_n: 1,
            lookback_days: 5,
            apr_cap_pct: 60.0,
            vol_penalty: 0.25,
            vote_flow_beta: 0.25,
            vote_flow_7d_inflow_beta: 0.0,
            calendar_stock_haircut: 0.0,
            lock_days: 3,
            min_tvl_usd: 50_000.0,
            min_votes_aero: 200_000.0,
            fee_to_tvl_beta: 0.0,
            fee_accel_beta: 0.0,
        };
        let weights = recommend_weights(&history, &spec, 23_000.0, &LiquidationModel::default());
        assert_eq!(weights.len(), 1);
        assert!(
            weights.contains_key(&PoolId::parse(steady_id).unwrap()),
            "expected steady pool to beat 1-day spike & crowded surge, got {weights:?}"
        );
    }

    #[test]
    fn risk_adjusted_persistent_equal_weights_selected_pools() {
        let p1 = "0x0000000000000000000000000000000000000011";
        let p2 = "0x0000000000000000000000000000000000000022";
        let p3 = "0x0000000000000000000000000000000000000033";
        let history = vec![make_day(
            20_750,
            vec![
                make_pool(p1, 1_000_000.0, 200_000.0, 500.0),
                make_pool(p2, 1_000_000.0, 200_000.0, 400.0),
                make_pool(p3, 1_000_000.0, 200_000.0, 100.0),
            ],
        )];
        let spec = StrategySpec::DefaultStrategy {
            top_n: 2,
            lookback_days: 7,
            apr_cap_pct: 60.0,
            vol_penalty: 0.25,
            vote_flow_beta: 0.0,
            vote_flow_7d_inflow_beta: 0.0,
            calendar_stock_haircut: 0.0,
            lock_days: 3,
            min_tvl_usd: 50_000.0,
            min_votes_aero: 200_000.0,
            fee_to_tvl_beta: 0.0,
            fee_accel_beta: 0.0,
        };
        let weights = recommend_weights(&history, &spec, 23_000.0, &LiquidationModel::default());
        assert_eq!(weights.len(), 2);
        for w in weights.values() {
            assert!((w - 0.5).abs() < 1e-9);
        }
    }

    #[test]
    fn weights_to_integer_pct_always_sums_to_100() {
        let mut w3 = BTreeMap::new();
        w3.insert(
            PoolId::parse("0x0000000000000000000000000000000000000001").unwrap(),
            1.0 / 3.0,
        );
        w3.insert(
            PoolId::parse("0x0000000000000000000000000000000000000002").unwrap(),
            1.0 / 3.0,
        );
        w3.insert(
            PoolId::parse("0x0000000000000000000000000000000000000003").unwrap(),
            1.0 / 3.0,
        );
        let ints = weights_to_integer_pct(&w3);
        let total: u16 = ints.values().map(|&v| u16::from(v)).sum();
        assert_eq!(total, 100);
        assert_eq!(ints.len(), 3);
    }

    #[test]
    fn assign_weights_across_nfts_preserves_global_targets_and_minimizes_splits() {
        let p1 = PoolId::parse("0x0000000000000000000000000000000000000011").unwrap();
        let p2 = PoolId::parse("0x0000000000000000000000000000000000000022").unwrap();
        let p3 = PoolId::parse("0x0000000000000000000000000000000000000033").unwrap();
        let global: BTreeMap<PoolId, f64> = [
            (p1.clone(), 1.0 / 3.0),
            (p2.clone(), 1.0 / 3.0),
            (p3.clone(), 1.0 / 3.0),
        ]
        .into_iter()
        .collect();

        let nfts = vec![
            NftStake {
                token_id: 101,
                voting_power_aero: 15_000.0,
            },
            NftStake {
                token_id: 202,
                voting_power_aero: 9_000.0,
            },
            NftStake {
                token_id: 303,
                voting_power_aero: 6_000.0,
            },
        ];
        let total_stake = 30_000.0;

        let assigned = assign_weights_across_nfts(&nfts, &global);
        assert_eq!(assigned.len(), 3);

        let mut agg: BTreeMap<PoolId, f64> = BTreeMap::new();
        let mut total_entries = 0usize;
        for a in &assigned {
            let w_sum: f64 = a.weights.values().sum();
            assert!((w_sum - 1.0).abs() < 1e-6);
            total_entries += a.weights.len();
            for (pid, &w) in &a.weights {
                *agg.entry(pid.clone()).or_insert(0.0) += a.voting_power_aero * w;
            }
        }

        for pid in [&p1, &p2, &p3] {
            let got = agg.get(pid).copied().unwrap_or(0.0);
            assert!(
                (got - total_stake / 3.0).abs() < 1e-3,
                "pool {pid} expected 10000, got {got}"
            );
        }
        assert!(
            total_entries <= 5,
            "expected <= 5 (nft, pool) entries, got {total_entries}"
        );
    }

    #[test]
    fn tokenized_stock_symbol_detection_and_weekend_rotation_work() {
        assert!(is_tokenized_stock_symbol("USDC / NVDAc (CL)"));
        assert!(is_tokenized_stock_symbol("MSTRc / cbBTC (CL)"));
        assert!(is_tokenized_stock_symbol("USDC / ANTc (CL)"));
        assert!(!is_tokenized_stock_symbol("WETH / USDC (CL)"));
        assert!(!is_tokenized_stock_symbol("EURC / cbBTC (CL)"));
        assert!(!is_tokenized_stock_symbol("msUSD / USDC (CL)"));

        let stock_id = "0x00000000000000000000000000000000000000aa";
        let crypto_id = "0x00000000000000000000000000000000000000bb";
        // Build 10 days ending Thu 2026-12-10 (day 20797): next 3d = Fri, Sat, Sun (2 weekend days)
        // Stock earns $450/day on weekdays (~32.8% APR), $150/day on weekends; crypto earns $380/day steady (~27.7% APR).
        let thu_day = UtcDay::parse_iso("2026-12-10").unwrap().days_since_epoch();
        let make_hist = |end_day: i32| -> Vec<FinalizedMarketDay> {
            (end_day - 9..=end_day)
                .map(|d| {
                    let utc = UtcDay::from_unix_secs(i64::from(d) * 86_400);
                    let mut sp = make_pool(
                        stock_id,
                        1_000_000.0,
                        500_000.0,
                        if utc.is_weekend() { 150.0 } else { 450.0 },
                    );
                    sp.symbol = "USDC / NVDAc (CL)".to_string();
                    let mut cp = make_pool(crypto_id, 1_000_000.0, 500_000.0, 380.0);
                    cp.symbol = "WETH / USDC (CL)".to_string();
                    make_day(d, vec![sp, cp])
                })
                .collect()
        };

        let mut spec = default_strategy();
        if let StrategySpec::DefaultStrategy { ref mut top_n, .. } = spec {
            *top_n = 1;
        }
        // Entering weekend (after Thu 2026-12-10 -> Fri/Sat/Sun = 2/3 weekend): crypto beats stock!
        let w_we = recommend_weights(
            &make_hist(thu_day),
            &spec,
            23_000.0,
            &LiquidationModel::default(),
        );
        assert!(
            w_we.contains_key(&PoolId::parse(crypto_id).unwrap()),
            "expected crypto to win entering Fri-Sun weekend, got {w_we:?}"
        );

        // Entering Mon-Wed (after Sun 2026-12-13 -> Mon/Tue/Wed = 0/3 weekend): stock wins!
        let sun_day = UtcDay::parse_iso("2026-12-13").unwrap().days_since_epoch();
        let w_wd = recommend_weights(
            &make_hist(sun_day),
            &spec,
            23_000.0,
            &LiquidationModel::default(),
        );
        assert!(
            w_wd.contains_key(&PoolId::parse(stock_id).unwrap()),
            "expected tokenized stock to win entering Mon-Wed open, got {w_wd:?}"
        );
    }

    #[test]
    fn waterfill_persistent_weights_by_vote_depth_and_respects_cap() {
        let p_deep = "0x00000000000000000000000000000000000000c1";
        let p_mid = "0x00000000000000000000000000000000000000c2";
        let p_small = "0x00000000000000000000000000000000000000c3";
        let p_extra = "0x00000000000000000000000000000000000000c4";

        // Same ~29% APR across pools of vastly different vote depth (5M, 2M, 500k, 1M)
        let hist: Vec<FinalizedMarketDay> = (20_790..=20_797)
            .map(|d| {
                make_day(
                    d,
                    vec![
                        make_pool(p_deep, 5_000_000.0, 5_000_000.0, 2_000.0),
                        make_pool(p_mid, 2_000_000.0, 2_000_000.0, 800.0),
                        make_pool(p_small, 500_000.0, 500_000.0, 200.0),
                        make_pool(p_extra, 1_000_000.0, 1_000_000.0, 390.0),
                    ],
                )
            })
            .collect();

        let spec = default_waterfill_strategy();
        let w = recommend_weights(&hist, &spec, 500_000.0, &LiquidationModel::default());
        let sum: f64 = w.values().sum();
        assert!((sum - 1.0).abs() < 1e-6, "weights must sum to 1, got {sum}");
        let wd = w
            .get(&PoolId::parse(p_deep).unwrap())
            .copied()
            .unwrap_or(0.0);
        let ws = w
            .get(&PoolId::parse(p_small).unwrap())
            .copied()
            .unwrap_or(0.0);
        assert!(
            wd > ws,
            "deep pool should receive more votes than thin pool: deep={wd}, small={ws}"
        );
        for (&_, &wt) in &w {
            assert!(wt <= 0.36, "weight exceeded cap: {wt}");
        }
    }

    #[test]
    fn recommended_scale_params_fixes_small_nft_gas_cliff() {
        assert_eq!(recommended_scale_params(2_500.0), (1, 1));
        assert_eq!(recommended_scale_params(5_999.0), (1, 1));
        assert_eq!(recommended_scale_params(10_000.0), (2, 1));
        assert_eq!(recommended_scale_params(23_000.0), (3, 1));
        assert_eq!(recommended_scale_params(100_000.0), (4, 1));
        assert_eq!(recommended_scale_params(250_000.0), (6, 3));
        assert_eq!(recommended_scale_params(500_000.0), (8, 3));
        assert_eq!(recommended_scale_params(1_200_000.0), (12, 3));
    }

    #[test]
    fn seven_day_inflow_guard_penalizes_crowding_without_boosting_outflows() {
        let steady = "0x00000000000000000000000000000000000000d1";
        let crowded = "0x00000000000000000000000000000000000000d2";
        let dying = "0x00000000000000000000000000000000000000d3";

        // 8 days: steady has 1M votes & $400/d (~29% APR); crowded had 500k 7d ago & 1M last 4d (0% 3d chg, +100% 7d chg!);
        // dying had 2M 7d ago & 1M last 4d (0% 3d chg, -50% 7d chg) with slightly lower fees ($390/d).
        let mut hist = Vec::new();
        for d in 0..8 {
            let crowded_v = if d == 0 { 500_000.0 } else { 1_000_000.0 };
            let dying_v = if d == 0 { 2_000_000.0 } else { 1_000_000.0 };
            hist.push(make_day(
                20_790 + d,
                vec![
                    make_pool(steady, 1_000_000.0, 200_000.0, 400.0),
                    make_pool(crowded, crowded_v, 200_000.0, 400.0),
                    make_pool(dying, dying_v, 200_000.0, 390.0),
                ],
            ));
        }

        let spec = StrategySpec::DefaultStrategy {
            top_n: 1,
            lookback_days: 7,
            apr_cap_pct: 40.0,
            vol_penalty: 0.25,
            vote_flow_beta: 0.0,
            vote_flow_7d_inflow_beta: 0.20,
            calendar_stock_haircut: 0.0,
            lock_days: 3,
            min_tvl_usd: 50_000.0,
            min_votes_aero: 200_000.0,
            fee_to_tvl_beta: 0.0,
            fee_accel_beta: 0.0,
        };
        let w = recommend_weights(&hist, &spec, 23_000.0, &LiquidationModel::default());
        assert!(
            w.contains_key(&PoolId::parse(steady).unwrap()),
            "expected steady pool to beat both 7d-crowded and dying pools, got {w:?}"
        );
    }

    #[test]
    fn capped_gauge_remains_eligible_for_saero_voters() {
        let capped_id = "0x00000000000000000000000000000000000000e1";
        let lower_id = "0x00000000000000000000000000000000000000e2";

        let mut capped = make_pool(capped_id, 1_000_000.0, 500_000.0, 600.0);
        capped.gauge_cap_votes = Some(900_000.0);
        assert!(capped.is_capped());

        let lower = make_pool(lower_id, 1_000_000.0, 500_000.0, 200.0);
        let history = vec![make_day(20_797, vec![capped, lower])];

        let mut spec = default_strategy();
        if let StrategySpec::DefaultStrategy { ref mut top_n, .. } = spec {
            *top_n = 1;
        }
        let w_default = recommend_weights(&history, &spec, 10_000.0, &LiquidationModel::default());
        assert!(
            w_default.contains_key(&PoolId::parse(capped_id).unwrap()),
            "LP emission cap must not exclude pool from DefaultStrategy: {w_default:?}"
        );
    }

    #[test]
    fn capped_mean_and_cv_penalty_prefer_consistent_yield_without_penalizing_level() {
        let steady_high = "0x00000000000000000000000000000000000000f1";
        let spiky_low = "0x00000000000000000000000000000000000000f2";

        // steady_high: 30% APR every day (mean=30, sd=0, cv=0 -> score=30)
        // spiky_low: alternates $100 and $600 (mean below steady, high CV)
        let mut history = Vec::new();
        for d in 0..7 {
            let spiky_fee = if d % 2 == 0 { 100.0 } else { 600.0 };
            history.push(make_day(
                20_790 + d,
                vec![
                    make_pool(steady_high, 1_000_000.0, 500_000.0, 410.0),
                    make_pool(spiky_low, 1_000_000.0, 500_000.0, spiky_fee),
                ],
            ));
        }

        let spec = StrategySpec::DefaultStrategy {
            top_n: 1,
            lookback_days: 7,
            apr_cap_pct: 40.0,
            vol_penalty: 0.25,
            vote_flow_beta: 0.0,
            vote_flow_7d_inflow_beta: 0.0,
            calendar_stock_haircut: 0.0,
            lock_days: DEFAULT_LOCK_DAYS,
            min_tvl_usd: 50_000.0,
            min_votes_aero: 200_000.0,
            fee_to_tvl_beta: 0.0,
            fee_accel_beta: 0.0,
        };
        let w = recommend_weights(&history, &spec, 10_000.0, &LiquidationModel::default());
        assert!(
            w.contains_key(&PoolId::parse(steady_high).unwrap()),
            "expected steady high-mean zero-CV pool to win, got {w:?}"
        );
    }

    #[test]
    fn native_fee_to_tvl_and_accel_betas_tilt_without_third_party_signals() {
        let efficient_id = "0x00000000000000000000000000000000000000a1";
        let bloated_id = "0x00000000000000000000000000000000000000a2";

        // Same votes & fees (equal base APR), but efficient_id has 10x smaller TVL (10x higher fee/TVL)
        // and accelerates 2x on the latest day vs its 7d baseline.
        let mut history = Vec::new();
        for d in 0..7 {
            let eff_fee = if d == 6 { 600.0 } else { 300.0 };
            history.push(make_day(
                20_790 + d,
                vec![
                    make_pool(efficient_id, 1_000_000.0, 200_000.0, eff_fee),
                    make_pool(bloated_id, 1_000_000.0, 2_000_000.0, 300.0),
                ],
            ));
        }

        let eff_pool = PoolId::parse(efficient_id).unwrap();
        let bloated_pool = PoolId::parse(bloated_id).unwrap();

        let accel_pos = StrategySpec::DefaultStrategy {
            top_n: 1,
            lookback_days: 7,
            apr_cap_pct: 40.0,
            vol_penalty: 0.0,
            vote_flow_beta: 0.0,
            vote_flow_7d_inflow_beta: 0.0,
            calendar_stock_haircut: 0.0,
            lock_days: DEFAULT_LOCK_DAYS,
            min_tvl_usd: 50_000.0,
            min_votes_aero: 200_000.0,
            fee_to_tvl_beta: 0.25,
            fee_accel_beta: 0.25,
        };
        let w_pos = recommend_weights(&history, &accel_pos, 10_000.0, &LiquidationModel::default());
        assert!(
            w_pos.contains_key(&eff_pool),
            "positive fee_to_tvl/accel tilt should pick efficient accelerating pool, got {w_pos:?}"
        );

        let accel_neg = StrategySpec::DefaultStrategy {
            top_n: 1,
            lookback_days: 7,
            apr_cap_pct: 40.0,
            vol_penalty: 0.0,
            vote_flow_beta: 0.0,
            vote_flow_7d_inflow_beta: 0.0,
            calendar_stock_haircut: 0.0,
            lock_days: DEFAULT_LOCK_DAYS,
            min_tvl_usd: 50_000.0,
            min_votes_aero: 200_000.0,
            fee_to_tvl_beta: 0.0,
            fee_accel_beta: -1.0,
        };
        let w_neg = recommend_weights(&history, &accel_neg, 10_000.0, &LiquidationModel::default());
        assert!(
            w_neg.contains_key(&bloated_pool),
            "negative fee_accel_beta should fade spiking pool in favor of steady pool, got {w_neg:?}"
        );
    }
}
