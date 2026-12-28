use crate::pricing::{
    ONCHAIN_PRICE_MIN_QUOTE_RESERVE_USD, PoolPriceObservation, fetch_archive_quote_curves,
    find_usdc_routes, price_t1_per_t0_from_reserves, price_t1_per_t0_from_sqrt_price_x96,
    resolve_onchain_prices,
};
use crate::rpc::{
    RpcPool, decode_abi_address, decode_abi_string, pad_addr, pad_u256, parse_u256_f64,
    parse_u256_u64, selector,
};
use crate::store::{LocalFileSnapshotStore, WriteError};
use crate::sync::{AERO_TOKEN, SyncError};
use aero_autovoter_core::market::{
    FinalizedMarketDay, PoolDayFacts, PoolKind, ProtocolEra, RewardSource, SCHEMA_VERSION,
    TokenReward,
};
use aero_autovoter_core::ports::SnapshotStore;
use aero_autovoter_core::types::{Address, Bps, GaugeId, PoolId, TokenId, UtcDay};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Legacy Aerodrome V2 contracts on Base (`docs/adr/0002-legacy-v2-counterfactual-backfill.md`).
pub const V2_VOTER: &str = "0x16613524e02ad97edfef371bc883f2f5d6c480a5";
pub const V2_POOL_FACTORY: &str = "0x420dd381b31aef6683db6b902084cb0ffece40da";
pub const V2_CL_FACTORY: &str = "0x5e7bb104d84c7cb9b682aac2f3d509f5f406809a";
/// Second Slipstream CL factory deployed on Base V2 (dynamic-fee CL pools).
pub const V2_CL_FACTORY_DYNAMIC: &str = "0xf8f2eb4940cfe7d13603dddd87f123820fc061ef";

/// Verified archive anchor block (`2026-10-01T13:15:15Z`).
const V2_ANCHOR_BLOCK: u64 = 52_035_584;
const V2_ANCHOR_TS: i64 = 1_790_860_515;
/// Legacy V2 epoch length (`7 days`, aligned to `Thursday 00:00:00 UTC`; Unix epoch `0` was Thursday).
pub const V2_EPOCH_SECS: i64 = 7 * 86_400;
/// Default minimum peak `veAERO` votes for zero-survivorship V2 gauge discovery (2x margin below backtest floor).
pub const DEFAULT_V2_DISCOVERY_MIN_VOTES: f64 = 100_000.0;
/// Safety cap on reward tokens scanned per `BribeVotingReward` contract to skip spam tokens.
const MAX_BRIBE_TOKENS_PER_GAUGE: u64 = 24;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct V2GaugeEntry {
    pub pool_id: PoolId,
    pub gauge_id: GaugeId,
    pub fees_reward: Option<Address>,
    pub bribe_reward: Option<Address>,
    pub kind: PoolKind,
    pub fee_tier: Bps,
    pub token0: TokenId,
    pub token1: TokenId,
    pub sym0: String,
    pub sym1: String,
    pub dec0: i32,
    pub dec1: i32,
}

impl V2GaugeEntry {
    #[must_use]
    pub fn display_symbol(&self) -> String {
        let suffix = match self.kind {
            PoolKind::SlipstreamV3 => "(CL)",
            PoolKind::VolatileV2 => "(V2)",
            PoolKind::StableV2 => "(Stable)",
        };
        format!("{} / {} {suffix}", self.sym0, self.sym1)
    }
}

/// Returns the `Thursday 00:00:00 UTC` **Legacy V2 Epoch** start timestamp containing `ts`.
#[must_use]
pub const fn v2_epoch_start(ts: i64) -> i64 {
    ts.div_euclid(V2_EPOCH_SECS) * V2_EPOCH_SECS
}

