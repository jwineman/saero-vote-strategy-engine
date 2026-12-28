use crate::types::{Bps, DAY_SECS, GaugeId, PoolId, TokenId, UtcDay};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const SCHEMA_VERSION: u16 = 1;

/// One archive-quoted liquidation point from on-chain `Metaquoter.quoteExactInput`
/// at a finalized day's settlement block.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct QuotePoint {
    pub size_usd: f64,
    pub net_usdc: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtocolEra {
    LegacyV2,
    V3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PoolKind {
    SlipstreamV3,
    VolatileV2,
    StableV2,
}

/// Components of a pool's zero-leak **Exchange Revenue** (`app.aero.xyz/docs`)
/// streaming pro-rata to allocated `sAERO` voters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RewardSource {
    /// Swap fees from AERO-earning LPs (including Slipstream V3 dynamic fees).
    /// When indexed from `VotingRewardsManager.feeRewardPerVotingPower()`, this
    /// also includes any MEV tax routed through the contract's fee accumulator.
    TradingFee,
    /// Continuous Liquidity Payments (bribe incentives) paid directly to voters.
    BribeIncentive,
    /// Slipstream V3 MEV capture / priority-fee tax, when broken out separately
    /// from `TradingFee`.
    Mev,
}

impl RewardSource {
    /// Returns `true` for volatility-driven pool fee flow (`TradingFee` and `Mev`),
    /// as distinct from scheduled `BribeIncentive` Liquidity Payments.
    #[must_use]
    pub const fn is_fee_stream(self) -> bool {
        matches!(self, Self::TradingFee | Self::Mev)
    }
}

/// Raw per-token reward emitted by a pool on a finalized day.
/// No slippage, gas, or protocol fee is baked in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TokenReward {
    pub token: TokenId,
    pub symbol: String,
    pub amount: f64,
    pub spot_price_usd: f64,
    pub source: RewardSource,
}

impl TokenReward {
    #[must_use]
    pub fn gross_usd(&self) -> f64 {
        (self.amount * self.spot_price_usd).max(0.0)
    }
}

/// Immutable on-chain facts for one Aerodrome pool on one finalized day.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PoolDayFacts {
    pub pool_id: PoolId,
    pub gauge_id: Option<GaugeId>,
    pub symbol: String,
    pub token0: TokenId,
    pub token1: TokenId,
    pub kind: PoolKind,
    pub fee_tier: Bps,
    /// Total pool TVL in USD (both AERO-earning and Fee-earning LPs).
    /// Accurate for swap liquidation depth, NOT equal to AERO-earning TVL.
    pub tvl_usd: f64,
    /// Optional fraction (`0.0..=1.0`) of pool liquidity staked in the gauge in
    /// AERO-earning mode (whose trading fees route to `sAERO` voters), per `app.aero.xyz/docs`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aero_earning_share: Option<f64>,
    pub total_votes_aero: f64,
    /// Optional vote threshold where the gauge hits its **LP AERO emission cap**
    /// (`app.aero.xyz/docs`). Does NOT block sAERO allocations or Exchange Revenue.
    pub gauge_cap_votes: Option<f64>,
    pub rewards: Vec<TokenReward>,
}

impl PoolDayFacts {
    /// Returns `true` when total votes reached the pool's LP AERO emission cap.
    /// Per `app.aero.xyz/docs`, capped gauges stop minting additional AERO rewards to LPs
    /// from new votes, but sAERO voters can still allocate and earn pro-rata Exchange Revenue.
    #[must_use]
    pub fn is_capped(&self) -> bool {
        self.gauge_cap_votes
            .is_some_and(|cap| cap > 0.0 && self.total_votes_aero >= cap * 0.995)
    }

    #[must_use]
    pub fn aero_earning_tvl_usd(&self) -> Option<f64> {
        self.aero_earning_share
            .filter(|s| s.is_finite() && (0.0..=1.0).contains(s))
            .map(|s| self.tvl_usd * s)
    }

