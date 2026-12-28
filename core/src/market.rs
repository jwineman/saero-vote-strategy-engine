use crate::types::{Bps, GaugeId, PoolId, TokenId, UtcDay};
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
    /// Optional 3-hour fee integration substeps (USD) captured during sync for intraday mining.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub substep_fees_usd: Vec<f64>,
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
}

/// Immutable, finalized on-chain market snapshot for one complete UTC day.
/// Never contains in-progress partial days or derived APRs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FinalizedMarketDay {
    pub schema_version: u16,
    pub day: UtcDay,
    pub era: ProtocolEra,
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
            substep_fees_usd: Vec::new(),
        };
        assert_eq!(pool.aero_earning_tvl_usd(), None);

        pool.aero_earning_share = Some(0.6);
        assert_eq!(pool.aero_earning_tvl_usd(), Some(600_000.0));

        pool.aero_earning_share = Some(1.5);
        assert_eq!(pool.aero_earning_tvl_usd(), None);

        pool.aero_earning_share = Some(f64::NAN);
        assert_eq!(pool.aero_earning_tvl_usd(), None);
    }
}