/// Cached epoch-final state shared across all 7 days of a **Legacy V2 Epoch** during `backfill-v2`.
#[derive(Debug, Clone)]
pub struct V2EpochCache {
    pub epoch_start: i64,
    pub weights_by_pool: HashMap<PoolId, f64>,
    /// Daily amortized trading fee payouts (`epoch_total / 7.0`) per pool: `(amt0, amt1)`.
    pub daily_fees_by_pool: HashMap<PoolId, (f64, f64)>,
    /// Daily amortized bribe payouts (`epoch_total / 7.0`) per pool: `(token_addr, sym, dec, amt_per_day)`.
    pub daily_bribes_by_pool: HashMap<PoolId, Vec<(Address, String, i32, f64)>>,
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn approx_v2_block(ts: i64) -> u64 {
    (V2_ANCHOR_BLOCK as i64 + (ts - V2_ANCHOR_TS) / 2)
        .saturating_sub(2_000)
        .max(1) as u64
}

/// Loads cached V2 gauges from `{data_dir}/registry/v2_gauges.json`.
pub fn load_v2_gauges(data_dir: &Path) -> Result<Vec<V2GaugeEntry>, SyncError> {
    let reg_path = data_dir.join("registry").join("v2_gauges.json");
    let raw = fs::read(&reg_path)?;
    Ok(serde_json::from_slice(&raw)?)
}

/// Discovers active legacy Aerodrome V2 gauges from `Voter.length()` / `Voter.pools(i)`
/// using start, mid, and end window snapshots to avoid survivorship bias, and caches
/// metadata in `{data_dir}/registry/v2_gauges.json`.
pub async fn discover_v2_gauges(
    rpc: &RpcPool,
    data_dir: &Path,
    start_day: UtcDay,
    end_day: UtcDay,
    min_votes_aero: f64,
) -> Result<Vec<V2GaugeEntry>, SyncError> {
    let mid_ts = (start_day.start_ts() + end_day.end_ts()) / 2;
    let (blk_start, _) = rpc
        .find_block_at_timestamp(start_day.start_ts(), approx_v2_block(start_day.start_ts()))
        .await?;
    let (blk_mid, _) = rpc.find_block_at_timestamp(mid_ts, blk_start).await?;
    let (blk_end, _) = rpc
        .find_block_at_timestamp(end_day.end_ts(), blk_mid)
        .await?;

    let tag_start = format!("0x{blk_start:x}");
    let tag_mid = format!("0x{blk_mid:x}");
    let tag_end = format!("0x{blk_end:x}");

    let sel_len = selector("length()");
    let sel_pools = selector("pools(uint256)");
    let sel_gauges = selector("gauges(address)");
    let sel_fees = selector("gaugeToFees(address)");
    let sel_bribe = selector("gaugeToBribe(address)");
    let sel_weights = selector("weights(address)");
    let sel_factory = selector("factory()");
    let sel_stable = selector("stable()");
    let sel_fee = selector("fee()");
    let sel_t0 = selector("token0()");
    let sel_t1 = selector("token1()");
    let sel_dec = selector("decimals()");
    let sel_sym = selector("symbol()");

    let len_res = rpc.eth_call_batch(&[(V2_VOTER, sel_len)], &tag_end).await?;
    let count = parse_u256_u64(len_res.first().and_then(Option::as_deref));
    let pool_calls: Vec<(&str, String)> = (0..count)
        .map(|i| (V2_VOTER, format!("{sel_pools}{}", pad_u256(i))))
        .collect();
    let pool_res = rpc.eth_call_batch(&pool_calls, &tag_end).await?;
    let raw_pools: Vec<Address> = pool_res
        .into_iter()
        .filter_map(|r| decode_abi_address(r.as_deref()))
        .collect();

    // Prune pools that never reached `min_votes_aero` across start/mid/end snapshots.
    let w_calls: Vec<(&str, String)> = raw_pools
        .iter()
        .map(|p| (V2_VOTER, format!("{sel_weights}{}", pad_addr(p))))
        .collect();
    let (w_start, w_mid, w_end) = if min_votes_aero > 0.0 {
        (
            rpc.eth_call_batch(&w_calls, &tag_start).await?,
            rpc.eth_call_batch(&w_calls, &tag_mid).await?,
            rpc.eth_call_batch(&w_calls, &tag_end).await?,
        )
    } else {
        (
            vec![None; raw_pools.len()],
            vec![None; raw_pools.len()],
            vec![None; raw_pools.len()],
        )
    };
    let active_pools: Vec<Address> = raw_pools
        .into_iter()
        .enumerate()
        .filter_map(|(i, p)| {
            if min_votes_aero <= 0.0 {
                return Some(p);
            }
            let peak = [
                parse_u256_f64(w_start[i].as_deref()) / 1e18,
                parse_u256_f64(w_mid[i].as_deref()) / 1e18,
                parse_u256_f64(w_end[i].as_deref()) / 1e18,
            ]
            .into_iter()
            .fold(0.0_f64, f64::max);
            (peak >= min_votes_aero).then_some(p)
        })
        .collect();

    let g_calls: Vec<(&str, String)> = active_pools
        .iter()
        .map(|p| (V2_VOTER, format!("{sel_gauges}{}", pad_addr(p))))
        .collect();
    let g_res = rpc.eth_call_batch(&g_calls, &tag_end).await?;
    let with_gauge: Vec<(Address, Address)> = active_pools
        .into_iter()
        .zip(g_res)
        .filter_map(|(p, r)| decode_abi_address(r.as_deref()).map(|g| (p, g)))
        .collect();

    let f_calls: Vec<(&str, String)> = with_gauge
        .iter()
        .map(|(_, g)| (V2_VOTER, format!("{sel_fees}{}", pad_addr(g))))
        .collect();
    let b_calls: Vec<(&str, String)> = with_gauge
        .iter()
        .map(|(_, g)| (V2_VOTER, format!("{sel_bribe}{}", pad_addr(g))))
        .collect();
    let fac_calls: Vec<(&str, String)> = with_gauge
        .iter()
        .map(|(p, _)| (p.as_str(), sel_factory.clone()))
        .collect();
    let stab_calls: Vec<(&str, String)> = with_gauge
        .iter()
        .map(|(p, _)| (p.as_str(), sel_stable.clone()))
        .collect();
    let fee_calls: Vec<(&str, String)> = with_gauge
        .iter()
        .map(|(p, _)| (p.as_str(), sel_fee.clone()))
        .collect();
    let t0_calls: Vec<(&str, String)> = with_gauge
        .iter()
        .map(|(p, _)| (p.as_str(), sel_t0.clone()))
        .collect();
    let t1_calls: Vec<(&str, String)> = with_gauge
        .iter()
        .map(|(p, _)| (p.as_str(), sel_t1.clone()))
        .collect();

    let f_res = rpc.eth_call_batch(&f_calls, &tag_end).await?;
    let b_res = rpc.eth_call_batch(&b_calls, &tag_end).await?;
    let fac_res = rpc.eth_call_batch(&fac_calls, &tag_end).await?;
    let stab_res = rpc.eth_call_batch(&stab_calls, &tag_end).await?;
    let fee_res = rpc.eth_call_batch(&fee_calls, &tag_end).await?;
    let t0_res = rpc.eth_call_batch(&t0_calls, &tag_end).await?;
    let t1_res = rpc.eth_call_batch(&t1_calls, &tag_end).await?;

    let mut uniq_tokens = BTreeSet::new();
    let mut rows = Vec::new();
    for i in 0..with_gauge.len() {
        let (ref p, ref g) = with_gauge[i];
        let (Some(a0), Some(a1)) = (
            decode_abi_address(t0_res[i].as_deref()),
            decode_abi_address(t1_res[i].as_deref()),
        ) else {
            continue;
        };
        let fees_reward = decode_abi_address(f_res[i].as_deref());
        let bribe_reward = decode_abi_address(b_res[i].as_deref());
        if fees_reward.is_none() && bribe_reward.is_none() {
            continue;
        }
        let factory_addr = decode_abi_address(fac_res[i].as_deref());
        let is_cl = factory_addr
            .as_ref()
            .is_some_and(|a| a.as_str() == V2_CL_FACTORY || a.as_str() == V2_CL_FACTORY_DYNAMIC);
        let is_stable = parse_u256_u64(stab_res[i].as_deref()) == 1;
        let kind = if is_cl {
            PoolKind::SlipstreamV3
        } else if is_stable {
            PoolKind::StableV2
        } else {
            PoolKind::VolatileV2
        };
        let raw_fee = parse_u256_u64(fee_res[i].as_deref());
        let fee_bps = if raw_fee > 0 && is_cl {
            ((raw_fee / 100).max(1) as u32).min(10_000)
        } else if raw_fee > 0 && raw_fee <= 10_000 {
            raw_fee as u32
        } else {
            match kind {
                PoolKind::StableV2 => 1,
                PoolKind::SlipstreamV3 => 5,
                PoolKind::VolatileV2 => 30,
            }
        };
        uniq_tokens.insert(a0.clone());
        uniq_tokens.insert(a1.clone());
        rows.push((
            p.clone(),
            g.clone(),
            fees_reward,
            bribe_reward,
            kind,
            Bps::new(fee_bps).unwrap_or(Bps::ZERO),
            a0,
            a1,
        ));
    }

    let tok_list: Vec<Address> = uniq_tokens.into_iter().collect();
    let dec_calls: Vec<(&str, String)> = tok_list
        .iter()
        .map(|t| (t.as_str(), sel_dec.clone()))
        .collect();
    let sym_calls: Vec<(&str, String)> = tok_list
        .iter()
        .map(|t| (t.as_str(), sel_sym.clone()))
        .collect();
    let dec_res = rpc.eth_call_batch(&dec_calls, &tag_end).await?;
    let sym_res = rpc.eth_call_batch(&sym_calls, &tag_end).await?;
    let mut tok_meta: HashMap<Address, (i32, String)> = HashMap::new();
    for ((tok, dr), sr) in tok_list.into_iter().zip(dec_res).zip(sym_res) {
        let dec = dr
            .as_deref()
            .map(|h| parse_u256_u64(Some(h)) as i32)
            .unwrap_or(18);
        let sym = decode_abi_string(sr.as_deref()).unwrap_or_else(|| "UNKNOWN".to_string());
        tok_meta.insert(tok, (dec, sym));
    }

    let entries: Vec<V2GaugeEntry> = rows
        .into_iter()
        .filter_map(|(p, g, fees_r, bribe_r, kind, fee_tier, a0, a1)| {
            let (dec0, sym0) = tok_meta.get(&a0)?.clone();
            let (dec1, sym1) = tok_meta.get(&a1)?.clone();
            Some(V2GaugeEntry {
                pool_id: PoolId::parse(p.as_str()).ok()?,
                gauge_id: GaugeId::parse(g.as_str()).ok()?,
                fees_reward: fees_r,
                bribe_reward: bribe_r,
                kind,
                fee_tier,
                token0: TokenId::parse(a0.as_str()).ok()?,
                token1: TokenId::parse(a1.as_str()).ok()?,
                sym0,
                sym1,
                dec0,
                dec1,
            })
        })
        .collect();

    let reg_path = data_dir.join("registry").join("v2_gauges.json");
    if let Some(parent) = reg_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&reg_path, serde_json::to_vec_pretty(&entries)?)?;
    Ok(entries)
}

