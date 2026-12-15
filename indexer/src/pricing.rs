use crate::rpc::{RpcError, RpcPool, pad_addr, pad_u256, parse_u256_f64, selector};
use crate::sync::{AERO_TOKEN, V3_AERO_TOKEN};
use aero_autovoter_core::market::{PoolKind, QuotePoint};
use aero_autovoter_core::types::{Address, PoolId, TokenId};
use std::collections::{BTreeMap, HashMap};

pub const USDC_TOKEN: &str = "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913";
pub const WETH_TOKEN: &str = "0x4200000000000000000000000000000000000006";
/// Aerodrome V3 Slipstream `Metaquoter` on Base (`dromos-labs/metadex-slipstream-public`).
pub const METAQUOTER: &str = "0x1ddfec5058180c207f55bb77d95acdd0d8227868";

/// Minimum quote-side reserve (in USD) required to trust an on-chain pool for spot pricing.
/// `$25,000` on the quote leg corresponds to `>= $50,000` two-sided pool TVL, matching
/// `calibration::audit_anomalies`'s illiquid-token threshold.
pub const ONCHAIN_PRICE_MIN_QUOTE_RESERVE_USD: f64 = 25_000.0;

/// Standard USD notional trade sizes quoted against Base archive `Metaquoter` at `blk_end`.
pub const QUOTE_LADDER_USD: [f64; 4] = [100.0, 1_000.0, 10_000.0, 50_000.0];

const Q96: f64 = 79_228_162_514_264_337_593_543_950_336.0; // 2^96

/// Observed on-chain state for one pool at an archive block, used to derive
/// liquid token spot prices and `Metaquoter` liquidation routes.
#[derive(Debug, Clone)]
pub struct PoolPriceObservation {
    pub pool_id: PoolId,
    pub kind: PoolKind,
    pub token0: Address,
    pub token1: Address,
    pub bal0: f64,
    pub bal1: f64,
    /// On-chain spot price of 1 `token0` denominated in `token1`.
    pub t1_per_t0: f64,
}

/// Converts Slipstream V3 `slot0().sqrtPriceX96` into `token1` per 1 `token0`.
#[must_use]
pub fn price_t1_per_t0_from_sqrt_price_x96(
    sqrt_price_x96: f64,
    dec0: i32,
    dec1: i32,
) -> Option<f64> {
    if !sqrt_price_x96.is_finite() || sqrt_price_x96 <= 0.0 {
        return None;
    }
    let ratio = sqrt_price_x96 / Q96;
    let price = ratio * ratio * 10_f64.powi(dec0 - dec1);
    (price.is_finite() && price > 0.0).then_some(price)
}

/// Converts V2 pool token reserves into `token1` per 1 `token0`.
#[must_use]
pub fn price_t1_per_t0_from_reserves(bal0: f64, bal1: f64) -> Option<f64> {
    if !bal0.is_finite() || !bal1.is_finite() || bal0 <= 0.0 || bal1 <= 0.0 {
        return None;
    }
    let price = bal1 / bal0;
    (price.is_finite() && price > 0.0).then_some(price)
}