    #[must_use]
    pub fn gross_revenue_usd(&self) -> f64 {
        self.rewards.iter().map(TokenReward::gross_usd).sum()
    }

    /// Sums volatility-driven fee-stream revenue (`TradingFee` + `Mev`),
    /// excluding scheduled `BribeIncentive` Liquidity Payments.
    #[must_use]
    pub fn fee_stream_usd(&self) -> f64 {
        self.rewards
            .iter()
            .filter(|r| r.source.is_fee_stream())
            .map(TokenReward::gross_usd)
            .sum()
    }

    /// Annualizes/normalizes fee-stream revenue to a 24h daily rate for an interval of `duration_hours`.
    #[must_use]
    pub fn fee_stream_daily_usd(&self, duration_hours: f64) -> f64 {
        self.fee_stream_usd() * (24.0 / duration_hours.max(1e-6))
    }

    /// Daily fee-stream yield on total pool TVL (`fee_stream_daily_usd / tvl_usd`).
    #[must_use]
    pub fn fee_to_tvl_daily(&self, duration_hours: f64) -> f64 {
        if self.tvl_usd > 0.0 && self.tvl_usd.is_finite() {
            self.fee_stream_daily_usd(duration_hours) / self.tvl_usd
        } else {
            0.0
        }
    }
}

/// Immutable, finalized on-chain market snapshot for one block-bounded interval
/// (`24h` when calm, or finer e.g. `3h` adaptive intervals during volatility bursts).
/// Never contains in-progress partial intervals or derived APRs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FinalizedMarketDay {
    pub schema_version: u16,
    pub day: UtcDay,
    pub era: ProtocolEra,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_block: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_timestamp: Option<i64>,
    pub block_number: u64,
    pub block_timestamp: i64,
    pub duration_hours: f64,
    pub aero_price_usd: f64,
    pub pools: Vec<PoolDayFacts>,
    /// Optional archive-quoted liquidation curves (`TokenId -> sorted QuotePoint`s)
    /// captured at `block_number` via Aerodrome `Metaquoter`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub token_quote_curves: BTreeMap<TokenId, Vec<QuotePoint>>,
}

/// Alias signaling that `FinalizedMarketDay` serves as a generic block-bounded
/// interval (`24h` calm days or finer intraday slices) across the backtest engine.
pub type MarketInterval = FinalizedMarketDay;

impl FinalizedMarketDay {
    /// End Unix timestamp of this interval (the archive settlement block timestamp).
    #[must_use]
    pub const fn interval_end_ts(&self) -> i64 {
        self.block_timestamp
    }

    /// Start Unix timestamp of this interval (falls back to `block_timestamp - duration_hours`
    /// for legacy daily snapshots written before `start_timestamp` was recorded).
    #[must_use]
    pub fn interval_start_ts(&self) -> i64 {
        self.start_timestamp.unwrap_or_else(|| {
            self.block_timestamp - (self.duration_hours.max(1.0) * 3_600.0) as i64
        })
    }
}

/// Tolerance absorbing minor Base block-timestamp jitter around exact 24h UTC boundaries.
const BOUNDARY_TOLERANCE_SECS: i64 = 300;

/// Returns the trailing contiguous slice covering up to `window_days` elapsed UTC days
/// ending at `history.last().block_timestamp` (matches `history[len - N..]` on a 24h grid,
/// and handles mixed `24h` + `3h` adaptive intervals identically).
#[must_use]
pub fn trailing_window_days(
    history: &[FinalizedMarketDay],
    window_days: usize,
) -> &[FinalizedMarketDay] {
    let Some(latest) = history.last() else {
        return &[];
    };
    let span_secs = (window_days.max(1).saturating_sub(1) as i64) * DAY_SECS;
    let cutoff = latest.block_timestamp - span_secs - BOUNDARY_TOLERANCE_SECS;
    let start = history
        .iter()
        .position(|d| d.block_timestamp >= cutoff)
        .unwrap_or(history.len() - 1);
    &history[start..]
}