/// Fetches epoch-final `weights(pool)`, `1/7`-amortized `FeesVotingReward` totals, and
/// `1/7`-amortized `BribeVotingReward` amounts for the **Legacy V2 Epoch** starting at
/// `epoch_start` (cached across all 7 days in `backfill-v2`).
pub async fn fetch_v2_epoch_cache(
    rpc: &RpcPool,
    gauges: &[V2GaugeEntry],
    epoch_start: i64,
) -> Result<V2EpochCache, SyncError> {
    let epoch_end = epoch_start + V2_EPOCH_SECS;
    let (blk_ep_end, _) = rpc
        .find_block_at_timestamp(epoch_end - 60, approx_v2_block(epoch_end - 60))
        .await?;
    let tag_ep = format!("0x{blk_ep_end:x}");

    let sel_weights = selector("weights(address)");
    let sel_rlen = selector("rewardsListLength()");
    let sel_rew = selector("rewards(uint256)");
    let sel_trpe = selector("tokenRewardsPerEpoch(address,uint256)");
    let sel_dec = selector("decimals()");
    let sel_sym = selector("symbol()");
    let ep_hex = pad_u256(epoch_start.max(0) as u64);

    let w_calls: Vec<(&str, String)> = gauges
        .iter()
        .map(|g| {
            (
                V2_VOTER,
                format!("{sel_weights}{}", pad_addr(g.pool_id.address())),
            )
        })
        .collect();
    let w_res = rpc.eth_call_batch(&w_calls, &tag_ep).await?;
    let mut weights_by_pool: HashMap<PoolId, f64> = HashMap::with_capacity(gauges.len());
    for (g, r) in gauges.iter().zip(w_res) {
        weights_by_pool.insert(g.pool_id.clone(), parse_u256_f64(r.as_deref()) / 1e18);
    }

    // `FeesVotingReward.tokenRewardsPerEpoch` is notified in lump sums around epoch rollover
    // (Thursday 00:00 UTC), so we read epoch-final totals and amortize `1/7` per day.
    let mut fee_calls: Vec<(&str, String)> = Vec::with_capacity(gauges.len() * 2);
    let mut fee_indices: Vec<usize> = Vec::with_capacity(gauges.len());
    for (i, g) in gauges.iter().enumerate() {
        if let Some(ref fr) = g.fees_reward {
            fee_calls.push((
                fr.as_str(),
                format!("{sel_trpe}{}{}", pad_addr(g.token0.address()), ep_hex),
            ));
            fee_calls.push((
                fr.as_str(),
                format!("{sel_trpe}{}{}", pad_addr(g.token1.address()), ep_hex),
            ));
            fee_indices.push(i);
        }
    }
    let fee_res = if fee_calls.is_empty() {
        Vec::new()
    } else {
        rpc.eth_call_batch(&fee_calls, &tag_ep).await?
    };
    let mut daily_fees_by_pool: HashMap<PoolId, (f64, f64)> =
        HashMap::with_capacity(fee_indices.len());
    for (pos, &g_idx) in fee_indices.iter().enumerate() {
        let g = &gauges[g_idx];
        let amt0 = (parse_u256_f64(fee_res[pos * 2].as_deref()) / 10_f64.powi(g.dec0)) / 7.0;
        let amt1 = (parse_u256_f64(fee_res[pos * 2 + 1].as_deref()) / 10_f64.powi(g.dec1)) / 7.0;
        if amt0 > 0.0 || amt1 > 0.0 {
            daily_fees_by_pool.insert(g.pool_id.clone(), (amt0, amt1));
        }
    }

    let bribe_targets: Vec<(usize, &Address)> = gauges
        .iter()
        .enumerate()
        .filter_map(|(i, g)| g.bribe_reward.as_ref().map(|b| (i, b)))
        .collect();
    let len_calls: Vec<(&str, String)> = bribe_targets
        .iter()
        .map(|(_, b)| (b.as_str(), sel_rlen.clone()))
        .collect();
    let len_res = rpc.eth_call_batch(&len_calls, &tag_ep).await?;

    let mut tok_calls: Vec<(&str, String)> = Vec::new();
    let mut tok_meta_idx: Vec<(usize, &Address)> = Vec::new();
    for ((g_idx, b_addr), r) in bribe_targets.iter().zip(len_res) {
        let n = parse_u256_u64(r.as_deref()).min(MAX_BRIBE_TOKENS_PER_GAUGE);
        for j in 0..n {
            tok_calls.push((b_addr.as_str(), format!("{sel_rew}{}", pad_u256(j))));
            tok_meta_idx.push((*g_idx, *b_addr));
        }
    }
    let tok_res = if tok_calls.is_empty() {
        Vec::new()
    } else {
        rpc.eth_call_batch(&tok_calls, &tag_ep).await?
    };

    let mut amt_calls: Vec<(&str, String)> = Vec::new();
    let mut amt_meta: Vec<(usize, Address)> = Vec::new();
    let mut uniq_toks: BTreeSet<Address> = BTreeSet::new();
    for ((g_idx, b_addr), r) in tok_meta_idx.into_iter().zip(tok_res) {
        if let Some(tok) = decode_abi_address(r.as_deref()) {
            amt_calls.push((
                b_addr.as_str(),
                format!("{sel_trpe}{}{}", pad_addr(&tok), ep_hex),
            ));
            amt_meta.push((g_idx, tok.clone()));
            uniq_toks.insert(tok);
        }
    }
    let amt_res = if amt_calls.is_empty() {
        Vec::new()
    } else {
        rpc.eth_call_batch(&amt_calls, &tag_ep).await?
    };

    let tok_list: Vec<Address> = uniq_toks.into_iter().collect();
    let dec_calls: Vec<(&str, String)> = tok_list
        .iter()
        .map(|t| (t.as_str(), sel_dec.clone()))
        .collect();
    let sym_calls: Vec<(&str, String)> = tok_list
        .iter()
        .map(|t| (t.as_str(), sel_sym.clone()))
        .collect();
    let dec_res = if dec_calls.is_empty() {
        Vec::new()
    } else {
        rpc.eth_call_batch(&dec_calls, &tag_ep).await?
    };
    let sym_res = if sym_calls.is_empty() {
        Vec::new()
    } else {
        rpc.eth_call_batch(&sym_calls, &tag_ep).await?
    };
    let mut tok_info: HashMap<Address, (i32, String)> = HashMap::new();
    for ((tok, dr), sr) in tok_list.into_iter().zip(dec_res).zip(sym_res) {
        let dec = dr
            .as_deref()
            .map(|h| parse_u256_u64(Some(h)) as i32)
            .unwrap_or(18);
        let sym = decode_abi_string(sr.as_deref()).unwrap_or_else(|| "UNKNOWN".to_string());
        tok_info.insert(tok, (dec, sym));
    }

    let mut daily_bribes_by_pool: HashMap<PoolId, Vec<(Address, String, i32, f64)>> =
        HashMap::new();
    for ((g_idx, tok), r) in amt_meta.into_iter().zip(amt_res) {
        let raw_amt = parse_u256_f64(r.as_deref());
        if raw_amt <= 0.0 {
            continue;
        }
        let (dec, sym) = tok_info
            .get(&tok)
            .cloned()
            .unwrap_or((18, "UNKNOWN".to_string()));
        let daily_amt = (raw_amt / 10_f64.powi(dec)) / 7.0;
        if daily_amt > 0.0 {
            daily_bribes_by_pool
                .entry(gauges[g_idx].pool_id.clone())
                .or_default()
                .push((tok, sym, dec, daily_amt));
        }
    }

    Ok(V2EpochCache {
        epoch_start,
        weights_by_pool,
        daily_fees_by_pool,
        daily_bribes_by_pool,
    })
}