/// Derives on-chain USD spot prices for all liquid tokens via:
/// - **Hop 0**: `USDC = $1.00`
/// - **Hop 1**: Direct `USDC` pools with `usdc_reserve >= min_quote_reserve_usd` (deepest pool wins)
/// - **Hop 2**: Pools paired with liquid `WETH` or `AERO` where `quote_reserve_usd >= min_quote_reserve_usd`
#[must_use]
pub fn resolve_onchain_prices(
    observations: &[PoolPriceObservation],
    min_quote_reserve_usd: f64,
) -> HashMap<Address, f64> {
    let Ok(usdc) = Address::parse(USDC_TOKEN) else {
        return HashMap::new();
    };
    let Ok(weth) = Address::parse(WETH_TOKEN) else {
        return HashMap::new();
    };
    let Ok(aero_v2) = Address::parse(AERO_TOKEN) else {
        return HashMap::new();
    };
    let Ok(aero_v3) = Address::parse(V3_AERO_TOKEN) else {
        return HashMap::new();
    };

    let mut prices: HashMap<Address, f64> = HashMap::new();
    prices.insert(usdc.clone(), 1.0);

    // Hop 1: direct USDC pairs (deepest USDC reserve wins).
    let mut hop1_best: HashMap<Address, (f64, f64)> = HashMap::new();
    for obs in observations {
        if !obs.t1_per_t0.is_finite() || obs.t1_per_t0 <= 0.0 {
            continue;
        }
        let (other, quote_usd, other_price) = if obs.token0 == usdc {
            (obs.token1.clone(), obs.bal0, 1.0 / obs.t1_per_t0)
        } else if obs.token1 == usdc {
            (obs.token0.clone(), obs.bal1, obs.t1_per_t0)
        } else {
            continue;
        };
        if quote_usd >= min_quote_reserve_usd && other_price.is_finite() && other_price > 0.0 {
            hop1_best
                .entry(other)
                .and_modify(|(best_depth, best_px)| {
                    if quote_usd > *best_depth {
                        *best_depth = quote_usd;
                        *best_px = other_price;
                    }
                })
                .or_insert((quote_usd, other_price));
        }
    }
    for (tok, (_, px)) in hop1_best {
        prices.insert(tok, px);
    }
    sync_aero_alias(&mut prices, &aero_v2, &aero_v3);

    // Hop 2: pairs against priced liquid anchors (WETH, AERO, V3_AERO).
    let anchors: Vec<(Address, f64)> = [weth, aero_v2.clone(), aero_v3.clone()]
        .into_iter()
        .filter_map(|a| prices.get(&a).copied().map(|px| (a, px)))
        .collect();

    let mut hop2_best: HashMap<Address, (f64, f64)> = HashMap::new();
    for obs in observations {
        if !obs.t1_per_t0.is_finite() || obs.t1_per_t0 <= 0.0 {
            continue;
        }
        for (anchor, anchor_px) in &anchors {
            let (other, quote_usd, other_price) = if obs.token0 == *anchor {
                (
                    obs.token1.clone(),
                    obs.bal0 * anchor_px,
                    anchor_px / obs.t1_per_t0,
                )
            } else if obs.token1 == *anchor {
                (
                    obs.token0.clone(),
                    obs.bal1 * anchor_px,
                    anchor_px * obs.t1_per_t0,
                )
            } else {
                continue;
            };
            if prices.contains_key(&other) {
                continue;
            }
            if quote_usd >= min_quote_reserve_usd && other_price.is_finite() && other_price > 0.0 {
                hop2_best
                    .entry(other)
                    .and_modify(|(best_depth, best_px)| {
                        if quote_usd > *best_depth {
                            *best_depth = quote_usd;
                            *best_px = other_price;
                        }
                    })
                    .or_insert((quote_usd, other_price));
            }
        }
    }
    for (tok, (_, px)) in hop2_best {
        prices.insert(tok, px);
    }
    sync_aero_alias(&mut prices, &aero_v2, &aero_v3);

    prices
}

fn sync_aero_alias(prices: &mut HashMap<Address, f64>, aero_v2: &Address, aero_v3: &Address) {
    if let Some(&px) = prices.get(aero_v3) {
        prices.entry(aero_v2.clone()).or_insert(px);
    } else if let Some(&px) = prices.get(aero_v2) {
        prices.entry(aero_v3.clone()).or_insert(px);
    }
}

