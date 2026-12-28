use crate::pricing::{
    ONCHAIN_PRICE_MIN_QUOTE_RESERVE_USD, PoolPriceObservation, fetch_archive_quote_curves,
    find_usdc_routes, price_t1_per_t0_from_reserves, price_t1_per_t0_from_sqrt_price_x96,
    resolve_onchain_prices,
};
use crate::rpc::{
    RpcError, RpcPool, decode_abi_address, decode_abi_address_array, decode_abi_string, pad_addr,
    pad_u256, parse_u256_f64, parse_u256_u64, selector,
};
use crate::store::{LocalFileSnapshotStore, WriteError};
use aero_autovoter_core::market::{
    FinalizedMarketDay, PoolDayFacts, PoolKind, ProtocolEra, RewardSource, SCHEMA_VERSION,
    TokenReward,
};
use aero_autovoter_core::ports::SnapshotStore;
use aero_autovoter_core::types::{Address, Bps, GaugeId, PoolId, TokenId, UtcDay};
use aero_autovoter_core::voter::{FinalizedVoterDay, ObservedVoterId};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub use aero_autovoter_core::abi::{
    LEAF_VOTER, LiveNftState, NftCustody, PORTFOLIO_MANAGER, SAERO_VE, V3GaugeEntry,
};
/// Official Aero V3 public Autopilot Relay `sAERO` `tokenId`s on Base
/// (from `dromos-labs/metadex-public/deployment-addresses/relaycreate-base.json`):
/// - `20365`: Autopilot sAERO Maxi (`0xf588f86577c472d83e5f84403951aa0b92fc1dd6`)
/// - `20366`: Autopilot USDC Maxi (`0xafa7ca53e0a63d94218728842ed286308435dd86`)
pub const AUTOPILOT_SAERO_MAXI_TOKEN_ID: u64 = 20_365;
pub const AUTOPILOT_USDC_MAXI_TOKEN_ID: u64 = 20_366;
pub const AUTOPILOT_PUBLIC_TOKEN_IDS: [u64; 2] =
    [AUTOPILOT_SAERO_MAXI_TOKEN_ID, AUTOPILOT_USDC_MAXI_TOKEN_ID];
pub const AERO_TOKEN: &str = "0x940181a94a35a4569e4529a3cdfb74e38fd98631";
/// Aerodrome V3 AERO token (1:1 with legacy `AERO_TOKEN`, used in V3 bribes & pools).
pub const V3_AERO_TOKEN: &str = "0x3f5bf3edac59d650d8fdf9657a71f2f904a3a4ee";
pub const V3_FACTORIES: [(PoolKind, &str); 3] = [
    (
        PoolKind::StableV2,
        "0x78589e876edcebdce72ee3436ab3c9ad3a7cef2d",
    ),
    (
        PoolKind::VolatileV2,
        "0x8e6a9fcd1d638cc760ffba397605fe3355de76d2",
    ),
    (
        PoolKind::SlipstreamV3,
        "0x9cb220581b91b0c83223012fe69688b92ad07a76",
    ),
];

const FEE_ACCUMULATOR_PRECISION: f64 = 1e24;
/// Number of composite trapezoidal sub-intervals per 24h UTC day (8 => 3-hour windows).
pub const FEE_INTEGRATION_SUBSTEPS: usize = 8;
const V3_ANCHOR_BLOCK: u64 = 52_897_326;
const V3_ANCHOR_TS: i64 = 1_792_584_000;

#[derive(Debug)]
pub enum SyncError {
    Rpc(RpcError),
    Write(WriteError),
    Io(std::io::Error),
    Json(serde_json::Error),
    MissingData(String),
}

impl fmt::Display for SyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rpc(e) => write!(f, "RPC error: {e}"),
            Self::Write(e) => write!(f, "store write error: {e}"),
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::Json(e) => write!(f, "JSON error: {e}"),
            Self::MissingData(msg) => write!(f, "missing on-chain data: {msg}"),
        }
    }
}

impl std::error::Error for SyncError {}

impl From<RpcError> for SyncError {
    fn from(value: RpcError) -> Self {
        Self::Rpc(value)
    }
}

impl From<WriteError> for SyncError {
    fn from(value: WriteError) -> Self {
        Self::Write(value)
    }
}