/// Indexes one finalized **Legacy V2** UTC day into immutable `market/v2/{YYYY-MM-DD}.json`:
/// - `TradingFee`: `FeesVotingReward` epoch-final amount amortized `1/7` per day.
/// - `BribeIncentive`: `BribeVotingReward` epoch-final amount amortized `1/7` per day.
/// - `total_votes_aero`: epoch-final `Voter.weights(pool)` (eliminating Thursday rollover cliffs).
pub async fn sync_v2_market_day(
    rpc: &RpcPool,
    store: &mut LocalFileSnapshotStore,
    gauges: &[V2GaugeEntry],
    epoch_cache: &V2EpochCache,
    day: UtcDay,
) -> Result<FinalizedMarketDay, SyncError> {
    if let Some(existing) = store
        .get_market_day(ProtocolEra::LegacyV2, day)
        .map_err(WriteError::Store)?
    {
        return Ok(existing);
    }

    let (blk_start, _) = rpc
        .find_block_at_timestamp(day.start_ts(), approx_v2_block(day.start_ts()))
        .await?;
    let (blk_end, blk_end_ts) = rpc.find_block_at_timestamp(day.end_ts(), blk_start).await?;
    let tag_end = format!("0x{blk_end:x}");

    let sel_bal = selector("balanceOf(address)");
    let sel_slot0 = selector("slot0()");

    let mut tvl_calls: Vec<(&str, String)> = Vec::with_capacity(gauges.len() * 2);
    for g in gauges {
        tvl_calls.push((
            g.token0.as_str(),
            format!("{sel_bal}{}", pad_addr(g.pool_id.address())),
        ));
        tvl_calls.push((
            g.token1.as_str(),
            format!("{sel_bal}{}", pad_addr(g.pool_id.address())),
        ));
    }
    let tvl_res = rpc.eth_call_batch(&tvl_calls, &tag_end).await?;

    let cl_indices: Vec<usize> = gauges
        .iter()
        .enumerate()
        .filter_map(|(i, g)| (g.kind == PoolKind::SlipstreamV3).then_some(i))
        .collect();
    let slot0_calls: Vec<(&str, String)> = cl_indices
        .iter()
        .map(|&i| (gauges[i].pool_id.as_str(), sel_slot0.clone()))
        .collect();
    let slot0_res = if slot0_calls.is_empty() {
        Vec::new()
    } else {
        rpc.eth_call_batch(&slot0_calls, &tag_end).await?
    };
    let mut cl_sqrt_prices: HashMap<usize, f64> = HashMap::with_capacity(cl_indices.len());
    for (idx, res_opt) in cl_indices.into_iter().zip(slot0_res) {
        if let Some(raw) = res_opt {
            let clean = raw.strip_prefix("0x").unwrap_or(&raw);
            if clean.len() >= 64 {
                let sqrt_p = parse_u256_f64(Some(&clean[0..64]));
                if sqrt_p > 0.0 {
                    cl_sqrt_prices.insert(idx, sqrt_p);
                }
            }
        }
    }

    let mut observations: Vec<PoolPriceObservation> = Vec::with_capacity(gauges.len());
    let mut token_decimals: HashMap<Address, i32> = HashMap::new();
    for (idx, g) in gauges.iter().enumerate() {
        token_decimals
            .entry(g.token0.address().clone())
            .or_insert(g.dec0);
        token_decimals
            .entry(g.token1.address().clone())
            .or_insert(g.dec1);
        let bal0 = parse_u256_f64(tvl_res[idx * 2].as_deref()) / 10_f64.powi(g.dec0);
        let bal1 = parse_u256_f64(tvl_res[idx * 2 + 1].as_deref()) / 10_f64.powi(g.dec1);
        let t1_per_t0 = match g.kind {
            PoolKind::SlipstreamV3 => cl_sqrt_prices
                .get(&idx)
                .and_then(|&sp| price_t1_per_t0_from_sqrt_price_x96(sp, g.dec0, g.dec1))
                .or_else(|| price_t1_per_t0_from_reserves(bal0, bal1)),
            PoolKind::VolatileV2 | PoolKind::StableV2 => price_t1_per_t0_from_reserves(bal0, bal1),
        };
        if let Some(px_ratio) = t1_per_t0 {
            observations.push(PoolPriceObservation {
                pool_id: g.pool_id.clone(),
                kind: g.kind,
                token0: g.token0.address().clone(),
                token1: g.token1.address().clone(),
                bal0,
                bal1,
                t1_per_t0: px_ratio,
            });
        }
    }

    let aero_addr = Address::parse(AERO_TOKEN)
        .map_err(|e| SyncError::MissingData(format!("invalid AERO_TOKEN: {e}")))?;
    let mut price_tokens: BTreeSet<Address> = BTreeSet::new();
    price_tokens.insert(aero_addr.clone());
    for g in gauges {
        price_tokens.insert(g.token0.address().clone());
        price_tokens.insert(g.token1.address().clone());
    }
    for list in epoch_cache.daily_bribes_by_pool.values() {
        for (tok, _, dec, _) in list {
            token_decimals.entry(tok.clone()).or_insert(*dec);
            price_tokens.insert(tok.clone());
        }
    }

    let mut prices = resolve_onchain_prices(&observations, ONCHAIN_PRICE_MIN_QUOTE_RESERVE_USD);
    let missing_tokens: Vec<Address> = price_tokens
        .into_iter()
        .filter(|tok| !prices.contains_key(tok))
        .collect();
    if !missing_tokens.is_empty() {
        let fallback_prices = rpc.fetch_llama_prices(day.end_ts(), &missing_tokens).await;
        for (tok, px) in fallback_prices {
            prices.entry(tok).or_insert(px);
        }
    }
    let aero_price_usd = prices.get(&aero_addr).copied().ok_or_else(|| {
        SyncError::MissingData(format!("missing V2 AERO price for {}", day.to_iso()))
    })?;

    let mut pools = Vec::with_capacity(gauges.len());
    for (idx, g) in gauges.iter().enumerate() {
        let total_votes_aero = epoch_cache
            .weights_by_pool
            .get(&g.pool_id)
            .copied()
            .unwrap_or(0.0);
        let px0 = prices.get(g.token0.address()).copied().unwrap_or(0.0);
        let px1 = prices.get(g.token1.address()).copied().unwrap_or(0.0);
        let bal0 = parse_u256_f64(tvl_res[idx * 2].as_deref()) / 10_f64.powi(g.dec0);
        let bal1 = parse_u256_f64(tvl_res[idx * 2 + 1].as_deref()) / 10_f64.powi(g.dec1);
        let tvl_usd = (bal0 * px0 + bal1 * px1).max(0.0);
        let (amt0, amt1) = epoch_cache
            .daily_fees_by_pool
            .get(&g.pool_id)
            .copied()
            .unwrap_or((0.0, 0.0));

        let mut rewards = Vec::new();
        if amt0 > 0.0 {
            rewards.push(TokenReward {
                token: g.token0.clone(),
                symbol: g.sym0.clone(),
                amount: amt0,
                spot_price_usd: px0,
                source: RewardSource::TradingFee,
            });
        }
        if amt1 > 0.0 {
            rewards.push(TokenReward {
                token: g.token1.clone(),
                symbol: g.sym1.clone(),
                amount: amt1,
                spot_price_usd: px1,
                source: RewardSource::TradingFee,
            });
        }
        if let Some(bribes) = epoch_cache.daily_bribes_by_pool.get(&g.pool_id) {
            for (tok_addr, sym, _, amt) in bribes {
                if let Ok(tok_id) = TokenId::parse(tok_addr.as_str()) {
                    let px = prices.get(tok_addr).copied().unwrap_or(0.0);
                    rewards.push(TokenReward {
                        token: tok_id,
                        symbol: sym.clone(),
                        amount: *amt,
                        spot_price_usd: px,
                        source: RewardSource::BribeIncentive,
                    });
                }
            }
        }
        if total_votes_aero <= 0.0 && tvl_usd <= 0.0 && rewards.is_empty() {
            continue;
        }
        pools.push(PoolDayFacts {
            pool_id: g.pool_id.clone(),
            gauge_id: Some(g.gauge_id.clone()),
            symbol: g.display_symbol(),
            token0: g.token0.clone(),
            token1: g.token1.clone(),
            kind: g.kind,
            fee_tier: g.fee_tier,
            tvl_usd,
            aero_earning_share: None,
            total_votes_aero,
            gauge_cap_votes: None,
            rewards,
        });
    }

    let routes = find_usdc_routes(&observations, &prices);
    let mut reward_tokens_seen: BTreeSet<TokenId> = BTreeSet::new();
    let mut quote_targets: Vec<(TokenId, i32, f64)> = Vec::new();
    for pool in &pools {
        for rew in &pool.rewards {
            if rew.spot_price_usd > 0.0 && reward_tokens_seen.insert(rew.token.clone()) {
                let dec = token_decimals
                    .get(rew.token.address())
                    .copied()
                    .unwrap_or(18);
                quote_targets.push((rew.token.clone(), dec, rew.spot_price_usd));
            }
        }
    }
    let token_quote_curves =
        fetch_archive_quote_curves(rpc, &tag_end, &quote_targets, &routes).await?;

    let snapshot = FinalizedMarketDay {
        schema_version: SCHEMA_VERSION,
        day,
        era: ProtocolEra::LegacyV2,
        start_block: Some(blk_start),
        start_timestamp: Some(day.start_ts()),
        block_number: blk_end,
        block_timestamp: blk_end_ts,
        duration_hours: 24.0,
        aero_price_usd,
        pools,
        token_quote_curves,
    };

    store.put_validated_market_day(&snapshot, now_unix_secs())?;
    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v2_epoch_start_aligns_to_thursday_utc_rollover() {
        // 2026-10-15 was a Thursday (00:00:00 UTC).
        let thu = UtcDay::parse_iso("2026-10-15").unwrap().start_ts();
        let sun = UtcDay::parse_iso("2026-10-18").unwrap().start_ts();
        let wed_end = UtcDay::parse_iso("2026-10-21").unwrap().end_ts() - 1;
        let next_thu = UtcDay::parse_iso("2026-10-22").unwrap().start_ts();

        assert_eq!(v2_epoch_start(thu), thu);
        assert_eq!(v2_epoch_start(sun), thu);
        assert_eq!(v2_epoch_start(wed_end), thu);
        assert_eq!(v2_epoch_start(next_thu), next_thu);
    }
}
