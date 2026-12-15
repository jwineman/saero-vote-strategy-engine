use crate::market::{PoolDayFacts, PoolKind, QuotePoint};
use crate::types::{Bps, TokenId};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

fn default_true() -> bool {
    true
}

/// Explicit liquidation & cost parameters passed on every `BacktestRequest`
/// so users can toggle Gross vs. Net live with zero re-indexing.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LiquidationModel {
    pub apply_amm_slippage: bool,
    pub gas_per_claim_usd: f64,
    pub use_deepest_token_tvl: bool,
    #[serde(default = "default_true")]
    pub use_onchain_quotes: bool,
}

impl Default for LiquidationModel {
    fn default() -> Self {
        Self {
            apply_amm_slippage: true,
            gas_per_claim_usd: 0.03,
            use_deepest_token_tvl: true,
            use_onchain_quotes: true,
        }
    }
}

impl LiquidationModel {
    #[must_use]
    pub const fn gross() -> Self {
        Self {
            apply_amm_slippage: false,
            gas_per_claim_usd: 0.0,
            use_deepest_token_tvl: false,
            use_onchain_quotes: false,
        }
    }
}

/// Maps each canonical `TokenId` to the deepest pool TVL (USD) available on that day.
#[must_use]
pub fn deepest_token_tvl_map(pools: &[PoolDayFacts]) -> HashMap<TokenId, f64> {
    let mut map: HashMap<TokenId, f64> = HashMap::new();
    for pool in pools {
        map.entry(pool.token0.clone())
            .and_modify(|v| *v = v.max(pool.tvl_usd))
            .or_insert(pool.tvl_usd);
        map.entry(pool.token1.clone())
            .and_modify(|v| *v = v.max(pool.tvl_usd))
            .or_insert(pool.tvl_usd);
    }
    map
}