impl From<std::io::Error> for SyncError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<serde_json::Error> for SyncError {
    fn from(value: serde_json::Error) -> Self {
        Self::Json(value)
    }
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Discovers Aerodrome V3 pools with a gauge & `VotingRewardsManager` from append-only
/// factory contracts and caches their immutable metadata in `{data_dir}/registry/v3_gauges.json`.
///
/// To avoid survivorship bias, this does NOT filter on `"latest"` `isActivated(gauge)`,
/// and only filters on `"latest"` votes when `min_votes_aero > 0.0`.
pub async fn discover_v3_gauges(
    rpc: &RpcPool,
    data_dir: &Path,
    min_votes_aero: f64,
) -> Result<Vec<V3GaugeEntry>, SyncError> {
    let sel_len = selector("allPoolsLength()");
    let sel_pool = selector("allPools(uint256)");
    let sel_gauge = selector("gauge()");
    let sel_vrm = selector("votingRewardsManager()");
    let sel_sup = selector("totalSupply()");
    let sel_fr = selector("feeRewardPerVotingPower()");
    let sel_inc_cnt = selector("incentiveCount()");
    let sel_t0 = selector("token0()");
    let sel_t1 = selector("token1()");
    let sel_dec = selector("decimals()");
    let sel_sym = selector("symbol()");
    let sel_fee = selector("fee()");

    let mut raw_pools: Vec<(Address, PoolKind)> = Vec::new();
    for (kind, factory) in V3_FACTORIES {
        let len_res = rpc
            .eth_call_batch(&[(factory, sel_len.clone())], "latest")
            .await?;
        let count = parse_u256_u64(len_res.first().and_then(Option::as_deref));
        let calls: Vec<(&str, String)> = (0..count)
            .map(|i| (factory, format!("{sel_pool}{}", pad_u256(i))))
            .collect();
        let res = rpc.eth_call_batch(&calls, "latest").await?;
        for r in res {
            if let Some(addr) = decode_abi_address(r.as_deref()) {
                raw_pools.push((addr, kind));
            }
        }
    }

    let g_calls: Vec<(&str, String)> = raw_pools
        .iter()
        .map(|(p, _)| (p.as_str(), sel_gauge.clone()))
        .collect();
    let g_res = rpc.eth_call_batch(&g_calls, "latest").await?;
    let with_gauge: Vec<(Address, PoolKind, Address)> = raw_pools
        .into_iter()
        .zip(g_res)
        .filter_map(|((p, k), gr)| decode_abi_address(gr.as_deref()).map(|g| (p, k, g)))
        .collect();

    let vrm_calls: Vec<(&str, String)> = with_gauge
        .iter()
        .map(|(_, _, g)| (g.as_str(), sel_vrm.clone()))
        .collect();
    let vrm_res = rpc.eth_call_batch(&vrm_calls, "latest").await?;
    let with_mgr: Vec<(Address, PoolKind, Address, Address)> = with_gauge
        .into_iter()
        .zip(vrm_res)
        .filter_map(|((p, k, g), mr)| decode_abi_address(mr.as_deref()).map(|m| (p, k, g, m)))
        .collect();

    let sup_calls: Vec<(&str, String)> = with_mgr
        .iter()
        .map(|(_, _, _, m)| (m.as_str(), sel_sup.clone()))
        .collect();
    let sup_res = rpc.eth_call_batch(&sup_calls, "latest").await?;

    let filtered: Vec<(Address, PoolKind, Address, Address)> = if min_votes_aero > 0.0 {
        with_mgr
            .into_iter()
            .zip(sup_res)
            .filter_map(|(item, sr)| {
                let votes = parse_u256_f64(sr.as_deref()) / 1e18;
                (votes >= min_votes_aero).then_some(item)
            })
            .collect()
    } else {
        // Zero-survivorship-bias pruning: keep every gauge that either currently has votes OR
        // has ever accumulated trading fees (`feeRewardPerVotingPower > 0`) OR has ever had a
        // bribe program (`incentiveCount > 0`). Both are monotonically non-decreasing on-chain.
        let fr_calls: Vec<(&str, String)> = with_mgr
            .iter()
            .map(|(_, _, _, m)| (m.as_str(), sel_fr.clone()))
            .collect();
        let inc_calls: Vec<(&str, String)> = with_mgr
            .iter()
            .map(|(_, _, _, m)| (m.as_str(), sel_inc_cnt.clone()))
            .collect();
        let fr_res = rpc.eth_call_batch(&fr_calls, "latest").await?;
        let inc_res = rpc.eth_call_batch(&inc_calls, "latest").await?;
        with_mgr
            .into_iter()
            .zip(sup_res)
            .zip(fr_res.into_iter().zip(inc_res))
            .filter_map(|((item, sr), (fr, inc))| {
                let votes = parse_u256_f64(sr.as_deref()) / 1e18;
                let fr_pair = parse_u256_pair(fr.as_deref());
                let inc_cnt = parse_u256_u64(inc.as_deref());
                has_lifetime_gauge_activity(votes, fr_pair, inc_cnt).then_some(item)
            })
            .collect()
    };

    let t0_calls: Vec<(&str, String)> = filtered
        .iter()
        .map(|(_, _, _, m)| (m.as_str(), sel_t0.clone()))
        .collect();
    let t1_calls: Vec<(&str, String)> = filtered
        .iter()
        .map(|(_, _, _, m)| (m.as_str(), sel_t1.clone()))
        .collect();
    let fee_calls: Vec<(&str, String)> = filtered
        .iter()
        .map(|(p, _, _, _)| (p.as_str(), sel_fee.clone()))
        .collect();
    let t0_res = rpc.eth_call_batch(&t0_calls, "latest").await?;
    let t1_res = rpc.eth_call_batch(&t1_calls, "latest").await?;
    let fee_res = rpc.eth_call_batch(&fee_calls, "latest").await?;

    let mut uniq_tokens = BTreeSet::new();
    let mut rows = Vec::new();
    for (((p, k, g, m), r0), (r1, rf)) in filtered
        .into_iter()
        .zip(t0_res)
        .zip(t1_res.into_iter().zip(fee_res))
    {
        if let (Some(a0), Some(a1)) = (
            decode_abi_address(r0.as_deref()),
            decode_abi_address(r1.as_deref()),
        ) {
            uniq_tokens.insert(a0.clone());
            uniq_tokens.insert(a1.clone());
            let default_bps = match k {
                PoolKind::StableV2 => 1,
                PoolKind::SlipstreamV3 => 5,
                PoolKind::VolatileV2 => 30,
            };
            let raw_fee = parse_u256_u64(rf.as_deref());
            // Slipstream CL returns fee in 1e-6 (e.g. 500 = 5 bps); V2 returns bps or reverts.
            let fee_bps = if raw_fee > 0 && k == PoolKind::SlipstreamV3 {
                ((raw_fee / 100).max(1) as u32).min(10_000)
            } else if raw_fee > 0 && raw_fee <= 10_000 {
                raw_fee as u32
            } else {
                default_bps
            };
            rows.push((p, k, g, m, a0, a1, Bps::new(fee_bps).unwrap_or(Bps::ZERO)));
        }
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
    let dec_res = rpc.eth_call_batch(&dec_calls, "latest").await?;
    let sym_res = rpc.eth_call_batch(&sym_calls, "latest").await?;
    let mut tok_meta: HashMap<Address, (i32, String)> = HashMap::new();
    for ((tok, dr), sr) in tok_list.into_iter().zip(dec_res).zip(sym_res) {
        let dec = dr
            .as_deref()
            .map(|h| parse_u256_u64(Some(h)) as i32)
            .unwrap_or(18);
        let sym = decode_abi_string(sr.as_deref()).unwrap_or_else(|| "UNKNOWN".to_string());
        tok_meta.insert(tok, (dec, sym));
    }

    let entries: Vec<V3GaugeEntry> = rows
        .into_iter()
        .filter_map(|(p, k, g, m, a0, a1, fee_tier)| {
            let (dec0, sym0) = tok_meta.get(&a0)?.clone();
            let (dec1, sym1) = tok_meta.get(&a1)?.clone();
            Some(V3GaugeEntry {
                pool_id: PoolId::parse(p.as_str()).ok()?,
                gauge_id: GaugeId::parse(g.as_str()).ok()?,
                rewards_manager: m,
                kind: k,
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

    let reg_path = data_dir.join("registry").join("v3_gauges.json");
    if let Some(parent) = reg_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&reg_path, serde_json::to_vec_pretty(&entries)?)?;
    Ok(entries)
}

pub fn load_v3_gauges(data_dir: &Path) -> Result<Vec<V3GaugeEntry>, SyncError> {
    let reg_path = data_dir.join("registry").join("v3_gauges.json");
    let raw = fs::read(&reg_path)?;
    Ok(serde_json::from_slice(&raw)?)
}

/// Default TTL (`15 min`) for the on-disk V3 incentive program cache (`registry/v3_incentives.json`).
pub const INCENTIVE_CACHE_TTL_SECS: i64 = 15 * 60;

/// Immutable on-chain V3 bribe stream from `VotingRewardsManager.incentive(i)`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct V3IncentiveProgram {
    pub pool_id: PoolId,
    pub token: TokenId,
    pub symbol: String,
    pub decimals: i32,
    pub amount_scaled: f64,
    pub start_ts: i64,
    pub end_ts: i64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct CachedIncentives {
    fetched_at_ts: i64,
    gauge_count: usize,
    programs: Vec<V3IncentiveProgram>,
}

fn load_cached_incentives(
    data_dir: &Path,
    expected_gauges: usize,
    now_ts: i64,
    max_age_secs: i64,
) -> Option<Vec<V3IncentiveProgram>> {
    if max_age_secs <= 0 {
        return None;
    }
    let path = data_dir.join("registry").join("v3_incentives.json");
    let raw = fs::read(&path).ok()?;
    let cached: CachedIncentives = serde_json::from_slice(&raw).ok()?;
    let age = now_ts.saturating_sub(cached.fetched_at_ts);
    if cached.gauge_count == expected_gauges && age <= max_age_secs {
        Some(cached.programs)
    } else {
        None
    }
}

fn save_cached_incentives(
    data_dir: &Path,
    gauge_count: usize,
    now_ts: i64,
    programs: &[V3IncentiveProgram],
) -> Result<(), SyncError> {
    let path = data_dir.join("registry").join("v3_incentives.json");
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let payload = CachedIncentives {
        fetched_at_ts: now_ts,
        gauge_count,
        programs: programs.to_vec(),
    };
    fs::write(&path, serde_json::to_vec(&payload)?)?;
    Ok(())
}

/// Loads `registry/v3_incentives.json` when fresh (`<= max_age_secs`) and matching `gauges.len()`,
/// otherwise fetches live incentive programs from RPC and refreshes the cache.
pub async fn load_or_fetch_v3_incentive_programs(
    rpc: &RpcPool,
    data_dir: &Path,
    gauges: &[V3GaugeEntry],
    max_age_secs: i64,
) -> Result<Vec<V3IncentiveProgram>, SyncError> {
    let now_ts = now_unix_secs();
    if let Some(programs) = load_cached_incentives(data_dir, gauges.len(), now_ts, max_age_secs) {
        return Ok(programs);
    }
    let programs = fetch_v3_incentive_programs(rpc, gauges).await?;
    let _ = save_cached_incentives(data_dir, gauges.len(), now_ts, &programs);
    Ok(programs)
}

/// Fetches all immutable V3 `IncentiveProgram` records across the discovered gauges.
pub async fn fetch_v3_incentive_programs(
    rpc: &RpcPool,
    gauges: &[V3GaugeEntry],
) -> Result<Vec<V3IncentiveProgram>, SyncError> {
    let sel_cnt = selector("incentiveCount()");
    let sel_inc = selector("incentive(uint256)");
    let sel_dec = selector("decimals()");
    let sel_sym = selector("symbol()");

    let cnt_calls: Vec<(&str, String)> = gauges
        .iter()
        .map(|g| (g.rewards_manager.as_str(), sel_cnt.clone()))
        .collect();
    let cnt_res = rpc.eth_call_batch(&cnt_calls, "latest").await?;

    let mut prog_calls: Vec<(&str, String)> = Vec::new();
    let mut prog_pools: Vec<PoolId> = Vec::new();
    for (g, r) in gauges.iter().zip(cnt_res) {
        let count = parse_u256_u64(r.as_deref());
        for i in 0..count {
            prog_calls.push((
                g.rewards_manager.as_str(),
                format!("{sel_inc}{}", pad_u256(i)),
            ));
            prog_pools.push(g.pool_id.clone());
        }
    }
    if prog_calls.is_empty() {
        return Ok(Vec::new());
    }

    let prog_res = rpc.eth_call_batch(&prog_calls, "latest").await?;
    let mut raw_progs: Vec<(PoolId, Address, f64, i64, i64)> = Vec::new();
    let mut uniq_toks: BTreeSet<Address> = BTreeSet::new();
    for (pool_id, r_opt) in prog_pools.into_iter().zip(prog_res) {
        let Some(raw) = r_opt else {
            continue;
        };
        let clean = raw.strip_prefix("0x").unwrap_or(&raw);
        if clean.len() < 64 * 6 {
            continue;
        }
        let Some(tok) = decode_abi_address(Some(&format!("0x{}", &clean[0..64]))) else {
            continue;
        };
        let amount = parse_u256_f64(Some(&clean[64..128]));
        let start_ts = parse_u256_u64(Some(&clean[192..256])) as i64;
        let end_ts = parse_u256_u64(Some(&clean[256..320])) as i64;
        if amount > 0.0 && end_ts > start_ts {
            uniq_toks.insert(tok.clone());
            raw_progs.push((pool_id, tok, amount, start_ts, end_ts));
        }
    }

    let tok_list: Vec<Address> = uniq_toks.into_iter().collect();
    let dec_calls: Vec<(&str, String)> = tok_list
        .iter()
        .map(|t| (t.as_str(), sel_dec.clone()))
        .collect();
    let sym_calls: Vec<(&str, String)> = tok_list
        .iter()
        .map(|t| (t.as_str(), sel_sym.clone()))
        .collect();
    let dec_res = rpc.eth_call_batch(&dec_calls, "latest").await?;
    let sym_res = rpc.eth_call_batch(&sym_calls, "latest").await?;
    let mut tok_meta: HashMap<Address, (i32, String)> = HashMap::new();
    for ((tok, dr), sr) in tok_list.into_iter().zip(dec_res).zip(sym_res) {
        let dec = dr
            .as_deref()
            .map(|h| parse_u256_u64(Some(h)) as i32)
            .unwrap_or(18);
        let sym = decode_abi_string(sr.as_deref()).unwrap_or_else(|| "UNKNOWN".to_string());
        tok_meta.insert(tok, (dec, sym));
    }

    Ok(raw_progs
        .into_iter()
        .filter_map(|(pool_id, tok, raw_amt, start_ts, end_ts)| {
            let (dec, symbol) = tok_meta.get(&tok)?.clone();
            let token = TokenId::parse(tok.as_str()).ok()?;
            Some(V3IncentiveProgram {
                pool_id,
                token,
                symbol,
                decimals: dec,
                amount_scaled: raw_amt / 10_f64.powi(dec),
                start_ts,
                end_ts,
            })
        })
        .collect())
}

/// Default ratio of peak 3h market fee to median 3h market fee on a day that triggers
/// adaptive `3h` slice emission instead of a single merged `24h` interval.
pub const ADAPTIVE_SURGE_MULTIPLIER: f64 = 1.5;

/// Indexes one finalized V3 UTC day from Base archive RPC + DeFiLlama and writes an immutable
/// `FinalizedMarketDay` (`24h` merged interval).
pub async fn sync_v3_market_day(
    rpc: &RpcPool,
    store: &mut LocalFileSnapshotStore,
    gauges: &[V3GaugeEntry],
    incentives: &[V3IncentiveProgram],
    day: UtcDay,
) -> Result<FinalizedMarketDay, SyncError> {
    let mut written =
        sync_v3_market_day_adaptive(rpc, store, gauges, incentives, day, false).await?;
    written
        .pop()
        .ok_or_else(|| SyncError::MissingData(format!("no intervals written for {}", day.to_iso())))
}

/// Indexes one finalized V3 UTC day as either:
/// - `1 × 24h` merged `FinalizedMarketDay` (when `!adaptive` or the day is calm), OR
/// - `8 × 3h` adaptive `MarketInterval` slices (when `adaptive` and peak `3h` market fee
///   reaches `>= ADAPTIVE_SURGE_MULTIPLIER ×` median `3h` fee on that day).
///
/// Uses the same `FEE_INTEGRATION_SUBSTEPS = 8` checkpoint samples (`zero` extra RPC calls
/// for fees and votes); `tvl_usd`, spot prices, and `token_quote_curves` are shared from `blk_end`.
pub async fn sync_v3_market_day_adaptive(
    rpc: &RpcPool,
    store: &mut LocalFileSnapshotStore,
    gauges: &[V3GaugeEntry],
    incentives: &[V3IncentiveProgram],
    day: UtcDay,
    adaptive: bool,
) -> Result<Vec<FinalizedMarketDay>, SyncError> {
    if !adaptive
        && let Some(existing) = store
            .get_market_day(ProtocolEra::V3, day)
            .map_err(WriteError::Store)?
    {
        return Ok(vec![existing]);
    }

    let approx_start = (V3_ANCHOR_BLOCK as i64 + (day.start_ts() - V3_ANCHOR_TS) / 2)
        .saturating_sub(2_000)
        .max(1) as u64;
    let (blk_start, _) = rpc
        .find_block_at_timestamp(day.start_ts(), approx_start)
        .await?;
    let (blk_end, blk_end_ts) = rpc.find_block_at_timestamp(day.end_ts(), blk_start).await?;
    let sample_blocks = substep_blocks(blk_start, blk_end, FEE_INTEGRATION_SUBSTEPS);
    let tag_end = format!("0x{blk_end:x}");

    let sel_fr = selector("feeRewardPerVotingPower()");
    let sel_sup = selector("totalSupply()");
    let sel_bal = selector("balanceOf(address)");

    let mut state_calls: Vec<(&str, String)> = Vec::with_capacity(gauges.len() * 2);
    for g in gauges {
        state_calls.push((g.rewards_manager.as_str(), sel_fr.clone()));
    }
    for g in gauges {
        state_calls.push((g.rewards_manager.as_str(), sel_sup.clone()));
    }
    let mut sampled_states: Vec<Vec<Option<String>>> = Vec::with_capacity(sample_blocks.len());
    for blk in &sample_blocks {
        let tag = format!("0x{blk:x}");
        sampled_states.push(rpc.eth_call_batch(&state_calls, &tag).await?);
    }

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

    // Fetch on-chain `slot0()` for all Slipstream V3 pools at `blk_end` to derive
    // liquid token spot prices directly from Base archive state.
    let sel_slot0 = selector("slot0()");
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
    let day_start = day.start_ts();
    let day_end = day.end_ts();
    let mut bribes_by_pool: HashMap<&PoolId, Vec<(&V3IncentiveProgram, f64)>> = HashMap::new();
    for prog in incentives {
        let overlap = (prog.end_ts.min(day_end) - prog.start_ts.max(day_start)).max(0);
        if overlap > 0 {
            let frac = (overlap as f64) / ((prog.end_ts - prog.start_ts) as f64);
            let amt = prog.amount_scaled * frac;
            if amt > 0.0 {
                token_decimals
                    .entry(prog.token.address().clone())
                    .or_insert(prog.decimals);
                price_tokens.insert(prog.token.address().clone());
                bribes_by_pool
                    .entry(&prog.pool_id)
                    .or_default()
                    .push((prog, amt));
            }
        }
    }

    // Derive on-chain spot prices for all liquid tokens (>= $25k quote reserve / >= $50k TVL),
    // and only query DeFiLlama as a fallback for illiquid/unmapped tokens.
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
    if let Ok(v3_aero_addr) = Address::parse(V3_AERO_TOKEN) {
        if let Some(&px) = prices.get(&v3_aero_addr) {
            prices.entry(aero_addr.clone()).or_insert(px);
        } else if let Some(&px) = prices.get(&aero_addr) {
            prices.entry(v3_aero_addr).or_insert(px);
        }
    }
    let aero_price_usd = prices.get(&aero_addr).copied().ok_or_else(|| {
        SyncError::MissingData(format!("missing AERO price for {}", day.to_iso()))
    })?;

    let mut pools = Vec::with_capacity(gauges.len());
    let num_substeps = sample_blocks.len().saturating_sub(1);
    let mut substep_market_fees = vec![0.0_f64; num_substeps];
    // Per-gauge cached data needed if this day splits into adaptive 3h slices.
    let mut gauge_substep_fees: Vec<Option<Vec<(f64, f64)>>> = Vec::with_capacity(gauges.len());
    let mut gauge_tvls: Vec<f64> = Vec::with_capacity(gauges.len());

    for (idx, g) in gauges.iter().enumerate() {
        let end_state = sampled_states
            .last()
            .ok_or_else(|| SyncError::MissingData("missing end-of-day state sample".to_string()))?;
        let sb = parse_u256_f64(end_state[gauges.len() + idx].as_deref());
        // `total_votes_aero` is the exact settlement voting power at `block_number` (`blk_end`),
        // matching `tvl_usd` and `FinalizedVoterDay` allocations sampled at `blk_end`.
        let total_votes_aero = sb / 1e18;

        let px0 = prices.get(g.token0.address()).copied().unwrap_or(0.0);
        let px1 = prices.get(g.token1.address()).copied().unwrap_or(0.0);

        let bal0 = parse_u256_f64(tvl_res[idx * 2].as_deref()) / 10_f64.powi(g.dec0);
        let bal1 = parse_u256_f64(tvl_res[idx * 2 + 1].as_deref()) / 10_f64.powi(g.dec1);
        let tvl_usd = (bal0 * px0 + bal1 * px1).max(0.0);
        gauge_tvls.push(tvl_usd);

        let gauge_samples: Vec<(Option<(f64, f64)>, f64)> = sampled_states
            .iter()
            .map(|st| {
                (
                    parse_u256_pair(st[idx].as_deref()),
                    parse_u256_f64(st[gauges.len() + idx].as_deref()),
                )
            })
            .collect();
        let sub_fees =
            integrate_fee_subintervals(&gauge_samples, g.dec0, g.dec1, px0, px1, tvl_usd);
        let mut amt0 = 0.0_f64;
        let mut amt1 = 0.0_f64;
        for (k, &(f0, f1)) in sub_fees.iter().enumerate() {
            amt0 += f0;
            amt1 += f1;
            if k < substep_market_fees.len() {
                substep_market_fees[k] += (f0 * px0 + f1 * px1).max(0.0);
            }
        }
        gauge_substep_fees.push(Some(sub_fees));

        // `VotingRewardsManager.feeRewardPerVotingPower()` aggregates all fee-stream revenue
        // notified to voters (base swap fees, Slipstream V3 dynamic fees, and any MEV tax routed
        // via `_notifyFeesAndAdvanceHistory`). It is tagged `TradingFee` because the contract
        // does not split MEV out separately; `RewardSource::Mev` stays reserved for a future split.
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
        if let Some(bribes) = bribes_by_pool.get(&g.pool_id) {
            for &(prog, amt) in bribes {
                let px = prices.get(prog.token.address()).copied().unwrap_or(0.0);
                rewards.push(TokenReward {
                    token: prog.token.clone(),
                    symbol: prog.symbol.clone(),
                    amount: amt,
                    spot_price_usd: px,
                    source: RewardSource::BribeIncentive,
                });
            }
        }

        // Skip completely dormant pools on this day so keeping all historical gauges in the
        // registry doesn't bloat snapshots with zero-activity entries.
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
            // Fraction of LP liquidity staked in AERO-earning mode (`app.aero.xyz/docs`);
            // on-chain `stakedLiquidity` / gauge-share read not yet wired.
            aero_earning_share: None,
            total_votes_aero,
            // Dynamic LP AERO emission cap (`app.aero.xyz/docs`) — on-chain cap read not yet wired.
            gauge_cap_votes: None,
            rewards,
        });
    }

    // Capture archive `Metaquoter` liquidation curves for every priced reward token on this day.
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

    let now_ts = now_unix_secs();
    if adaptive
        && num_substeps >= 2
        && should_split_adaptive_day(&substep_market_fees, ADAPTIVE_SURGE_MULTIPLIER)
    {
        let mut slices = Vec::with_capacity(num_substeps);
        let day_span_secs = day_end - day_start;
        for k in 0..num_substeps {
            let sub_blk_start = sample_blocks[k];
            let sub_blk_end = sample_blocks[k + 1];
            let sub_ts_start = day_start + (day_span_secs * (k as i64)) / (num_substeps as i64);
            let sub_ts_end = day_start + (day_span_secs * ((k + 1) as i64)) / (num_substeps as i64);
            let sub_duration_h = ((sub_ts_end - sub_ts_start).max(1) as f64) / 3_600.0;
            let end_state = &sampled_states[k + 1];

            let mut slice_pools = Vec::with_capacity(gauges.len());
            for (idx, g) in gauges.iter().enumerate() {
                let votes = parse_u256_f64(end_state[gauges.len() + idx].as_deref()) / 1e18;
                let tvl_usd = gauge_tvls[idx];
                let px0 = prices.get(g.token0.address()).copied().unwrap_or(0.0);
                let px1 = prices.get(g.token1.address()).copied().unwrap_or(0.0);
                let (amt0, amt1) = gauge_substep_fees[idx]
                    .as_deref()
                    .and_then(|v| v.get(k))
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
                for prog in incentives.iter().filter(|p| p.pool_id == g.pool_id) {
                    let overlap =
                        (prog.end_ts.min(sub_ts_end) - prog.start_ts.max(sub_ts_start)).max(0);
                    if overlap > 0 {
                        let frac = (overlap as f64) / ((prog.end_ts - prog.start_ts) as f64);
                        let amt = prog.amount_scaled * frac;
                        if amt > 0.0 {
                            let px = prices.get(prog.token.address()).copied().unwrap_or(0.0);
                            rewards.push(TokenReward {
                                token: prog.token.clone(),
                                symbol: prog.symbol.clone(),
                                amount: amt,
                                spot_price_usd: px,
                                source: RewardSource::BribeIncentive,
                            });
                        }
                    }
                }
                if votes <= 0.0 && tvl_usd <= 0.0 && rewards.is_empty() {
                    continue;
                }
                slice_pools.push(PoolDayFacts {
                    pool_id: g.pool_id.clone(),
                    gauge_id: Some(g.gauge_id.clone()),
                    symbol: g.display_symbol(),
                    token0: g.token0.clone(),
                    token1: g.token1.clone(),
                    kind: g.kind,
                    fee_tier: g.fee_tier,
                    tvl_usd,
                    aero_earning_share: None,
                    total_votes_aero: votes,
                    gauge_cap_votes: None,
                    rewards,
                });
            }

            let slice = FinalizedMarketDay {
                schema_version: SCHEMA_VERSION,
                day,
                era: ProtocolEra::V3,
                start_block: Some(sub_blk_start),
                start_timestamp: Some(sub_ts_start),
                block_number: sub_blk_end,
                block_timestamp: if k + 1 == num_substeps {
                    blk_end_ts
                } else {
                    sub_ts_end
                },
                duration_hours: sub_duration_h,
                aero_price_usd,
                pools: slice_pools,
                token_quote_curves: token_quote_curves.clone(),
            };
            match store.put_validated_market_day(&slice, now_ts) {
                Ok(())
                | Err(WriteError::Store(aero_autovoter_core::ports::StoreError::AlreadyExists(
                    _,
                ))) => {}
                Err(e) => return Err(e.into()),
            }
            slices.push(slice);
        }
        return Ok(slices);
    }

    let snapshot = FinalizedMarketDay {
        schema_version: SCHEMA_VERSION,
        day,
        era: ProtocolEra::V3,
        start_block: Some(blk_start),
        start_timestamp: Some(day.start_ts()),
        block_number: blk_end,
        block_timestamp: blk_end_ts,
        duration_hours: 24.0,
        aero_price_usd,
        pools,
        token_quote_curves,
    };

    match store.put_validated_market_day(&snapshot, now_ts) {
        Ok(()) => {}
        Err(WriteError::Store(aero_autovoter_core::ports::StoreError::AlreadyExists(_)))
            if adaptive => {}
        Err(e) => return Err(e.into()),
    }
    Ok(vec![snapshot])
}

/// Discovers all 40acres `sAERO` `tokenId`s held across `PortfolioManager` factories at `"latest"`.
pub async fn discover_40a_saero_token_ids(rpc: &RpcPool) -> Result<Vec<u64>, SyncError> {
    discover_40a_saero_token_ids_at(rpc, "latest").await
}

/// Discovers all 40acres `sAERO` `tokenId`s held across `PortfolioManager` factories
/// at an explicit archive `block_tag` (`0x...` or `"latest"`), avoiding survivorship bias
/// when reconstructing historical voter days.
pub async fn discover_40a_saero_token_ids_at(
    rpc: &RpcPool,
    block_tag: &str,
) -> Result<Vec<u64>, SyncError> {
    let sel_factories = selector("getAllFactories()");
    let fac_res = rpc
        .rpc_single(
            "eth_call",
            json!([{"to": PORTFOLIO_MANAGER, "data": sel_factories}, block_tag]),
        )
        .await?;
    let factories =
        decode_abi_address_array(fac_res.get("result").and_then(serde_json::Value::as_str));
    if factories.is_empty() {
        return Ok(Vec::new());
    }

    let sel_portfolios = selector("getAllPortfolios()");
    let p_calls: Vec<(&str, String)> = factories
        .iter()
        .map(|f| (f.as_str(), sel_portfolios.clone()))
        .collect();
    let p_res = rpc.eth_call_batch(&p_calls, block_tag).await?;
    let mut uniq_portfolios = BTreeSet::new();
    for r in p_res {
        for p in decode_abi_address_array(r.as_deref()) {
            uniq_portfolios.insert(p);
        }
    }
    let portfolios: Vec<Address> = uniq_portfolios.into_iter().collect();
    if portfolios.is_empty() {
        return Ok(Vec::new());
    }

    let sel_bal = selector("balanceOf(address)");
    let cnt_calls: Vec<(&str, String)> = portfolios
        .iter()
        .map(|p| (SAERO_VE, format!("{sel_bal}{}", pad_addr(p))))
        .collect();
    let cnt_res = rpc.eth_call_batch(&cnt_calls, block_tag).await?;

    let sel_tok_idx = selector("tokenOfOwnerByIndex(address,uint256)");
    let mut id_calls: Vec<(&str, String)> = Vec::new();
    for (p, cr) in portfolios.iter().zip(cnt_res) {
        let count = parse_u256_u64(cr.as_deref()).min(64);
        for j in 0..count {
            id_calls.push((
                SAERO_VE,
                format!("{sel_tok_idx}{}{}", pad_addr(p), pad_u256(j)),
            ));
        }
    }
    let id_res = rpc.eth_call_batch(&id_calls, block_tag).await?;
    let mut token_ids = BTreeSet::new();
    for r in id_res {
        let tid = parse_u256_u64(r.as_deref());
        if tid > 0 {
            token_ids.insert(tid);
        }
    }
    Ok(token_ids.into_iter().collect())
}

/// Indexes any observed V3 autovoter's exact historical on-chain `sAERO` allocations
/// at `day`'s archive block (never `"latest"`) and writes an immutable `FinalizedVoterDay`.
pub async fn sync_v3_voter_day(
    rpc: &RpcPool,
    store: &mut LocalFileSnapshotStore,
    gauges: &[V3GaugeEntry],
    voter: ObservedVoterId,
    token_ids: &[u64],
    day: UtcDay,
) -> Result<FinalizedVoterDay, SyncError> {
    if let Some(existing) = store
        .get_voter_day(&voter, ProtocolEra::V3, day)
        .map_err(WriteError::Store)?
    {
        return Ok(existing);
    }

    let (blk_end, blk_end_ts) = if let Some(market) = store
        .get_market_day(ProtocolEra::V3, day)
        .map_err(WriteError::Store)?
    {
        (market.block_number, market.block_timestamp)
    } else {
        let approx = (V3_ANCHOR_BLOCK as i64 + (day.end_ts() - V3_ANCHOR_TS) / 2)
            .saturating_sub(2_000)
            .max(1) as u64;
        rpc.find_block_at_timestamp(day.end_ts(), approx).await?
    };
    let tag = format!("0x{blk_end:x}");

    let gauge_to_pool: HashMap<&Address, &PoolId> = gauges
        .iter()
        .map(|g| (g.gauge_id.address(), &g.pool_id))
        .collect();

    let sel_alloc_gauges = selector("allocatedGauges(uint256)");
    let sel_allocations = selector("allocations(uint256,address)");

    let g_calls: Vec<(&str, String)> = token_ids
        .iter()
        .map(|&tid| (LEAF_VOTER, format!("{sel_alloc_gauges}{}", pad_u256(tid))))
        .collect();
    let g_res = rpc.eth_call_batch(&g_calls, &tag).await?;

    let mut a_calls: Vec<(&str, String)> = Vec::new();
    let mut a_gauges: Vec<Address> = Vec::new();
    for (&tid, gr) in token_ids.iter().zip(g_res) {
        for gauge_addr in decode_abi_address_array(gr.as_deref()) {
            a_calls.push((
                LEAF_VOTER,
                format!(
                    "{sel_allocations}{}{}",
                    pad_u256(tid),
                    pad_addr(&gauge_addr)
                ),
            ));
            a_gauges.push(gauge_addr);
        }
    }
    let a_res = rpc.eth_call_batch(&a_calls, &tag).await?;

    let mut pool_allocs: BTreeMap<PoolId, f64> = BTreeMap::new();
    for (gauge_addr, ar) in a_gauges.into_iter().zip(a_res) {
        let alloc_aero = parse_u256_f64(ar.as_deref()) / 1e18;
        if alloc_aero > 0.0
            && let Some(&pool_id) = gauge_to_pool.get(&gauge_addr)
        {
            *pool_allocs.entry(pool_id.clone()).or_insert(0.0) += alloc_aero;
        }
    }

    let total_allocated_aero: f64 = pool_allocs.values().sum();
    if total_allocated_aero <= 0.0 {
        return Err(SyncError::MissingData(format!(
            "no {voter:?} V3 allocations found at block {blk_end} for {}",
            day.to_iso()
        )));
    }

    let weights: BTreeMap<PoolId, f64> = pool_allocs
        .into_iter()
        .map(|(pid, alloc)| (pid, alloc / total_allocated_aero))
        .collect();

    let voter_day = FinalizedVoterDay {
        schema_version: SCHEMA_VERSION,
        voter,
        day,
        era: ProtocolEra::V3,
        block_number: blk_end,
        block_timestamp: blk_end_ts,
        total_allocated_aero,
        weights,
    };

    store.put_validated_voter_day(&voter_day, now_unix_secs())?;
    Ok(voter_day)
}

/// Indexes 40acres's exact historical on-chain V3 `sAERO` allocations at `day`'s archive block,
/// discovering 40acres's held `tokenId`s at that historical block (falling back to `fallback_token_ids`
/// only if historical discovery returns empty).
pub async fn sync_40a_v3_voter_day(
    rpc: &RpcPool,
    store: &mut LocalFileSnapshotStore,
    gauges: &[V3GaugeEntry],
    fallback_token_ids: &[u64],
    day: UtcDay,
) -> Result<FinalizedVoterDay, SyncError> {
    if let Some(existing) = store
        .get_voter_day(&ObservedVoterId::FortyAcres, ProtocolEra::V3, day)
        .map_err(WriteError::Store)?
    {
        return Ok(existing);
    }

    let blk_end = if let Some(market) = store
        .get_market_day(ProtocolEra::V3, day)
        .map_err(WriteError::Store)?
    {
        market.block_number
    } else {
        let approx = (V3_ANCHOR_BLOCK as i64 + (day.end_ts() - V3_ANCHOR_TS) / 2)
            .saturating_sub(2_000)
            .max(1) as u64;
        rpc.find_block_at_timestamp(day.end_ts(), approx).await?.0
    };
    let tag = format!("0x{blk_end:x}");
    let historical_ids = discover_40a_saero_token_ids_at(rpc, &tag)
        .await
        .unwrap_or_default();
    let ids = if historical_ids.is_empty() {
        fallback_token_ids
    } else {
        &historical_ids
    };

    sync_v3_voter_day(rpc, store, gauges, ObservedVoterId::FortyAcres, ids, day).await
}

/// Indexes Aero's official public Autopilot Relays (`sAERO Maxi` + `USDC Maxi`)
/// exact historical on-chain V3 allocations at `day`'s archive block.
pub async fn sync_autopilot_v3_voter_day(
    rpc: &RpcPool,
    store: &mut LocalFileSnapshotStore,
    gauges: &[V3GaugeEntry],
    day: UtcDay,
) -> Result<FinalizedVoterDay, SyncError> {
    sync_v3_voter_day(
        rpc,
        store,
        gauges,
        ObservedVoterId::Autopilot,
        &AUTOPILOT_PUBLIC_TOKEN_IDS,
        day,
    )
    .await
}

/// Fetches a single `sAERO` NFT's live voting power (`balanceOfNFT(uint256)`),
/// cooldown state (`allocationCooldown()`, `lastAllocated(uint256)`,
/// `accumulatedCooldownReduction(uint256)`), and current gauge allocations at `"latest"`.
pub async fn fetch_live_nft_state(
    rpc: &RpcPool,
    gauges: &[V3GaugeEntry],
    token_id: u64,
) -> Result<LiveNftState, SyncError> {
    fetch_live_nft_state_with_custody(rpc, gauges, token_id, NftCustody::Wallet, None).await
}

async fn fetch_live_nft_state_with_custody(
    rpc: &RpcPool,
    gauges: &[V3GaugeEntry],
    token_id: u64,
    custody: NftCustody,
    holder_address: Option<Address>,
) -> Result<LiveNftState, SyncError> {
    let gauge_to_pool: HashMap<&Address, &PoolId> = gauges
        .iter()
        .map(|g| (g.gauge_id.address(), &g.pool_id))
        .collect();

    let sel_bal_nft = selector("balanceOfNFT(uint256)");
    let sel_alloc_gauges = selector("allocatedGauges(uint256)");
    let sel_allocations = selector("allocations(uint256,address)");
    let sel_cooldown = selector("allocationCooldown()");
    let sel_last_alloc = selector("lastAllocated(uint256)");
    let sel_cd_red = selector("accumulatedCooldownReduction(uint256)");
    let tid_pad = pad_u256(token_id);

    let init_calls = vec![
        (SAERO_VE, format!("{sel_bal_nft}{tid_pad}")),
        (LEAF_VOTER, format!("{sel_alloc_gauges}{tid_pad}")),
        (LEAF_VOTER, sel_cooldown),
        (LEAF_VOTER, format!("{sel_last_alloc}{tid_pad}")),
        (LEAF_VOTER, format!("{sel_cd_red}{tid_pad}")),
    ];
    let init_res = rpc.eth_call_batch(&init_calls, "latest").await?;
    let bal_nft_aero = parse_u256_f64(init_res.first().and_then(Option::as_deref)) / 1e18;
    let allocated_gauges = decode_abi_address_array(init_res.get(1).and_then(Option::as_deref));
    let cooldown_raw = parse_u256_u64(init_res.get(2).and_then(Option::as_deref));
    let last_alloc_raw = parse_u256_u64(init_res.get(3).and_then(Option::as_deref));
    let cd_red_raw = parse_u256_u64(init_res.get(4).and_then(Option::as_deref));

    let cooldown_secs = (cooldown_raw > 0).then_some(cooldown_raw);
    let last_allocated_ts = (last_alloc_raw > 0).then_some(last_alloc_raw);
    let now_u64 = now_unix_secs().max(0) as u64;
    let cooldown_unlock_ts = match (last_allocated_ts, cooldown_secs) {
        (Some(last), Some(cd)) => Some(last.saturating_add(cd).saturating_sub(cd_red_raw)),
        _ => None,
    };
    let is_unlocked_now = cooldown_unlock_ts.is_none_or(|unlock| now_u64 >= unlock);

    let mut current_allocations: BTreeMap<PoolId, f64> = BTreeMap::new();
    if !allocated_gauges.is_empty() {
        let a_calls: Vec<(&str, String)> = allocated_gauges
            .iter()
            .map(|g| {
                (
                    LEAF_VOTER,
                    format!("{sel_allocations}{tid_pad}{}", pad_addr(g)),
                )
            })
            .collect();
        let a_res = rpc.eth_call_batch(&a_calls, "latest").await?;
        for (gauge_addr, ar) in allocated_gauges.iter().zip(a_res) {
            let alloc_aero = parse_u256_f64(ar.as_deref()) / 1e18;
            if alloc_aero > 0.0
                && let Some(&pool_id) = gauge_to_pool.get(gauge_addr)
            {
                *current_allocations.entry(pool_id.clone()).or_insert(0.0) += alloc_aero;
            }
        }
    }

    let total_allocated_aero: f64 = current_allocations.values().sum();
    let voting_power_aero = if bal_nft_aero > 0.0 {
        bal_nft_aero
    } else {
        total_allocated_aero
    };

    Ok(LiveNftState {
        token_id,
        custody,
        holder_address,
        voting_power_aero,
        total_allocated_aero,
        last_allocated_ts,
        cooldown_secs,
        cooldown_unlock_ts,
        is_unlocked_now,
        current_allocations,
    })
}

/// Discovers all `sAERO` NFTs associated with `wallet` — both directly held in `SAERO_VE`
/// and escrowed inside any 40acres `FortyAcresPortfolioAccount` deployed via `PORTFOLIO_MANAGER`.
pub async fn discover_wallet_saero_nfts(
    rpc: &RpcPool,
    gauges: &[V3GaugeEntry],
    wallet: &Address,
) -> Result<Vec<LiveNftState>, SyncError> {
    // 1. Discover all 40acres factories and check `portfolioOf(wallet)` on each.
    let sel_factories = selector("getAllFactories()");
    let fac_res = rpc
        .rpc_single(
            "eth_call",
            json!([{"to": PORTFOLIO_MANAGER, "data": sel_factories}, "latest"]),
        )
        .await?;
    let factories =
        decode_abi_address_array(fac_res.get("result").and_then(serde_json::Value::as_str));

    let mut holders: Vec<(Address, NftCustody)> = vec![(wallet.clone(), NftCustody::Wallet)];
    if !factories.is_empty() {
        let sel_portfolio_of = selector("portfolioOf(address)");
        let sel_get_portfolio = selector("getPortfolio(address)");
        let w_pad = pad_addr(wallet);
        let mut p_calls: Vec<(&str, String)> = Vec::with_capacity(factories.len() * 2);
        for f in &factories {
            p_calls.push((f.as_str(), format!("{sel_portfolio_of}{w_pad}")));
            p_calls.push((f.as_str(), format!("{sel_get_portfolio}{w_pad}")));
        }
        let p_res = rpc.eth_call_batch(&p_calls, "latest").await?;
        let mut seen_portfolios: BTreeSet<Address> = BTreeSet::new();
        for r in p_res {
            if let Some(addr) = decode_abi_address(r.as_deref())
                && addr != *wallet
                && seen_portfolios.insert(addr.clone())
            {
                holders.push((addr, NftCustody::FortyAcres));
            }
        }
    }

    // 2. Enumerate `SAERO_VE` NFTs owned by each holder (wallet + 40acres portfolios).
    let sel_bal = selector("balanceOf(address)");
    let bal_calls: Vec<(&str, String)> = holders
        .iter()
        .map(|(addr, _)| (SAERO_VE, format!("{sel_bal}{}", pad_addr(addr))))
        .collect();
    let bal_res = rpc.eth_call_batch(&bal_calls, "latest").await?;

    let sel_tok_idx = selector("tokenOfOwnerByIndex(address,uint256)");
    let mut id_calls: Vec<(&str, String)> = Vec::new();
    let mut id_meta: Vec<(Address, NftCustody)> = Vec::new();
    for ((addr, custody), br) in holders.iter().zip(bal_res) {
        let count = parse_u256_u64(br.as_deref()).min(64);
        for idx in 0..count {
            id_calls.push((
                SAERO_VE,
                format!("{sel_tok_idx}{}{}", pad_addr(addr), pad_u256(idx)),
            ));
            id_meta.push((addr.clone(), *custody));
        }
    }

    if id_calls.is_empty() {
        return Ok(Vec::new());
    }

    let id_res = rpc.eth_call_batch(&id_calls, "latest").await?;
    let mut seen_ids: BTreeSet<u64> = BTreeSet::new();
    let mut discovered: Vec<(u64, NftCustody, Address)> = Vec::new();
    for ((holder, custody), r) in id_meta.into_iter().zip(id_res) {
        let tid = parse_u256_u64(r.as_deref());
        if tid > 0 && seen_ids.insert(tid) {
            discovered.push((tid, custody, holder));
        }
    }

    // 3. Batch-fetch live voting power, cooldowns, and current allocations for all discovered NFTs.
    let gauge_to_pool: HashMap<&Address, &PoolId> = gauges
        .iter()
        .map(|g| (g.gauge_id.address(), &g.pool_id))
        .collect();
    let sel_bal_nft = selector("balanceOfNFT(uint256)");
    let sel_alloc_gauges = selector("allocatedGauges(uint256)");
    let sel_allocations = selector("allocations(uint256,address)");
    let sel_cooldown = selector("allocationCooldown()");
    let sel_last_alloc = selector("lastAllocated(uint256)");
    let sel_cd_red = selector("accumulatedCooldownReduction(uint256)");

    let mut meta_calls: Vec<(&str, String)> = Vec::with_capacity(1 + discovered.len() * 4);
    meta_calls.push((LEAF_VOTER, sel_cooldown));
    for (tid, _, _) in &discovered {
        let tid_pad = pad_u256(*tid);
        meta_calls.push((SAERO_VE, format!("{sel_bal_nft}{tid_pad}")));
        meta_calls.push((LEAF_VOTER, format!("{sel_alloc_gauges}{tid_pad}")));
        meta_calls.push((LEAF_VOTER, format!("{sel_last_alloc}{tid_pad}")));
        meta_calls.push((LEAF_VOTER, format!("{sel_cd_red}{tid_pad}")));
    }
    let meta_res = rpc.eth_call_batch(&meta_calls, "latest").await?;
    let cooldown_raw = parse_u256_u64(meta_res.first().and_then(Option::as_deref));
    let cooldown_secs = (cooldown_raw > 0).then_some(cooldown_raw);
    let now_u64 = now_unix_secs().max(0) as u64;

    let mut parsed_meta: Vec<(
        u64,
        NftCustody,
        Address,
        f64,
        Vec<Address>,
        Option<u64>,
        Option<u64>,
    )> = Vec::with_capacity(discovered.len());
    let mut alloc_calls: Vec<(&str, String)> = Vec::new();
    let mut alloc_owners: Vec<(usize, Address)> = Vec::new();

    for (idx, (tid, custody, holder)) in discovered.into_iter().enumerate() {
        let base = 1 + idx * 4;
        let bal_nft_aero = parse_u256_f64(meta_res.get(base).and_then(Option::as_deref)) / 1e18;
        let allocated_gauges =
            decode_abi_address_array(meta_res.get(base + 1).and_then(Option::as_deref));
        let last_alloc_raw = parse_u256_u64(meta_res.get(base + 2).and_then(Option::as_deref));
        let cd_red_raw = parse_u256_u64(meta_res.get(base + 3).and_then(Option::as_deref));
        let last_allocated_ts = (last_alloc_raw > 0).then_some(last_alloc_raw);
        let cooldown_unlock_ts = match (last_allocated_ts, cooldown_secs) {
            (Some(last), Some(cd)) => Some(last.saturating_add(cd).saturating_sub(cd_red_raw)),
            _ => None,
        };
        let tid_pad = pad_u256(tid);
        for g in &allocated_gauges {
            alloc_calls.push((
                LEAF_VOTER,
                format!("{sel_allocations}{tid_pad}{}", pad_addr(g)),
            ));
            alloc_owners.push((idx, g.clone()));
        }
        parsed_meta.push((
            tid,
            custody,
            holder,
            bal_nft_aero,
            allocated_gauges,
            last_allocated_ts,
            cooldown_unlock_ts,
        ));
    }

    let mut per_nft_allocs: Vec<BTreeMap<PoolId, f64>> = vec![BTreeMap::new(); parsed_meta.len()];
    if !alloc_calls.is_empty() {
        let alloc_res = rpc.eth_call_batch(&alloc_calls, "latest").await?;
        for ((nft_idx, gauge_addr), ar) in alloc_owners.into_iter().zip(alloc_res) {
            let alloc_aero = parse_u256_f64(ar.as_deref()) / 1e18;
            if alloc_aero > 0.0
                && let Some(&pool_id) = gauge_to_pool.get(&gauge_addr)
            {
                *per_nft_allocs[nft_idx]
                    .entry(pool_id.clone())
                    .or_insert(0.0) += alloc_aero;
            }
        }
    }

    let mut out = Vec::with_capacity(parsed_meta.len());
    for (
        (tid, custody, holder, bal_nft_aero, _gauges, last_allocated_ts, cooldown_unlock_ts),
        current_allocations,
    ) in parsed_meta.into_iter().zip(per_nft_allocs)
    {
        let total_allocated_aero: f64 = current_allocations.values().sum();
        let voting_power_aero = if bal_nft_aero > 0.0 {
            bal_nft_aero
        } else {
            total_allocated_aero
        };
        let is_unlocked_now = cooldown_unlock_ts.is_none_or(|unlock| now_u64 >= unlock);
        out.push(LiveNftState {
            token_id: tid,
            custody,
            holder_address: Some(holder),
            voting_power_aero,
            total_allocated_aero,
            last_allocated_ts,
            cooldown_secs,
            cooldown_unlock_ts,
            is_unlocked_now,
            current_allocations,
        });
    }
    out.sort_by(|a, b| {
        b.voting_power_aero
            .total_cmp(&a.voting_power_aero)
            .then_with(|| a.token_id.cmp(&b.token_id))
    });
    Ok(out)
}

/// Fetches live `totalSupply()` (total AERO votes) for every known V3 gauge at `"latest"`.
pub async fn fetch_live_gauge_votes(
    rpc: &RpcPool,
    gauges: &[V3GaugeEntry],
) -> Result<HashMap<PoolId, f64>, SyncError> {
    let sel_sup = selector("totalSupply()");
    let calls: Vec<(&str, String)> = gauges
        .iter()
        .map(|g| (g.rewards_manager.as_str(), sel_sup.clone()))
        .collect();
    let res = rpc.eth_call_batch(&calls, "latest").await?;
    let mut map = HashMap::with_capacity(gauges.len());
    for (g, r) in gauges.iter().zip(res) {
        let votes = parse_u256_f64(r.as_deref()) / 1e18;
        if votes.is_finite() && votes >= 0.0 {
            map.insert(g.pool_id.clone(), votes);
        }
    }
    Ok(map)
}

fn parse_u256_pair(hex_opt: Option<&str>) -> Option<(f64, f64)> {
    let raw = hex_opt?;
    let clean = raw.strip_prefix("0x").unwrap_or(raw);
    if clean.len() < 128 {
        return None;
    }
    Some((
        parse_u256_f64(Some(&clean[0..64])),
        parse_u256_f64(Some(&clean[64..128])),
    ))
}

/// Returns `true` if a gauge has any current or historical lifetime activity on-chain
/// (`totalSupply > 0`, non-zero lifetime `feeRewardPerVotingPower`, or `incentiveCount > 0`).
#[must_use]
pub fn has_lifetime_gauge_activity(
    votes_aero: f64,
    fee_accum: Option<(f64, f64)>,
    incentive_count: u64,
) -> bool {
    votes_aero > 0.0
        || incentive_count > 0
        || fee_accum.is_some_and(|(f0, f1)| f0 > 0.0 || f1 > 0.0)
}

/// Generates `substeps + 1` evenly spaced block numbers covering `[blk_start, blk_end]`.
#[must_use]
pub fn substep_blocks(blk_start: u64, blk_end: u64, substeps: usize) -> Vec<u64> {
    if blk_end <= blk_start || substeps == 0 {
        return vec![blk_start];
    }
    let span = blk_end - blk_start;
    let steps = substeps as u64;
    let mut blocks = Vec::with_capacity(substeps + 1);
    for i in 0..=steps {
        let blk = blk_start + (span.saturating_mul(i)) / steps;
        if blocks.last().copied() != Some(blk) {
            blocks.push(blk);
        }
    }
    blocks
}

/// Returns `true` when peak `3h` market fee on a day exceeds `multiplier ×` the median
/// `3h` market fee on that day, triggering adaptive `3h` interval emission.
#[must_use]
pub fn should_split_adaptive_day(substep_fees_usd: &[f64], multiplier: f64) -> bool {
    let mut positive: Vec<f64> = substep_fees_usd
        .iter()
        .copied()
        .filter(|v| v.is_finite() && *v > 0.0)
        .collect();
    if positive.len() < 2 {
        return false;
    }
    positive.sort_by(f64::total_cmp);
    let mid = positive.len() / 2;
    let median = if positive.len() % 2 == 1 {
        positive[mid]
    } else {
        0.5 * (positive[mid - 1] + positive[mid])
    };
    let max_fee = *positive.last().unwrap_or(&0.0);
    median > 0.0 && max_fee >= median * multiplier.max(1.0)
}

/// Integrates `feeRewardPerVotingPower()` across ordered intra-day samples
/// `(fr_pair, total_supply_raw)`, returning one `(amt0, amt1)` delta per sub-interval.
///
/// Any sub-interval where voting power is in a launch ramp (`< 1,000 AERO` or `> 10x` jump),
/// where either boundary read failed, or where the sub-interval fee fails plausibility
/// yields `(0.0, 0.0)` individually rather than discarding the entire 24h day.
#[must_use]
pub fn integrate_fee_subintervals(
    samples: &[(Option<(f64, f64)>, f64)],
    dec0: i32,
    dec1: i32,
    px0: f64,
    px1: f64,
    tvl_usd: f64,
) -> Vec<(f64, f64)> {
    let scale0 = FEE_ACCUMULATOR_PRECISION * 10_f64.powi(dec0);
    let scale1 = FEE_ACCUMULATOR_PRECISION * 10_f64.powi(dec1);
    let mut out = Vec::with_capacity(samples.len().saturating_sub(1));

    for pair in samples.windows(2) {
        let (fr_a, sa) = pair[0];
        let (fr_b, sb) = pair[1];
        let ramp = sa < 1_000e18 || sb < 1_000e18 || sb > sa * 10.0;
        if ramp {
            out.push((0.0, 0.0));
            continue;
        }
        let (Some((f0a, f1a)), Some((f0b, f1b))) = (fr_a, fr_b) else {
            out.push((0.0, 0.0));
            continue;
        };
        let avg_sup = 0.5 * (sa + sb);
        let df0 = (f0b - f0a).max(0.0);
        let df1 = (f1b - f1a).max(0.0);
        let amt0 = df0 * avg_sup / scale0;
        let amt1 = df1 * avg_sup / scale1;
        if is_plausible_daily_trading_fee(amt0, px0, amt1, px1, tvl_usd) {
            out.push((amt0, amt1));
        } else {
            out.push((0.0, 0.0));
        }
    }

    out
}

/// Sums [`integrate_fee_subintervals`] across all intra-day samples into a 24h total.
#[must_use]
pub fn integrate_fee_accumulator_samples(
    samples: &[(Option<(f64, f64)>, f64)],
    dec0: i32,
    dec1: i32,
    px0: f64,
    px1: f64,
    tvl_usd: f64,
) -> (f64, f64) {
    integrate_fee_subintervals(samples, dec0, dec1, px0, px1, tvl_usd)
        .into_iter()
        .fold((0.0, 0.0), |(a0, a1), (b0, b1)| (a0 + b0, a1 + b1))
}

/// Guards against intra-day `feeRewardPerVotingPower()` accumulator blowups when
/// voting power transiently dips near zero mid-day (so `sa` and `sb` look normal,
/// but `df * 0.5 * (sa + sb)` explodes by orders of magnitude).
///
/// Across normal Aerodrome V3 pools, daily trading fees are well below 50% of TVL;
/// anything above 200% of TVL in a single 24h window (or > 1e12 raw tokens on an
/// unpriced leg) is an integration artifact rather than real swap revenue.
const MAX_DAILY_FEE_TO_TVL_RATIO: f64 = 2.0;
const MAX_RAW_DAILY_FEE_TOKENS: f64 = 1e12;

fn is_plausible_daily_trading_fee(amt0: f64, px0: f64, amt1: f64, px1: f64, tvl_usd: f64) -> bool {
    if !amt0.is_finite()
        || !amt1.is_finite()
        || amt0 > MAX_RAW_DAILY_FEE_TOKENS
        || amt1 > MAX_RAW_DAILY_FEE_TOKENS
    {
        return false;
    }
    let fee_usd = amt0 * px0 + amt1 * px1;
    if !fee_usd.is_finite() {
        return false;
    }
    if tvl_usd > 0.0 && fee_usd > tvl_usd * MAX_DAILY_FEE_TO_TVL_RATIO {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plausible_trading_fee_accepts_high_turnover_real_pools() {
        // Real high-turnover CL pool: $5,294 TVL, $1,463 daily fees (28% of TVL).
        assert!(is_plausible_daily_trading_fee(
            731.5, 1.0, 731.5, 1.0, 5_294.0
        ));
        // Flagship WETH/USDC pool: $11M TVL, $19k daily fees.
        assert!(is_plausible_daily_trading_fee(
            5.7,
            1_755.0,
            9_188.0,
            1.0,
            11_074_291.0
        ));
    }

    #[test]
    fn plausible_trading_fee_rejects_intraday_accumulator_blowups() {
        // 2026-11-19 USDC / HIMSc: $96.7M fees on $245k TVL.
        assert!(!is_plausible_daily_trading_fee(
            42_072_937.0,
            1.0,
            3_426_714.0,
            15.96,
            245_749.0
        ));
        // 2026-11-19 USDC / HOODc: $2.56e24 USDC + 2.12e22 unpriced HOODc on $110k TVL.
        assert!(!is_plausible_daily_trading_fee(
            2.56e24, 1.0, 2.12e22, 0.0, 110_446.0
        ));
        // Unpriced token blowup even if TVL is 0.
        assert!(!is_plausible_daily_trading_fee(0.0, 0.0, 2.12e22, 0.0, 0.0));
    }

    #[test]
    fn substep_blocks_produces_exact_endpoints_and_evenly_spaced_boundaries() {
        let blocks = substep_blocks(1000, 1800, 4);
        assert_eq!(blocks, vec![1000, 1200, 1400, 1600, 1800]);
        assert_eq!(substep_blocks(1000, 1000, 4), vec![1000]);
    }

    #[test]
    fn integrate_fee_accumulator_skips_only_corrupt_subinterval_instead_of_whole_day() {
        // 4 sub-intervals (5 samples): intervals 0, 1, 3 are clean; interval 2 has a >10x ramp.
        // Clean sub-interval: df0 = 1e24, avg_sup = 2_000e18 (2k AERO), dec0 = 18 => amt0 = 2_000.0 each.
        let s = 2_000e18;
        let samples = vec![
            (Some((0.0, 0.0)), s),
            (Some((1e24, 0.0)), s),          // +2_000 token0
            (Some((2e24, 0.0)), s),          // +2_000 token0
            (Some((100e24, 0.0)), s * 20.0), // >10x ramp -> skipped!
            (Some((101e24, 0.0)), s * 20.0), // +40_000 token0
        ];
        let (amt0, amt1) =
            integrate_fee_accumulator_samples(&samples, 18, 6, 1.0, 1.0, 1_000_000.0);
        assert!(
            (amt0 - 44_000.0).abs() < 1e-6,
            "expected 44_000.0 token0 across 3 clean sub-intervals, got {amt0}"
        );
        assert_eq!(amt1, 0.0);
    }

    #[test]
    fn should_split_adaptive_day_triggers_only_on_fee_surge() {
        let calm = [100.0, 105.0, 98.0, 102.0, 101.0, 99.0, 103.0, 100.0];
        assert!(!should_split_adaptive_day(&calm, ADAPTIVE_SURGE_MULTIPLIER));

        let surge = [100.0, 100.0, 100.0, 100.0, 100.0, 100.0, 220.0, 180.0];
        assert!(should_split_adaptive_day(&surge, ADAPTIVE_SURGE_MULTIPLIER));

        assert!(!should_split_adaptive_day(
            &[100.0],
            ADAPTIVE_SURGE_MULTIPLIER
        ));
        assert!(!should_split_adaptive_day(
            &[0.0, 0.0],
            ADAPTIVE_SURGE_MULTIPLIER
        ));
    }

    #[test]
    fn lifetime_gauge_activity_retains_retired_gauges_and_prunes_never_used_pools() {
        // Retired gauge: 0 current votes, but had historical fees -> kept!
        assert!(has_lifetime_gauge_activity(0.0, Some((1.0, 0.0)), 0));
        // Retired gauge: 0 current votes, 0 fees, but had a bribe program -> kept!
        assert!(has_lifetime_gauge_activity(0.0, Some((0.0, 0.0)), 1));
        // Never-used spam pool: 0 votes, 0 fees, 0 bribes -> pruned!
        assert!(!has_lifetime_gauge_activity(0.0, Some((0.0, 0.0)), 0));
        assert!(!has_lifetime_gauge_activity(0.0, None, 0));
    }

    #[test]
    #[ignore = "live Base RPC check against real wallet"]
    fn discover_wallet_nfts_live() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let rpc = RpcPool::new(crate::rpc::resolve_rpc_pool()).unwrap();
            let gauges = load_v3_gauges(Path::new("../data")).unwrap_or_default();
            let wallet_raw = std::env::var("TEST_WALLET")
                .expect("set TEST_WALLET=0x... to run live wallet discovery test");
            let wallet = Address::parse(&wallet_raw).unwrap();
            let nfts = discover_wallet_saero_nfts(&rpc, &gauges, &wallet)
                .await
                .expect("live wallet discovery should succeed");
            eprintln!("Discovered {} sAERO NFTs for {wallet}:", nfts.len());
            for nft in &nfts {
                eprintln!(
                    "  token_id={} custody={:?} power={:.1} AERO unlocked={} unlock_ts={:?} allocs={}",
                    nft.token_id,
                    nft.custody,
                    nft.voting_power_aero,
                    nft.is_unlocked_now,
                    nft.cooldown_unlock_ts,
                    nft.current_allocations.len()
                );
            }
            assert!(!nfts.is_empty(), "expected at least one NFT for test wallet");
        });
    }

    #[test]
    fn incentive_cache_validates_ttl_and_gauge_count() {
        let dir = std::env::temp_dir().join(format!(
            "aero_inc_cache_test_{}_{}",
            std::process::id(),
            now_unix_secs()
        ));
        let prog = V3IncentiveProgram {
            pool_id: PoolId::parse("0x1111111111111111111111111111111111111111").unwrap(),
            token: TokenId::parse("0x833589fcd6edb6e08f4c7c32d4f71b54bda02913").unwrap(),
            symbol: "USDC".to_string(),
            decimals: 6,
            amount_scaled: 123.45,
            start_ts: 1_790_000_000,
            end_ts: 1_790_600_000,
        };
        save_cached_incentives(&dir, 304, 1_000, std::slice::from_ref(&prog)).unwrap();

        assert_eq!(
            load_cached_incentives(&dir, 304, 1_500, 900),
            Some(vec![prog])
        );
        assert_eq!(load_cached_incentives(&dir, 304, 2_000, 900), None);
        assert_eq!(load_cached_incentives(&dir, 305, 1_100, 900), None);
        assert_eq!(load_cached_incentives(&dir, 304, 1_000, 0), None);

        let _ = fs::remove_dir_all(&dir);
    }
}