/// Returns the latest finalized snapshot whose `block_timestamp` is at or before
/// `latest.block_timestamp - days_ago * 86_400` (matches `history[len - 1 - days_ago]`
/// on a uniform 24h grid, and handles arbitrary `3h` / adaptive intervals).
#[must_use]
pub fn snapshot_days_ago(
    history: &[FinalizedMarketDay],
    days_ago: usize,
) -> Option<&FinalizedMarketDay> {
    let latest = history.last()?;
    let target_ts = latest.block_timestamp - (days_ago as i64) * DAY_SECS + BOUNDARY_TOLERANCE_SECS;
    history
        .iter()
        .rev()
        .find(|d| d.block_timestamp <= target_ts)
}

/// Separate type for in-progress "today" — cannot be passed into `run_backtest`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveMarketState {
    pub as_of_ts: i64,
    pub elapsed_hours: f64,
    pub aero_price_usd: f64,
    pub pools: Vec<PoolDayFacts>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aero_earning_tvl_validates_share_bounds() {
        let mut pool = PoolDayFacts {
            pool_id: PoolId::parse("0x0000000000000000000000000000000000000001").unwrap(),
            gauge_id: None,
            symbol: "WETH / USDC (CL)".to_string(),
            token0: TokenId::parse("0x4200000000000000000000000000000000000006").unwrap(),
            token1: TokenId::parse("0x833589fcd6edb6e08f4c7c32d4f71b54bda02913").unwrap(),
            kind: PoolKind::SlipstreamV3,
            fee_tier: Bps::new(5).unwrap(),
            tvl_usd: 1_000_000.0,
            aero_earning_share: None,
            total_votes_aero: 500_000.0,
            gauge_cap_votes: None,
            rewards: Vec::new(),
        };
        assert_eq!(pool.aero_earning_tvl_usd(), None);

        pool.aero_earning_share = Some(0.6);
        assert_eq!(pool.aero_earning_tvl_usd(), Some(600_000.0));

        pool.aero_earning_share = Some(1.5);
        assert_eq!(pool.aero_earning_tvl_usd(), None);

        pool.aero_earning_share = Some(f64::NAN);
        assert_eq!(pool.aero_earning_tvl_usd(), None);
    }

    #[test]
    fn trailing_window_and_snapshot_days_ago_work_with_mixed_intervals() {
        let mk = |iso: &str, hour_end: i64, dur_h: f64| FinalizedMarketDay {
            schema_version: SCHEMA_VERSION,
            day: UtcDay::parse_iso(iso).unwrap(),
            era: ProtocolEra::V3,
            start_block: None,
            start_timestamp: None,
            block_number: 1,
            block_timestamp: UtcDay::parse_iso(iso).unwrap().start_ts() + hour_end * 3_600,
            duration_hours: dur_h,
            aero_price_usd: 0.5,
            pools: Vec::new(),
            token_quote_curves: BTreeMap::new(),
        };
        let mut hist = vec![
            mk("2026-11-01", 24, 24.0),
            mk("2026-11-02", 24, 24.0),
            mk("2026-11-03", 24, 24.0),
            mk("2026-11-04", 24, 24.0),
            mk("2026-11-05", 24, 24.0),
        ];
        // Split 2026-11-06 into 8 × 3h intervals.
        for k in 1..=8 {
            hist.push(mk("2026-11-06", k * 3, 3.0));
        }

        let d3 = snapshot_days_ago(&hist, 3).unwrap();
        assert_eq!(d3.day.to_iso(), "2026-11-03");

        let w3 = trailing_window_days(&hist, 3);
        assert_eq!(w3.first().unwrap().day.to_iso(), "2026-11-04");
        assert_eq!(w3.len(), 10); // Nov 4 (24h) + Nov 5 (24h) + 8 × 3h on Nov 6
    }
}