/// Piecewise-linearly interpolates an archive-quoted `Metaquoter` liquidation curve
/// (`size_usd -> net_usdc`, sorted ascending by `size_usd`).
#[must_use]
pub fn interpolate_quote_curve(curve: &[QuotePoint], gross_usd: f64) -> Option<f64> {
    if curve.is_empty() || !gross_usd.is_finite() || gross_usd <= 0.0 {
        return None;
    }
    let first = curve[0];
    if first.size_usd <= 0.0 || first.net_usdc <= 0.0 {
        return None;
    }
    if gross_usd <= first.size_usd {
        return Some(gross_usd * (first.net_usdc / first.size_usd));
    }
    for pair in curve.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if gross_usd <= b.size_usd && b.size_usd > a.size_usd {
            let t = (gross_usd - a.size_usd) / (b.size_usd - a.size_usd);
            return Some(a.net_usdc + t * (b.net_usdc - a.net_usdc));
        }
    }
    let last = curve[curve.len() - 1];
    if curve.len() >= 2 {
        let prev = curve[curve.len() - 2];
        let marginal = if last.size_usd > prev.size_usd {
            ((last.net_usdc - prev.net_usdc) / (last.size_usd - prev.size_usd)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        Some(last.net_usdc + (gross_usd - last.size_usd) * marginal)
    } else {
        Some(gross_usd * (last.net_usdc / last.size_usd))
    }
}

/// Converts a gross USD reward amount into net realizable USDC, preferring an
/// archive-quoted on-chain `Metaquoter` curve when available and enabled, and falling
/// back to the synthetic constant-product TVL model otherwise.
#[must_use]
pub fn liquidate_reward_to_usdc(
    gross_usd: f64,
    effective_tvl_usd: f64,
    fee_tier: Bps,
    pool_kind: PoolKind,
    quote_curve: Option<&[QuotePoint]>,
    model: &LiquidationModel,
) -> f64 {
    if !gross_usd.is_finite() || gross_usd <= 0.0 {
        return 0.0;
    }
    if model.apply_amm_slippage
        && model.use_onchain_quotes
        && let Some(curve) = quote_curve
        && let Some(quoted_usdc) = interpolate_quote_curve(curve, gross_usd)
    {
        return (quoted_usdc - model.gas_per_claim_usd.max(0.0)).max(0.0);
    }
    liquidate_to_usdc(gross_usd, effective_tvl_usd, fee_tier, pool_kind, model)
}

/// Converts a gross USD reward amount into net realizable USDC after AMM swap fee,
/// constant-product price impact against `effective_tvl_usd`, and claim+swap gas.
#[must_use]
pub fn liquidate_to_usdc(
    gross_usd: f64,
    effective_tvl_usd: f64,
    fee_tier: Bps,
    pool_kind: PoolKind,
    model: &LiquidationModel,
) -> f64 {
    if !gross_usd.is_finite() || gross_usd <= 0.0 {
        return 0.0;
    }
    let gas = model.gas_per_claim_usd.max(0.0);
    if !model.apply_amm_slippage {
        return (gross_usd - gas).max(0.0);
    }
    if !effective_tvl_usd.is_finite() || effective_tvl_usd <= 0.0 {
        return 0.0;
    }
    let fee_rate = fee_tier.as_fraction().max(0.0001);
    let after_fee = gross_usd * (1.0 - fee_rate).max(0.0);
    let depth_mult = match pool_kind {
        PoolKind::StableV2 => 4.0,
        PoolKind::SlipstreamV3 => 2.0,
        PoolKind::VolatileV2 => 1.0,
    };
    let effective_depth = (effective_tvl_usd * 0.5 * depth_mult).max(1.0);
    let after_slippage = after_fee * (effective_depth / (effective_depth + after_fee));
    (after_slippage - gas).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn illiquid_microcap_bribe_compresses_naturally_while_deep_pool_has_near_zero_slippage() {
        let model = LiquidationModel::default();
        // LAPTOP regression: $3,157.87 gross on $1,355 VolatileV2 pool (~$677.50 depth)
        let laptop_net = liquidate_to_usdc(
            3_157.87,
            1_355.0,
            Bps::new(30).unwrap(),
            PoolKind::VolatileV2,
            &model,
        );
        assert!(
            laptop_net > 540.0 && laptop_net < 570.0,
            "expected ~$557 net USDC for illiquid bribe, got {laptop_net:.2}"
        );

        // Deep WETH/USDC SlipstreamV3 pool ($20M TVL): <0.1% total friction
        let deep_net = liquidate_to_usdc(
            3_157.87,
            20_000_000.0,
            Bps::new(5).unwrap(),
            PoolKind::SlipstreamV3,
            &model,
        );
        assert!(
            deep_net > 3_150.0 && deep_net < 3_157.87,
            "expected near-zero slippage on deep pool, got {deep_net:.2}"
        );
    }

    #[test]
    fn gross_liquidation_model_returns_unmodified_gross_usd() {
        let gross = liquidate_to_usdc(
            1_234.56,
            100.0,
            Bps::new(30).unwrap(),
            PoolKind::VolatileV2,
            &LiquidationModel::gross(),
        );
        assert!((gross - 1_234.56).abs() < 1e-9);
    }

    #[test]
    fn archive_quote_curve_interpolates_and_overrides_synthetic_tvl_model() {
        let curve = [
            QuotePoint {
                size_usd: 100.0,
                net_usdc: 99.5,
            },
            QuotePoint {
                size_usd: 1_000.0,
                net_usdc: 980.0,
            },
            QuotePoint {
                size_usd: 10_000.0,
                net_usdc: 8_500.0,
            },
        ];
        // Midpoint between $100 (99.5) and $1000 (980.0) at $550 -> 539.75
        let mid = interpolate_quote_curve(&curve, 550.0).unwrap();
        assert!((mid - 539.75).abs() < 1e-6, "got {mid}");

        // Below smallest point scales linearly by small-trade execution rate (0.995)
        let small = interpolate_quote_curve(&curve, 50.0).unwrap();
        assert!((small - 49.75).abs() < 1e-6, "got {small}");

        // Liquidation uses archive quote curve minus $0.03 gas instead of synthetic TVL
        let model = LiquidationModel::default();
        let net = liquidate_reward_to_usdc(
            1_000.0,
            1_000_000_000.0, // huge synthetic TVL ignored when quote curve is present
            Bps::new(5).unwrap(),
            PoolKind::SlipstreamV3,
            Some(&curve),
            &model,
        );
        assert!((net - 979.97).abs() < 1e-6, "got {net}");
    }
}
