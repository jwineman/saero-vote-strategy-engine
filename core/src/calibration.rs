use crate::engine::{BacktestRequest, CompetitorSpec, CompoundingMode, run_backtest};
use crate::liquidation::{LiquidationModel, deepest_token_tvl_map};
use crate::ports::CompactedHistory;
use crate::types::{Bps, TokenId, UtcDay};
use crate::voter::ObservedVoterId;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// One ground-truth weekly APR point (e.g., from 40acres UI/CSV export).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CalibrationTarget {
    pub label: String,
    pub week_start: UtcDay,
    pub week_end: UtcDay,
    pub expected_apr_pct: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CalibrationFixture {
    pub voter: ObservedVoterId,
    pub max_mae_pct: f64,
    pub max_week_drift_pct: f64,
    pub weeks: Vec<CalibrationTarget>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WeekCalibrationResult {
    pub label: String,
    pub days_matched: usize,
    pub expected_apr_pct: f64,
    pub actual_apr_pct: Option<f64>,
    pub abs_error_pct: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CalibrationReport {
    pub passed: bool,
    pub mae_pct: f64,
    pub max_abs_error_pct: f64,
    pub weeks: Vec<WeekCalibrationResult>,
}

/// Layer 3 Verification: compares our engine's `Observed` voter weekly APRs
/// against a versioned ground-truth calibration fixture.
#[must_use]
pub fn verify_calibration(
    history: &CompactedHistory,
    fixture: &CalibrationFixture,
    liquidation: &LiquidationModel,
) -> CalibrationReport {
    let req = BacktestRequest {
        initial_aero: 100_000.0,
        start_day: None,
        end_day: None,
        liquidation: *liquidation,
        stake_lock: crate::engine::StakeLockMode::Perpetual,
        era: crate::engine::BacktestEra::V3,
        competitors: vec![CompetitorSpec::Observed {
            id: "calibration_target".to_string(),
            label: "Calibration Target".to_string(),
            voter: fixture.voter.clone(),
            compounding: CompoundingMode::PayoutUsdc,
            protocol_fee: Bps::ZERO,
        }],
    };

    let voter_map = history.voter_days_by_id();
    let series = run_backtest(&history.market_days, &voter_map, &req)
        .ok()
        .and_then(|res| res.competitors.into_iter().next())
        .map(|c| c.series)
        .unwrap_or_default();

    let mut weeks = Vec::with_capacity(fixture.weeks.len());
    let mut err_sum = 0.0_f64;
    let mut err_count = 0usize;
    let mut max_err = 0.0_f64;

    for target in &fixture.weeks {
        let matched: Vec<f64> = series
            .iter()
            .filter(|d| d.day >= target.week_start && d.day <= target.week_end)
            .map(|d| d.annualized_apr_pct)
            .collect();
        if matched.is_empty() {
            weeks.push(WeekCalibrationResult {
                label: target.label.clone(),
                days_matched: 0,
                expected_apr_pct: target.expected_apr_pct,
                actual_apr_pct: None,
                abs_error_pct: None,
            });
            continue;
        }
        let actual = matched.iter().sum::<f64>() / (matched.len() as f64);
        let abs_err = (actual - target.expected_apr_pct).abs();
        err_sum += abs_err;
        err_count += 1;
        max_err = max_err.max(abs_err);
        weeks.push(WeekCalibrationResult {
            label: target.label.clone(),
            days_matched: matched.len(),
            expected_apr_pct: target.expected_apr_pct,
            actual_apr_pct: Some(actual),
            abs_error_pct: Some(abs_err),
        });
    }

    let mae_pct = if err_count > 0 {
        err_sum / (err_count as f64)
    } else {
        f64::INFINITY
    };
    let passed = err_count == fixture.weeks.len()
        && mae_pct <= fixture.max_mae_pct
        && max_err <= fixture.max_week_drift_pct;

    CalibrationReport {
        passed,
        mae_pct,
        max_abs_error_pct: max_err,
        weeks,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AnomalyFinding {
    IlliquidTokenDominance {
        day: UtcDay,
        token: TokenId,
        symbol: String,
        gross_usd: f64,
        share_of_day_pct: f64,
        deepest_tvl_usd: f64,
    },
    UnpricedRewardToken {
        day: UtcDay,
        token: TokenId,
        symbol: String,
        amount: f64,
    },
    SharpPoolCountDrop {
        day: UtcDay,
        pool_count: usize,
        rolling_median: usize,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AuditReport {
    pub days_scanned: usize,
    pub findings: Vec<AnomalyFinding>,
}

/// Layer 4 Verification: scans immutable `CompactedHistory` for illiquid-token
/// distortions (the `LAPTOP` pattern), missing prices, and silent RPC truncations.
#[must_use]
pub fn audit_anomalies(history: &CompactedHistory) -> AuditReport {
    let mut findings = Vec::new();
    let mut recent_pool_counts: Vec<usize> = Vec::new();

    for day in &history.market_days {
        if recent_pool_counts.len() >= 3 {
            let mut sorted = recent_pool_counts.clone();
            sorted.sort_unstable();
            let median = sorted[sorted.len() / 2];
            if median >= 5 && day.pools.len() * 5 < median {
                findings.push(AnomalyFinding::SharpPoolCountDrop {
                    day: day.day,
                    pool_count: day.pools.len(),
                    rolling_median: median,
                });
            }
        }
        recent_pool_counts.push(day.pools.len());
        if recent_pool_counts.len() > 7 {
            recent_pool_counts.remove(0);
        }

        let token_tvls = deepest_token_tvl_map(&day.pools);
        let mut gross_by_token: HashMap<TokenId, (String, f64)> = HashMap::new();
        let mut day_total_gross = 0.0_f64;

        for pool in &day.pools {
            for rew in &pool.rewards {
                if rew.amount > 0.0 && rew.spot_price_usd <= 0.0 {
                    findings.push(AnomalyFinding::UnpricedRewardToken {
                        day: day.day,
                        token: rew.token.clone(),
                        symbol: rew.symbol.clone(),
                        amount: rew.amount,
                    });
                }
                let g = rew.gross_usd();
                day_total_gross += g;
                gross_by_token
                    .entry(rew.token.clone())
                    .and_modify(|(_, sum)| *sum += g)
                    .or_insert_with(|| (rew.symbol.clone(), g));
            }
        }

        if day_total_gross > 0.0 {
            for (tok, (sym, gross)) in gross_by_token {
                let share_pct = (gross / day_total_gross) * 100.0;
                let deepest_tvl = token_tvls.get(&tok).copied().unwrap_or(0.0);
                if share_pct > 30.0 && deepest_tvl < 50_000.0 {
                    findings.push(AnomalyFinding::IlliquidTokenDominance {
                        day: day.day,
                        token: tok,
                        symbol: sym,
                        gross_usd: gross,
                        share_of_day_pct: share_pct,
                        deepest_tvl_usd: deepest_tvl,
                    });
                }
            }
        }
    }

    AuditReport {
        days_scanned: history.market_days.len(),
        findings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::market::{
        FinalizedMarketDay, PoolDayFacts, PoolKind, ProtocolEra, RewardSource, SCHEMA_VERSION,
        TokenReward,
    };
    use crate::types::PoolId;
    use crate::voter::FinalizedVoterDay;
    use std::collections::BTreeMap;

    #[test]
    fn audit_flags_illiquid_laptop_pattern_and_missing_prices() {
        let day = UtcDay::parse_iso("2026-09-10").unwrap();
        let pool_id = PoolId::parse("0x1111111111111111111111111111111111111111").unwrap();
        let usdc = TokenId::parse("0x833589fcd6edb6e08f4c7c32d4f71b54bda02913").unwrap();
        let laptop = TokenId::parse("0xb095274743941e953c746f9c228da9c18bb6ec29").unwrap();
        let mystery = TokenId::parse("0x9999999999999999999999999999999999999999").unwrap();

        let history = CompactedHistory {
            schema_version: SCHEMA_VERSION,
            market_days: vec![FinalizedMarketDay {
                schema_version: SCHEMA_VERSION,
                day,
                era: ProtocolEra::LegacyV2,
                start_block: None,
                start_timestamp: None,
                block_number: 51_104_227,
                block_timestamp: day.end_ts() - 600,
                duration_hours: 168.0,
                aero_price_usd: 0.55,
                token_quote_curves: BTreeMap::new(),
                pools: vec![PoolDayFacts {
                    pool_id,
                    gauge_id: None,
                    symbol: "LAPTOP / USDC (V2)".to_string(),
                    token0: laptop.clone(),
                    token1: usdc,
                    kind: PoolKind::VolatileV2,
                    fee_tier: Bps::new(30).unwrap(),
                    tvl_usd: 1_355.0,
                    total_votes_aero: 100_000.0,
                    aero_earning_share: None,
                    gauge_cap_votes: None,
                    rewards: vec![
                        TokenReward {
                            token: laptop,
                            symbol: "LAPTOP".to_string(),
                            amount: 1_715.0,
                            spot_price_usd: 1.84,
                            source: RewardSource::BribeIncentive,
                        },
                        TokenReward {
                            token: mystery,
                            symbol: "MYST".to_string(),
                            amount: 100.0,
                            spot_price_usd: 0.0,
                            source: RewardSource::BribeIncentive,
                        },
                    ],
                }],
            }],
            voter_days: Vec::new(),
        };

        let report = audit_anomalies(&history);
        assert!(report
            .findings
            .iter()
            .any(|f| matches!(f, AnomalyFinding::IlliquidTokenDominance { symbol, .. } if symbol == "LAPTOP")));
        assert!(report.findings.iter().any(
            |f| matches!(f, AnomalyFinding::UnpricedRewardToken { symbol, .. } if symbol == "MYST")
        ));
    }

    #[test]
    fn calibration_passes_when_observed_apr_matches_ground_truth_and_fails_on_drift() {
        let d1 = UtcDay::parse_iso("2026-11-01").unwrap();
        let d2 = UtcDay::parse_iso("2026-11-02").unwrap();
        let pool_id = PoolId::parse("0x1111111111111111111111111111111111111111").unwrap();
        let usdc = TokenId::parse("0x833589fcd6edb6e08f4c7c32d4f71b54bda02913").unwrap();
        let weth = TokenId::parse("0x4200000000000000000000000000000000000006").unwrap();

        // 100k votes out of 1M = 10% share; $1000 daily rev -> $100/day on $100k stake -> 36.5% APR
        let make = |day: UtcDay| FinalizedMarketDay {
            schema_version: SCHEMA_VERSION,
            day,
            era: ProtocolEra::V3,
            start_block: None,
            start_timestamp: None,
            block_number: 55_000_000,
            block_timestamp: day.end_ts() - 60,
            duration_hours: 24.0,
            aero_price_usd: 1.0,
            token_quote_curves: BTreeMap::new(),
            pools: vec![PoolDayFacts {
                pool_id: pool_id.clone(),
                gauge_id: None,
                symbol: "WETH / USDC (CL)".to_string(),
                token0: weth.clone(),
                token1: usdc.clone(),
                kind: PoolKind::SlipstreamV3,
                fee_tier: Bps::new(5).unwrap(),
                tvl_usd: 20_000_000.0,
                total_votes_aero: 1_000_000.0,
                aero_earning_share: None,
                gauge_cap_votes: None,
                rewards: vec![TokenReward {
                    token: usdc.clone(),
                    symbol: "USDC".to_string(),
                    amount: 1_000.0,
                    spot_price_usd: 1.0,
                    source: RewardSource::TradingFee,
                }],
            }],
        };

        let market_days = vec![make(d1), make(d2)];
        let voter_days = vec![FinalizedVoterDay {
            schema_version: SCHEMA_VERSION,
            voter: ObservedVoterId::FortyAcres,
            day: d1,
            era: ProtocolEra::V3,
            block_number: 55_000_000,
            block_timestamp: d1.end_ts() - 60,
            total_allocated_aero: 100_000.0,
            weights: BTreeMap::from([(pool_id, 1.0)]),
        }];
        let history = CompactedHistory {
            schema_version: SCHEMA_VERSION,
            market_days,
            voter_days,
        };

        let matching_fixture = CalibrationFixture {
            voter: ObservedVoterId::FortyAcres,
            max_mae_pct: 2.0,
            max_week_drift_pct: 5.0,
            weeks: vec![CalibrationTarget {
                label: "Nov 1-2".to_string(),
                week_start: d1,
                week_end: d2,
                expected_apr_pct: 36.5,
            }],
        };
        let ok_report = verify_calibration(&history, &matching_fixture, &LiquidationModel::gross());
        assert!(ok_report.passed, "expected pass, got {ok_report:?}");

        let drifted_fixture = CalibrationFixture {
            weeks: vec![CalibrationTarget {
                label: "Nov 1-2".to_string(),
                week_start: d1,
                week_end: d2,
                expected_apr_pct: 20.0,
            }],
            ..matching_fixture
        };
        let fail_report =
            verify_calibration(&history, &drifted_fixture, &LiquidationModel::gross());
        assert!(!fail_report.passed);
        assert!((fail_report.mae_pct - 16.5).abs() < 1e-6);
    }
}
