use crate::market::{FinalizedMarketDay, PoolDayFacts};
use crate::types::PoolId;
use crate::voter::FinalizedVoterDay;
use std::collections::{HashMap, HashSet};
use std::fmt;

/// Maximum allowed drift between a snapshot's archive block timestamp and `day.end_ts()`.
pub const MAX_BLOCK_DRIFT_SECS: i64 = 3_600;

#[derive(Debug, Clone, PartialEq)]
pub enum ValidationError {
    NotFinalized {
        day_end_ts: i64,
        now_ts: i64,
    },
    BlockTimestampOutOfWindow {
        block_timestamp: i64,
        expected_ts: i64,
    },
    NonPositiveAeroPrice(f64),
    NonPositiveDuration(f64),
    DuplicatePoolId(PoolId),
    NegativeMetric {
        pool_id: PoolId,
        field: &'static str,
        value: f64,
    },
    EmptyPools,
    InvalidWeightSum(f64),
    NonPositiveAllocatedAero(f64),
    VoterExceedsPoolVotes {
        pool_id: PoolId,
        voter_votes: f64,
        pool_total_votes: f64,
    },
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFinalized { day_end_ts, now_ts } => write!(
                f,
                "snapshot day has not finalized yet (day_end_ts={day_end_ts} > now_ts={now_ts})"
            ),
            Self::BlockTimestampOutOfWindow {
                block_timestamp,
                expected_ts,
            } => write!(
                f,
                "archive block timestamp {block_timestamp} drifts more than {MAX_BLOCK_DRIFT_SECS}s from expected {expected_ts}"
            ),
            Self::NonPositiveAeroPrice(px) => write!(f, "aero_price_usd must be positive: {px}"),
            Self::NonPositiveDuration(h) => write!(f, "duration_hours must be positive: {h}"),
            Self::DuplicatePoolId(id) => write!(f, "duplicate pool_id in snapshot: {id}"),
            Self::NegativeMetric {
                pool_id,
                field,
                value,
            } => write!(f, "pool {pool_id} has negative {field}: {value}"),
            Self::EmptyPools => write!(f, "market snapshot must contain at least one pool"),
            Self::InvalidWeightSum(sum) => {
                write!(f, "voter weights must sum to ~1.0, got {sum:.6}")
            }
            Self::NonPositiveAllocatedAero(v) => {
                write!(f, "total_allocated_aero must be positive: {v}")
            }
            Self::VoterExceedsPoolVotes {
                pool_id,
                voter_votes,
                pool_total_votes,
            } => write!(
                f,
                "voter votes ({voter_votes:.2}) exceed pool total votes ({pool_total_votes:.2}) in {pool_id}"
            ),
        }
    }
}

impl std::error::Error for ValidationError {}

/// Layer 1 write-time gate for `FinalizedMarketDay` / `MarketInterval`.
/// Full daily snapshots (`duration_hours >= 23.0`) enforce `day.end_ts()` finalization
/// and `MAX_BLOCK_DRIFT_SECS`; sub-day adaptive intervals enforce `block_timestamp <= now_ts`
/// and a bounded `start_timestamp < block_timestamp`.
pub fn validate_market_day(
    snapshot: &FinalizedMarketDay,
    now_ts: i64,
) -> Result<(), ValidationError> {
    if snapshot.duration_hours >= 23.0 {
        let day_end = snapshot.day.end_ts();
        if day_end > now_ts {
            return Err(ValidationError::NotFinalized {
                day_end_ts: day_end,
                now_ts,
            });
        }
        if (snapshot.block_timestamp - day_end).abs() > MAX_BLOCK_DRIFT_SECS {
            return Err(ValidationError::BlockTimestampOutOfWindow {
                block_timestamp: snapshot.block_timestamp,
                expected_ts: day_end,
            });
        }
    } else {
        if snapshot.block_timestamp > now_ts {
            return Err(ValidationError::NotFinalized {
                day_end_ts: snapshot.block_timestamp,
                now_ts,
            });
        }
        let start_ts = snapshot.start_timestamp.unwrap_or(snapshot.block_timestamp);
        if start_ts >= snapshot.block_timestamp {
            return Err(ValidationError::BlockTimestampOutOfWindow {
                block_timestamp: snapshot.block_timestamp,
                expected_ts: start_ts + 1,
            });
        }
        if snapshot.block_timestamp < snapshot.day.start_ts() - MAX_BLOCK_DRIFT_SECS
            || snapshot.block_timestamp > snapshot.day.end_ts() + MAX_BLOCK_DRIFT_SECS
        {
            return Err(ValidationError::BlockTimestampOutOfWindow {
                block_timestamp: snapshot.block_timestamp,
                expected_ts: snapshot.day.end_ts(),
            });
        }
    }
    if !snapshot.aero_price_usd.is_finite() || snapshot.aero_price_usd <= 0.0 {
        return Err(ValidationError::NonPositiveAeroPrice(
            snapshot.aero_price_usd,
        ));
    }
    if !snapshot.duration_hours.is_finite() || snapshot.duration_hours <= 0.0 {
        return Err(ValidationError::NonPositiveDuration(
            snapshot.duration_hours,
        ));
    }
    if snapshot.pools.is_empty() {
        return Err(ValidationError::EmptyPools);
    }

    let mut seen = HashSet::with_capacity(snapshot.pools.len());
    for pool in &snapshot.pools {
        if !seen.insert(&pool.pool_id) {
            return Err(ValidationError::DuplicatePoolId(pool.pool_id.clone()));
        }
        validate_pool_facts(pool)?;
    }
    Ok(())
}