/// Finds the deepest 1-hop (`[token -> USDC]`) or 2-hop (`[token -> WETH/AERO -> USDC]`)
/// Aerodrome pool route to USDC for `Metaquoter.quoteExactInput`.
#[must_use]
pub fn find_usdc_routes(
    observations: &[PoolPriceObservation],
    prices: &HashMap<Address, f64>,
) -> HashMap<Address, Vec<PoolId>> {
    let Ok(usdc) = Address::parse(USDC_TOKEN) else {
        return HashMap::new();
    };
    let Ok(weth) = Address::parse(WETH_TOKEN) else {
        return HashMap::new();
    };
    let Ok(aero_v2) = Address::parse(AERO_TOKEN) else {
        return HashMap::new();
    };
    let Ok(aero_v3) = Address::parse(V3_AERO_TOKEN) else {
        return HashMap::new();
    };

    // Best direct pool to USDC per token (by USDC reserve).
    let mut direct: HashMap<Address, (f64, PoolId)> = HashMap::new();
    for obs in observations {
        let (other, depth) = if obs.token0 == usdc {
            (&obs.token1, obs.bal0)
        } else if obs.token1 == usdc {
            (&obs.token0, obs.bal1)
        } else {
            continue;
        };
        if depth <= 0.0 {
            continue;
        }
        direct
            .entry(other.clone())
            .and_modify(|(best_d, best_p)| {
                if depth > *best_d {
                    *best_d = depth;
                    *best_p = obs.pool_id.clone();
                }
            })
            .or_insert_with(|| (depth, obs.pool_id.clone()));
    }

    let mut routes: HashMap<Address, Vec<PoolId>> = direct
        .iter()
        .map(|(tok, (_, pid))| (tok.clone(), vec![pid.clone()]))
        .collect();

    // 2-hop routes via WETH or AERO for tokens without a direct USDC pool.
    let anchor_hops: Vec<(Address, f64, PoolId)> = [weth, aero_v3, aero_v2]
        .into_iter()
        .filter_map(|a| {
            let px = prices.get(&a).copied()?;
            let (_, usdc_pool) = direct.get(&a)?;
            Some((a, px, usdc_pool.clone()))
        })
        .collect();

    let mut two_hop: HashMap<Address, (f64, Vec<PoolId>)> = HashMap::new();
    for obs in observations {
        for (anchor, anchor_px, anchor_to_usdc) in &anchor_hops {
            let (other, depth_usd) = if obs.token0 == *anchor {
                (&obs.token1, obs.bal0 * anchor_px)
            } else if obs.token1 == *anchor {
                (&obs.token0, obs.bal1 * anchor_px)
            } else {
                continue;
            };
            if *other == usdc || routes.contains_key(other) || depth_usd <= 0.0 {
                continue;
            }
            two_hop
                .entry(other.clone())
                .and_modify(|(best_d, best_r)| {
                    if depth_usd > *best_d {
                        *best_d = depth_usd;
                        *best_r = vec![obs.pool_id.clone(), anchor_to_usdc.clone()];
                    }
                })
                .or_insert_with(|| (depth_usd, vec![obs.pool_id.clone(), anchor_to_usdc.clone()]));
        }
    }
    for (tok, (_, route)) in two_hop {
        routes.insert(tok, route);
    }

    routes
}

/// Encodes `IMetaquoter.quoteExactInput(address[],address,uint256)` calldata.
#[must_use]
pub fn encode_quote_exact_input(
    pools: &[PoolId],
    token_in: &Address,
    amount_in_raw: u128,
) -> String {
    let sel = selector("quoteExactInput(address[],address,uint256)");
    let offset = pad_u256(96); // 3 head words: offset(pools), tokenIn, amountIn
    let tok = pad_addr(token_in);
    let amt = format!("{amount_in_raw:064x}");
    let len = pad_u256(pools.len() as u64);
    let mut data = format!("{sel}{offset}{tok}{amt}{len}");
    for pool in pools {
        data.push_str(&pad_addr(pool.address()));
    }
    data
}

