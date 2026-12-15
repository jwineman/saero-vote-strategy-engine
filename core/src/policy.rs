use crate::liquidation::{
    LiquidationModel, deepest_token_tvl_map, liquidate_reward_to_usdc, liquidate_to_usdc,
};
use crate::market::{FinalizedMarketDay, PoolDayFacts, PoolKind, QuotePoint, RewardSource};
use crate::types::{PoolId, TokenId};
use crate::voter::{FinalizedVoterDay, ObservedVoterId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

const HOURS_PER_YEAR: f64 = 24.0 * 365.0;

/// Neutral default stake (sAERO) used when a caller does not specify one.
pub const DEFAULT_STAKE_AERO: f64 = 10_000.0;

/// Canonical default voting strategy shared by backtesting, CLI, and live recommendations.
#[must_use]
pub const fn default_strategy() -> StrategySpec {
    StrategySpec::DefaultStrategy {
        top_n: 3,
        lookback_days: 7,
        apr_cap_pct: 60.0,
        vol_penalty: 0.25,
        vote_flow_beta: 0.20,
        min_tvl_usd: 50_000.0,
        min_votes_aero: 200_000.0,
    }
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
    TrailingApr {
        top_n: usize,
    },
    PostDilutionYield {
        top_n: usize,
    },
    PersistentOrganicFee {
        top_n: usize,
        lookback_days: usize,
        filter_spikes: bool,
    },
    LowBetaCore {
        top_n: usize,
        min_tvl_usd: f64,
    },
    /// Spike-capped multi-day median Net APR minus volatility penalty, adjusted by
    /// 3-day vote-flow crowding fade, equal-weighted across the top `top_n` liquid pools.
    #[serde(alias = "risk_adjusted_persistent")]
    DefaultStrategy {
        top_n: usize,
        lookback_days: usize,
        apr_cap_pct: f64,
        vol_penalty: f64,
        vote_flow_beta: f64,
        min_tvl_usd: f64,
        min_votes_aero: f64,
    },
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

fn net_pool_revenue_for_share(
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

    let token_tvls = deepest_token_tvl_map(&latest.pools);
    let annual_factor = HOURS_PER_YEAR / latest.duration_hours.max(1.0);
    let aero_px = latest.aero_price_usd.max(1e-6);

    let (top_n, equal_weight, mut scored): (usize, bool, Vec<(&PoolDayFacts, f64)>) = match *spec {
        StrategySpec::TrailingApr { top_n } => {
            let n = top_n.max(1);
            let slice_votes = stake_aero / (n as f64);
            let list = latest
                .pools
                .iter()
                .filter(|p| !p.is_capped() && p.total_votes_aero > 0.0)
                .map(|p| {
                    let share = slice_votes / p.total_votes_aero;
                    let net_usd = net_pool_revenue_for_share(
                        p,
                        share,
                        &token_tvls,
                        &latest.token_quote_curves,
                        liquidation,
                    );
                    let apr = (net_usd / (slice_votes * aero_px)) * annual_factor;
                    (p, apr)
                })
                .collect();
            (n, false, list)
        }
        StrategySpec::PostDilutionYield { top_n } => {
            let n = top_n.max(1);
            let slice_votes = stake_aero / (n as f64);
            let list = latest
                .pools
                .iter()
                .filter(|p| !p.is_capped() && (p.total_votes_aero + slice_votes) > 0.0)
                .map(|p| {
                    let share = slice_votes / (p.total_votes_aero + slice_votes);
                    let net_usd = net_pool_revenue_for_share(
                        p,
                        share,
                        &token_tvls,
                        &latest.token_quote_curves,
                        liquidation,
                    );
                    let apr = (net_usd / (slice_votes * aero_px)) * annual_factor;
                    (p, apr)
                })
                .collect();
            (n, false, list)
        }
        StrategySpec::PersistentOrganicFee {
            top_n,
            lookback_days,
            filter_spikes,
        } => {
            let n = top_n.max(1);
            let lookback = lookback_days.max(1);
            let slice_votes = stake_aero / (n as f64);
            let window = &history[history.len().saturating_sub(lookback)..];
            let list = latest
                .pools
                .iter()
                .filter(|p| !p.is_capped() && (p.total_votes_aero + slice_votes) > 0.0)
                .map(|p| {
                    let mut fee_hist: Vec<f64> = window
                        .iter()
                        .filter_map(|day| {
                            day.pools
                                .iter()
                                .find(|cand| cand.pool_id == p.pool_id)
                                .map(|cand| {
                                    cand.rewards
                                        .iter()
                                        .filter(|r| r.source == RewardSource::TradingFee)
                                        .map(|r| r.gross_usd())
                                        .sum::<f64>()
                                })
                        })
                        .collect();
                    let median_fees = median_f64(&mut fee_hist).unwrap_or(0.0);
                    let latest_fees: f64 = p
                        .rewards
                        .iter()
                        .filter(|r| r.source == RewardSource::TradingFee)
                        .map(|r| r.gross_usd())
                        .sum();
                    let effective_fees = if filter_spikes && median_fees > 0.0 {
                        latest_fees.min(median_fees * 2.0)
                    } else {
                        median_fees
                    };
                    let bribes_and_mev: f64 = p
                        .rewards
                        .iter()
                        .filter(|r| r.source != RewardSource::TradingFee)
                        .map(|r| r.gross_usd())
                        .sum();
                    let share = slice_votes / (p.total_votes_aero + slice_votes);
                    let est_gross = (effective_fees + bribes_and_mev) * share;
                    let net_usd =
                        liquidate_to_usdc(est_gross, p.tvl_usd, p.fee_tier, p.kind, liquidation);
                    let apr = (net_usd / (slice_votes * aero_px)) * annual_factor;
                    (p, apr)
                })
                .collect();
            (n, false, list)
        }
        StrategySpec::LowBetaCore { top_n, min_tvl_usd } => {
            let n = top_n.max(1);
            let slice_votes = stake_aero / (n as f64);
            let list = latest
                .pools
                .iter()
                .filter(|p| {
                    !p.is_capped()
                        && p.tvl_usd >= min_tvl_usd
                        && (p.total_votes_aero + slice_votes) > 0.0
                })
                .map(|p| {
                    let share = slice_votes / (p.total_votes_aero + slice_votes);
                    let net_usd = net_pool_revenue_for_share(
                        p,
                        share,
                        &token_tvls,
                        &latest.token_quote_curves,
                        liquidation,
                    );
                    let apr = (net_usd / (slice_votes * aero_px)) * annual_factor;
                    (p, apr)
                })
                .collect();
            (n, false, list)
        }
        StrategySpec::DefaultStrategy {
            top_n,
            lookback_days,
            apr_cap_pct,
            vol_penalty,
            vote_flow_beta,
            min_tvl_usd,
            min_votes_aero,
        } => {
            let n = top_n.max(1);
            let lookback = lookback_days.max(1);
            let slice_votes = stake_aero / (n as f64);
            let window = &history[history.len().saturating_sub(lookback)..];
            let window_tvls: Vec<HashMap<TokenId, f64>> = window
                .iter()
                .map(|day| deepest_token_tvl_map(&day.pools))
                .collect();
            let votes_3d_ago: HashMap<&PoolId, f64> = if history.len() >= 4 {
                history[history.len() - 4]
                    .pools
                    .iter()
                    .map(|p| (&p.pool_id, p.total_votes_aero))
                    .collect()
            } else {
                HashMap::new()
            };

            let list = latest
                .pools
                .iter()
                .filter(|p| {
                    !p.is_capped()
                        && p.tvl_usd >= min_tvl_usd
                        && p.total_votes_aero >= min_votes_aero
                        && (p.total_votes_aero + slice_votes) > 0.0
                })
                .filter_map(|p| {
                    let mut aprs: Vec<f64> = window
                        .iter()
                        .zip(&window_tvls)
                        .filter_map(|(day, day_tvls)| {
                            let cand = day.pools.iter().find(|c| c.pool_id == p.pool_id)?;
                            let denom = cand.total_votes_aero + slice_votes;
                            if denom <= 0.0 {
                                return None;
                            }
                            let share = (slice_votes / denom).min(1.0);
                            let net_usd = net_pool_revenue_for_share(
                                cand,
                                share,
                                day_tvls,
                                &day.token_quote_curves,
                                liquidation,
                            );
                            let day_af = HOURS_PER_YEAR / day.duration_hours.max(1.0);
                            let day_px = day.aero_price_usd.max(1e-6);
                            let raw_apr_pct = (net_usd / (slice_votes * day_px)) * day_af * 100.0;
                            let capped = if apr_cap_pct > 0.0 {
                                raw_apr_pct.min(apr_cap_pct)
                            } else {
                                raw_apr_pct
                            };
                            Some(capped)
                        })
                        .collect();

                    let med = median_f64(&mut aprs)?;
                    let sd = sample_stdev_f64(&aprs);
                    let mut score = med - vol_penalty * sd;

                    if vote_flow_beta != 0.0
                        && let Some(&old_votes) = votes_3d_ago.get(&p.pool_id)
                        && old_votes > 0.0
                    {
                        let v_ratio = (p.total_votes_aero / old_votes).clamp(0.25, 4.0);
                        score *= (-vote_flow_beta * v_ratio.ln()).exp();
                    }

                    Some((p, score))
                })
                .collect();
            (n, true, list)
        }
    };

    scored.retain(|(_, score)| score.is_finite() && *score > 0.0);
    scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    scored.truncate(top_n);

    if scored.is_empty() {
        return BTreeMap::new();
    }

    if equal_weight {
        let w = 1.0 / (scored.len() as f64);
        return scored
            .into_iter()
            .map(|(pool, _)| (pool.pool_id.clone(), w))
            .collect();
    }

    let total_score: f64 = scored.iter().map(|(_, s)| *s).sum();
    if total_score <= 0.0 {
        return BTreeMap::new();
    }

    scored
        .into_iter()
        .map(|(pool, score)| (pool.pool_id.clone(), score / total_score))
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
    pub est_portfolio_net_apr_pct: f64,
    pub est_portfolio_gross_apr_pct: f64,
    pub observed_40a_apr_pct: Option<f64>,
    pub delta_vs_40a_apr_pct: Option<f64>,
    pub delta_vs_40a_usd_yr: Option<f64>,
    pub target_pools: Vec<RecommendedPoolRow>,
    pub exit_pools: Vec<RecommendedPoolRow>,
    pub rejected_spikes: Vec<RejectedPoolRow>,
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
    let raw_weights = recommend_weights(&patched_history, spec, stake_aero, liquidation);
    let target_ints = weights_to_integer_pct(&raw_weights);
    let current_ints = weights_to_integer_pct(current_allocations);

    let lookback_start = patched_history.len().saturating_sub(7);
    let window = &patched_history[lookback_start..];
    let window_tvls: Vec<HashMap<TokenId, f64>> = window
        .iter()
        .map(|d| deepest_token_tvl_map(&d.pools))
        .collect();
    let latest_tvls = deepest_token_tvl_map(&latest.pools);
    let votes_3d_ago: HashMap<&PoolId, f64> = if patched_history.len() >= 4 {
        patched_history[patched_history.len() - 4]
            .pools
            .iter()
            .map(|p| (&p.pool_id, p.total_votes_aero))
            .collect()
    } else {
        HashMap::new()
    };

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
    let (min_tvl, min_votes) = match *spec {
        StrategySpec::DefaultStrategy {
            min_tvl_usd,
            min_votes_aero,
            ..
        } => (min_tvl_usd, min_votes_aero),
        StrategySpec::LowBetaCore { min_tvl_usd, .. } => (min_tvl_usd, 0.0),
        _ => (0.0, 0.0),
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
            let reason = if p.is_capped() {
                "Gauge vote cap reached".to_string()
            } else if p.tvl_usd < min_tvl {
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
            } else if vf_3d.is_some_and(|vf| vf > 30.0) {
                format!(
                    "3d vote-flow crowding surge (+{:.0}%)",
                    vf_3d.unwrap_or(0.0)
                )
            } else if est_net > med_7d * 1.4 {
                format!("1d fee spike (7d med {:.1}%)", med_7d)
            } else {
                "Higher volatility / lower risk-adjusted score".to_string()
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
        strategy: spec.clone(),
        used_live_votes,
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
    let lookback_start = history.len().saturating_sub(7);
    let window = &history[lookback_start..];
    let window_tvls: Vec<HashMap<TokenId, f64>> = window
        .iter()
        .map(|d| deepest_token_tvl_map(&d.pools))
        .collect();
    let latest_tvls = deepest_token_tvl_map(&latest.pools);
    let votes_3d_ago: HashMap<&PoolId, f64> = if history.len() >= 4 {
        history[history.len() - 4]
            .pools
            .iter()
            .map(|p| (&p.pool_id, p.total_votes_aero))
            .collect()
    } else {
        HashMap::new()
    };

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
                .filter(|r| matches!(r.source, RewardSource::TradingFee | RewardSource::Mev))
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
            total_votes_aero: votes,
            gauge_cap_votes: None,
            rewards: vec![TokenReward {
                token: usdc,
                symbol: "USDC".to_string(),
                amount: fee_usd,
                spot_price_usd: 1.0,
                source: RewardSource::TradingFee,
            }],
            substep_fees_usd: Vec::new(),
        }
    }

    fn make_day(day: i32, pools: Vec<PoolDayFacts>) -> FinalizedMarketDay {
        let ts = i64::from(day) * 86_400;
        FinalizedMarketDay {
            schema_version: SCHEMA_VERSION,
            day: UtcDay::from_unix_secs(ts),
            era: ProtocolEra::V3,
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
            min_tvl_usd: 50_000.0,
            min_votes_aero: 200_000.0,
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
            min_tvl_usd: 50_000.0,
            min_votes_aero: 200_000.0,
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
}