fn validate_pool_facts(pool: &PoolDayFacts) -> Result<(), ValidationError> {
    if !pool.tvl_usd.is_finite() || pool.tvl_usd < 0.0 {
        return Err(ValidationError::NegativeMetric {
            pool_id: pool.pool_id.clone(),
            field: "tvl_usd",
            value: pool.tvl_usd,
        });
    }
    if !pool.total_votes_aero.is_finite() || pool.total_votes_aero < 0.0 {
        return Err(ValidationError::NegativeMetric {
            pool_id: pool.pool_id.clone(),
            field: "total_votes_aero",
            value: pool.total_votes_aero,
        });
    }
    for rew in &pool.rewards {
        if !rew.amount.is_finite() || rew.amount < 0.0 {
            return Err(ValidationError::NegativeMetric {
                pool_id: pool.pool_id.clone(),
                field: "reward.amount",
                value: rew.amount,
            });
        }
        if !rew.spot_price_usd.is_finite() || rew.spot_price_usd < 0.0 {
            return Err(ValidationError::NegativeMetric {
                pool_id: pool.pool_id.clone(),
                field: "reward.spot_price_usd",
                value: rew.spot_price_usd,
            });
        }
    }
    Ok(())
}

/// Layer 1 write-time gate for `FinalizedVoterDay` against its matching `FinalizedMarketDay`.
pub fn validate_voter_day(
    voter_day: &FinalizedVoterDay,
    market_day: Option<&FinalizedMarketDay>,
    now_ts: i64,
) -> Result<(), ValidationError> {
    let day_end = voter_day.day.end_ts();
    if day_end > now_ts {
        return Err(ValidationError::NotFinalized {
            day_end_ts: day_end,
            now_ts,
        });
    }
    if (voter_day.block_timestamp - day_end).abs() > MAX_BLOCK_DRIFT_SECS {
        return Err(ValidationError::BlockTimestampOutOfWindow {
            block_timestamp: voter_day.block_timestamp,
            expected_ts: day_end,
        });
    }
    if !voter_day.total_allocated_aero.is_finite() || voter_day.total_allocated_aero <= 0.0 {
        return Err(ValidationError::NonPositiveAllocatedAero(
            voter_day.total_allocated_aero,
        ));
    }

    let mut weight_sum = 0.0_f64;
    for (pool_id, &w) in &voter_day.weights {
        if !w.is_finite() || w < 0.0 {
            return Err(ValidationError::NegativeMetric {
                pool_id: pool_id.clone(),
                field: "weight",
                value: w,
            });
        }
        weight_sum += w;
    }
    if (weight_sum - 1.0).abs() > 1e-3 {
        return Err(ValidationError::InvalidWeightSum(weight_sum));
    }

    if let Some(market) = market_day {
        let pool_votes: HashMap<&PoolId, f64> = market
            .pools
            .iter()
            .map(|p| (&p.pool_id, p.total_votes_aero))
            .collect();
        for (pool_id, &w) in &voter_day.weights {
            if let Some(&total_votes) = pool_votes.get(pool_id) {
                let voter_votes = w * voter_day.total_allocated_aero;
                if total_votes > 0.0 && voter_votes > total_votes * 1.001 {
                    return Err(ValidationError::VoterExceedsPoolVotes {
                        pool_id: pool_id.clone(),
                        voter_votes,
                        pool_total_votes: total_votes,
                    });
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::market::{PoolKind, ProtocolEra, RewardSource, SCHEMA_VERSION, TokenReward};
    use crate::types::{Bps, TokenId, UtcDay};
    use crate::voter::ObservedVoterId;
    use std::collections::BTreeMap;

    fn sample_market_day(day: UtcDay) -> FinalizedMarketDay {
        let pool_id = PoolId::parse("0x1111111111111111111111111111111111111111").unwrap();
        let usdc = TokenId::parse("0x833589fcd6edb6e08f4c7c32d4f71b54bda02913").unwrap();
        let weth = TokenId::parse("0x4200000000000000000000000000000000000006").unwrap();
        FinalizedMarketDay {
            schema_version: SCHEMA_VERSION,
            day,
            era: ProtocolEra::V3,
            start_block: None,
            start_timestamp: None,
            block_number: 55_000_000,
            block_timestamp: day.end_ts() - 60,
            duration_hours: 24.0,
            aero_price_usd: 0.50,
            token_quote_curves: BTreeMap::new(),
            pools: vec![PoolDayFacts {
                pool_id,
                gauge_id: None,
                symbol: "WETH / USDC (CL)".to_string(),
                token0: weth,
                token1: usdc.clone(),
                kind: PoolKind::SlipstreamV3,
                fee_tier: Bps::new(5).unwrap(),
                tvl_usd: 10_000_000.0,
                total_votes_aero: 1_000_000.0,
                aero_earning_share: None,
                gauge_cap_votes: None,
                rewards: vec![TokenReward {
                    token: usdc,
                    symbol: "USDC".to_string(),
                    amount: 5_000.0,
                    spot_price_usd: 1.0,
                    source: RewardSource::TradingFee,
                }],
            }],
        }
    }

    #[test]
    fn rejects_unfinalized_partial_day() {
        let day = UtcDay::parse_iso("2026-12-14").unwrap();
        let snap = sample_market_day(day);
        let mid_day_now = day.start_ts() + 12 * 3600;
        let err = validate_market_day(&snap, mid_day_now).unwrap_err();
        assert!(matches!(err, ValidationError::NotFinalized { .. }));
    }

    #[test]
    fn rejects_latest_block_timestamp_leak() {
        let day = UtcDay::parse_iso("2026-10-29").unwrap();
        let mut snap = sample_market_day(day);
        // Simulate querying at a block 30 days in the future ("latest" leak)
        snap.block_timestamp = day.end_ts() + 30 * 86_400;
        let err = validate_market_day(&snap, day.end_ts() + 31 * 86_400).unwrap_err();
        assert!(matches!(
            err,
            ValidationError::BlockTimestampOutOfWindow { .. }
        ));
    }

    #[test]
    fn rejects_voter_exceeding_pool_total_votes() {
        let day = UtcDay::parse_iso("2026-12-13").unwrap();
        let market = sample_market_day(day);
        let pool_id = market.pools[0].pool_id.clone();
        let voter = FinalizedVoterDay {
            schema_version: SCHEMA_VERSION,
            voter: ObservedVoterId::FortyAcres,
            day,
            era: ProtocolEra::V3,
            block_number: market.block_number,
            block_timestamp: market.block_timestamp,
            total_allocated_aero: 1_500_000.0, // > pool's 1,000,000 total_votes_aero
            weights: BTreeMap::from([(pool_id, 1.0)]),
        };
        let err = validate_voter_day(&voter, Some(&market), day.end_ts() + 600).unwrap_err();
        assert!(matches!(err, ValidationError::VoterExceedsPoolVotes { .. }));
    }

    #[test]
    fn accepts_finalized_3h_adaptive_interval_and_rejects_unbounded_slice() {
        let day = UtcDay::parse_iso("2026-12-03").unwrap();
        let mut slice = sample_market_day(day);
        slice.duration_hours = 3.0;
        slice.start_timestamp = Some(day.start_ts());
        slice.block_timestamp = day.start_ts() + 3 * 3_600;
        assert!(validate_market_day(&slice, day.start_ts() + 4 * 3_600).is_ok());

        // Reject before interval end timestamp has finalized.
        assert!(matches!(
            validate_market_day(&slice, day.start_ts() + 2 * 3_600),
            Err(ValidationError::NotFinalized { .. })
        ));

        // Reject missing/invalid start_timestamp on sub-day slice.
        slice.start_timestamp = None;
        assert!(matches!(
            validate_market_day(&slice, day.end_ts() + 600),
            Err(ValidationError::BlockTimestampOutOfWindow { .. })
        ));
    }
}