/// Queries Base archive `Metaquoter.quoteExactInput` at `block_tag` for each
/// `(token, decimals, spot_price_usd)` across `QUOTE_LADDER_USD`, returning
/// monotonically increasing `QuotePoint` curves per token.
pub async fn fetch_archive_quote_curves(
    rpc: &RpcPool,
    block_tag: &str,
    tokens: &[(TokenId, i32, f64)],
    routes: &HashMap<Address, Vec<PoolId>>,
) -> Result<BTreeMap<TokenId, Vec<QuotePoint>>, RpcError> {
    let Ok(usdc) = Address::parse(USDC_TOKEN) else {
        return Ok(BTreeMap::new());
    };

    let mut calls: Vec<(&str, String)> = Vec::new();
    let mut meta: Vec<(TokenId, f64)> = Vec::new();

    for (tok_id, dec, px) in tokens {
        if *tok_id.address() == usdc || !px.is_finite() || *px <= 0.0 {
            continue;
        }
        let Some(route) = routes.get(tok_id.address()) else {
            continue;
        };
        for &size_usd in &QUOTE_LADDER_USD {
            let raw_f64 = (size_usd / px) * 10_f64.powi(*dec);
            if !raw_f64.is_finite() || raw_f64 < 1.0 || raw_f64 > (u128::MAX as f64) * 0.5 {
                continue;
            }
            let raw_amt = raw_f64 as u128;
            calls.push((
                METAQUOTER,
                encode_quote_exact_input(route, tok_id.address(), raw_amt),
            ));
            meta.push((tok_id.clone(), size_usd));
        }
    }

    if calls.is_empty() {
        return Ok(BTreeMap::new());
    }

    let results = rpc.eth_call_batch(&calls, block_tag).await?;
    let mut curves: BTreeMap<TokenId, Vec<QuotePoint>> = BTreeMap::new();
    for ((tok_id, size_usd), res_opt) in meta.into_iter().zip(results) {
        let Some(raw) = res_opt else {
            continue;
        };
        let clean = raw.strip_prefix("0x").unwrap_or(&raw);
        if clean.len() < 64 {
            continue;
        }
        let amount_out_usdc = parse_u256_f64(Some(&clean[0..64])) / 1e6;
        if amount_out_usdc.is_finite() && amount_out_usdc > 0.0 {
            curves.entry(tok_id).or_default().push(QuotePoint {
                size_usd,
                net_usdc: amount_out_usdc,
            });
        }
    }

    // Keep only curves sorted by size_usd with strictly positive, non-decreasing outputs.
    for pts in curves.values_mut() {
        pts.sort_by(|a, b| a.size_usd.total_cmp(&b.size_usd));
        let mut cleaned: Vec<QuotePoint> = Vec::with_capacity(pts.len());
        for pt in pts.iter().copied() {
            if cleaned
                .last()
                .is_none_or(|prev| pt.net_usdc >= prev.net_usdc)
            {
                cleaned.push(pt);
            }
        }
        *pts = cleaned;
    }
    curves.retain(|_, v| !v.is_empty());

    Ok(curves)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqrt_price_x96_matches_live_weth_usdc_archive_price() {
        // Real slot0().sqrtPriceX96 from Base block 66624126 on WETH (18) / USDC (6):
        // 0x00000000000000000000000000000000000000000002636e87577fe3f5b53114
        let sqrt_p = parse_u256_f64(Some(
            "0x00000000000000000000000000000000000000000002636e87577fe3f5b53114",
        ));
        let px = price_t1_per_t0_from_sqrt_price_x96(sqrt_p, 18, 6).unwrap();
        assert!(
            (px - 1328.18).abs() < 0.05,
            "expected ~$1328.18 WETH/USDC, got {px:.4}"
        );
    }

    #[test]
    fn resolve_onchain_prices_uses_deepest_liquid_pool_and_ignores_thin_spoof_pools() {
        let usdc = Address::parse(USDC_TOKEN).unwrap();
        let weth = Address::parse(WETH_TOKEN).unwrap();
        let aero = Address::parse(V3_AERO_TOKEN).unwrap();
        let illiquid = Address::parse("0x1111111111111111111111111111111111111111").unwrap();

        let p1 = PoolId::parse("0x4a7af46bc8abc00048c6c7920a1488daf568366c").unwrap();
        let p2 = PoolId::parse("0x2a430bebd2082d8e05d56d64dede8944279bbc24").unwrap();
        let p3 = PoolId::parse("0xc85d5cb72d1aad6f152a8decad228ae4a59ac9b3").unwrap();
        let p4 = PoolId::parse("0x9999999999999999999999999999999999999999").unwrap();

        let obs = vec![
            // Thin spoof pool for WETH ($5k USDC reserve < $25k threshold) -> ignored
            PoolPriceObservation {
                pool_id: p2,
                kind: PoolKind::VolatileV2,
                token0: weth.clone(),
                token1: usdc.clone(),
                bal0: 1.0,
                bal1: 5_000.0,
                t1_per_t0: 5_000.0,
            },
            // Deep WETH/USDC pool ($3M USDC reserve) -> WETH = $1328
            PoolPriceObservation {
                pool_id: p1,
                kind: PoolKind::SlipstreamV3,
                token0: weth.clone(),
                token1: usdc.clone(),
                bal0: 2_259.0,
                bal1: 3_000_000.0,
                t1_per_t0: 1_328.0,
            },
            // Hop 2: AERO/WETH pool (100 WETH = $132,800 >= $25k) -> AERO = 0.00025 * 1328 = $0.332
            PoolPriceObservation {
                pool_id: p3,
                kind: PoolKind::SlipstreamV3,
                token0: aero.clone(),
                token1: weth.clone(),
                bal0: 400_000.0,
                bal1: 100.0,
                t1_per_t0: 0.00025,
            },
            // Illiquid microcap ($1k USDC reserve < $25k) -> excluded so DeFiLlama fallback handles it
            PoolPriceObservation {
                pool_id: p4,
                kind: PoolKind::VolatileV2,
                token0: illiquid.clone(),
                token1: usdc.clone(),
                bal0: 1_000.0,
                bal1: 1_000.0,
                t1_per_t0: 1.0,
            },
        ];

        let prices = resolve_onchain_prices(&obs, ONCHAIN_PRICE_MIN_QUOTE_RESERVE_USD);
        assert_eq!(prices.get(&usdc).copied(), Some(1.0));
        assert!((prices[&weth] - 1_328.0).abs() < 1e-6);
        assert!((prices[&aero] - 0.332).abs() < 1e-6);
        // Legacy AERO_TOKEN should also be aliased 1:1
        let aero_v2 = Address::parse(AERO_TOKEN).unwrap();
        assert!((prices[&aero_v2] - 0.332).abs() < 1e-6);
        assert!(
            !prices.contains_key(&illiquid),
            "thin pool below $25k quote reserve must not produce an on-chain price"
        );
    }

    #[test]
    fn find_usdc_routes_selects_direct_and_two_hop_paths() {
        let usdc = Address::parse(USDC_TOKEN).unwrap();
        let weth = Address::parse(WETH_TOKEN).unwrap();
        let aero = Address::parse(V3_AERO_TOKEN).unwrap();
        let p_weth_usdc = PoolId::parse("0x4a7af46bc8abc00048c6c7920a1488daf568366c").unwrap();
        let p_aero_weth = PoolId::parse("0xc85d5cb72d1aad6f152a8decad228ae4a59ac9b3").unwrap();

        let obs = vec![
            PoolPriceObservation {
                pool_id: p_weth_usdc.clone(),
                kind: PoolKind::SlipstreamV3,
                token0: weth.clone(),
                token1: usdc.clone(),
                bal0: 2_000.0,
                bal1: 3_000_000.0,
                t1_per_t0: 1_500.0,
            },
            PoolPriceObservation {
                pool_id: p_aero_weth.clone(),
                kind: PoolKind::SlipstreamV3,
                token0: aero.clone(),
                token1: weth.clone(),
                bal0: 400_000.0,
                bal1: 100.0,
                t1_per_t0: 0.00025,
            },
        ];
        let prices = resolve_onchain_prices(&obs, ONCHAIN_PRICE_MIN_QUOTE_RESERVE_USD);
        let routes = find_usdc_routes(&obs, &prices);

        assert_eq!(routes.get(&weth), Some(&vec![p_weth_usdc.clone()]));
        assert_eq!(routes.get(&aero), Some(&vec![p_aero_weth, p_weth_usdc]));
    }

    #[test]
    fn encode_quote_exact_input_matches_solidity_abi_layout() {
        let pool = PoolId::parse("0x4a7af46bc8abc00048c6c7920a1488daf568366c").unwrap();
        let weth = Address::parse(WETH_TOKEN).unwrap();
        let data = encode_quote_exact_input(&[pool], &weth, 1_000_000_000_000_000_000);
        // 0x + 8 hex selector + 5 * 64 hex words = 10 + 320 = 330 chars
        assert_eq!(data.len(), 330);
        assert!(data.starts_with(&selector("quoteExactInput(address[],address,uint256)")));
    }
}
