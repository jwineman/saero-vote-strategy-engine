//! 2-tier caching over Cloudflare KV (`WINGMAN_DATA`) + in-isolate `thread_local!`
//! memory cache so the ~4 MB compacted history snapshot is parsed once per isolate.

use aero_autovoter_core::abi::{LiveNftState, V3GaugeEntry};
use aero_autovoter_core::ports::CompactedHistory;
use aero_autovoter_core::types::{Address, PoolId};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use worker::Env;

pub const KV_BINDING: &str = "WINGMAN_DATA";
pub const SNAPSHOT_KV_KEY: &str = "snapshot:compacted_v1";
pub const GAUGES_KV_KEY: &str = "registry:v3_gauges";
pub const LIVE_VOTES_KV_KEY: &str = "live_votes:v3";

const SNAPSHOT_MEM_TTL_SECS: u64 = 300; // 5 minutes
const GAUGES_MEM_TTL_SECS: u64 = 900; // 15 minutes
const LIVE_VOTES_TTL_SECS: u64 = 300; // 5 minutes
const NFT_CACHE_TTL_SECS: u64 = 300; // 5 minutes
const DEFAULT_WALLET_CACHE_TTL_SECS: u64 = 3 * 24 * 3_600; // 72 hours
pub const REFRESH_MIN_COOLDOWN_SECS: u64 = 60;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WalletNftsResponse {
    pub wallet: Address,
    pub as_of_ts: u64,
    #[serde(default)]
    pub cached: bool,
    pub nfts: Vec<LiveNftState>,
    pub pool_symbols: BTreeMap<PoolId, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedLiveVotes {
    as_of_ts: u64,
    votes: HashMap<PoolId, f64>,
}

struct MemEntry<T> {
    fetched_at: u64,
    value: Rc<T>,
}

thread_local! {
    static SNAPSHOT_MEM: RefCell<Option<MemEntry<CompactedHistory>>> = const { RefCell::new(None) };
    static GAUGES_MEM: RefCell<Option<MemEntry<Vec<V3GaugeEntry>>>> = const { RefCell::new(None) };
    static LIVE_VOTES_MEM: RefCell<Option<MemEntry<HashMap<PoolId, f64>>>> = const { RefCell::new(None) };
}

pub fn wallet_cache_ttl_secs(env: &Env) -> u64 {
    env.var("WALLET_CACHE_TTL_SECS")
        .ok()
        .and_then(|v| v.to_string().trim().parse::<u64>().ok())
        .filter(|&v| v >= 60)
        .unwrap_or(DEFAULT_WALLET_CACHE_TTL_SECS)
}

pub async fn load_raw_snapshot_bytes(env: &Env) -> Result<Vec<u8>, String> {
    let kv = env
        .kv(KV_BINDING)
        .map_err(|e| format!("KV binding {KV_BINDING} missing: {e}"))?;
    kv.get(SNAPSHOT_KV_KEY)
        .bytes()
        .await
        .map_err(|e| format!("KV read failed for {SNAPSHOT_KV_KEY}: {e}"))?
        .ok_or_else(|| {
            format!(
                "Snapshot key '{SNAPSHOT_KV_KEY}' not found in KV. Run `npm run seed:cf -- --local` (or `--remote`)."
            )
        })
}

pub async fn load_compacted_history(
    env: &Env,
    now_u64: u64,
) -> Result<Rc<CompactedHistory>, String> {
    if let Some(hit) = SNAPSHOT_MEM.with(|cell| {
        let guard = cell.borrow();
        guard
            .as_ref()
            .filter(|e| now_u64.saturating_sub(e.fetched_at) < SNAPSHOT_MEM_TTL_SECS)
            .map(|e| Rc::clone(&e.value))
    }) {
        return Ok(hit);
    }

    let kv = env
        .kv(KV_BINDING)
        .map_err(|e| format!("KV binding {KV_BINDING} missing: {e}"))?;
    let raw = kv
        .get(SNAPSHOT_KV_KEY)
        .text()
        .await
        .map_err(|e| format!("KV read failed for {SNAPSHOT_KV_KEY}: {e}"))?
        .ok_or_else(|| {
            format!(
                "Snapshot key '{SNAPSHOT_KV_KEY}' not found in KV. Run `npm run seed:cf -- --local` (or `--remote`)."
            )
        })?;

    let history: CompactedHistory = serde_json::from_str(&raw)
        .map_err(|e| format!("Failed to deserialize {SNAPSHOT_KV_KEY}: {e}"))?;
    let rc = Rc::new(history);
    SNAPSHOT_MEM.with(|cell| {
        *cell.borrow_mut() = Some(MemEntry {
            fetched_at: now_u64,
            value: Rc::clone(&rc),
        });
    });
    Ok(rc)
}

pub async fn load_v3_gauges(env: &Env, now_u64: u64) -> Result<Rc<Vec<V3GaugeEntry>>, String> {
    if let Some(hit) = GAUGES_MEM.with(|cell| {
        let guard = cell.borrow();
        guard
            .as_ref()
            .filter(|e| now_u64.saturating_sub(e.fetched_at) < GAUGES_MEM_TTL_SECS)
            .map(|e| Rc::clone(&e.value))
    }) {
        return Ok(hit);
    }

    let kv = env
        .kv(KV_BINDING)
        .map_err(|e| format!("KV binding {KV_BINDING} missing: {e}"))?;
    let Some(raw) = kv
        .get(GAUGES_KV_KEY)
        .text()
        .await
        .map_err(|e| format!("KV read failed for {GAUGES_KV_KEY}: {e}"))?
    else {
        return Ok(Rc::new(Vec::new()));
    };

    let gauges: Vec<V3GaugeEntry> = serde_json::from_str(&raw)
        .map_err(|e| format!("Failed to deserialize {GAUGES_KV_KEY}: {e}"))?;
    let rc = Rc::new(gauges);
    GAUGES_MEM.with(|cell| {
        *cell.borrow_mut() = Some(MemEntry {
            fetched_at: now_u64,
            value: Rc::clone(&rc),
        });
    });
    Ok(rc)
}

pub async fn get_cached_wallet(
    env: &Env,
    wallet: &Address,
    now_u64: u64,
    ttl_secs: u64,
) -> Option<WalletNftsResponse> {
    let kv = env.kv(KV_BINDING).ok()?;
    let key = format!("wallet:{}", wallet.as_str());
    let raw = kv.get(&key).text().await.ok()??;
    let mut parsed: WalletNftsResponse = serde_json::from_str(&raw).ok()?;
    if now_u64.saturating_sub(parsed.as_of_ts) < ttl_secs {
        parsed.cached = true;
        Some(parsed)
    } else {
        None
    }
}

pub async fn put_cached_wallet(env: &Env, resp: &WalletNftsResponse, ttl_secs: u64) {
    let Ok(kv) = env.kv(KV_BINDING) else {
        return;
    };
    let Ok(json) = serde_json::to_string(resp) else {
        return;
    };
    let key = format!("wallet:{}", resp.wallet.as_str());
    if let Ok(builder) = kv.put(&key, json) {
        let _ = builder.expiration_ttl(ttl_secs.max(60)).execute().await;
    }
}

pub async fn get_cached_live_votes(env: &Env, now_u64: u64) -> Option<Rc<HashMap<PoolId, f64>>> {
    if let Some(hit) = LIVE_VOTES_MEM.with(|cell| {
        let guard = cell.borrow();
        guard
            .as_ref()
            .filter(|e| now_u64.saturating_sub(e.fetched_at) < LIVE_VOTES_TTL_SECS)
            .map(|e| Rc::clone(&e.value))
    }) {
        return Some(hit);
    }

    let kv = env.kv(KV_BINDING).ok()?;
    let raw = kv.get(LIVE_VOTES_KV_KEY).text().await.ok()??;
    let parsed: CachedLiveVotes = serde_json::from_str(&raw).ok()?;
    if now_u64.saturating_sub(parsed.as_of_ts) < LIVE_VOTES_TTL_SECS {
        let rc = Rc::new(parsed.votes);
        LIVE_VOTES_MEM.with(|cell| {
            *cell.borrow_mut() = Some(MemEntry {
                fetched_at: parsed.as_of_ts,
                value: Rc::clone(&rc),
            });
        });
        Some(rc)
    } else {
        None
    }
}

pub fn cache_live_votes_in_memory(
    now_u64: u64,
    votes: HashMap<PoolId, f64>,
) -> Rc<HashMap<PoolId, f64>> {
    let rc = Rc::new(votes);
    LIVE_VOTES_MEM.with(|cell| {
        *cell.borrow_mut() = Some(MemEntry {
            fetched_at: now_u64,
            value: Rc::clone(&rc),
        });
    });
    rc
}

pub async fn write_live_votes_to_kv(env: &Env, now_u64: u64, votes: HashMap<PoolId, f64>) {
    let payload = CachedLiveVotes {
        as_of_ts: now_u64,
        votes,
    };
    if let (Ok(kv), Ok(json)) = (env.kv(KV_BINDING), serde_json::to_string(&payload))
        && let Ok(builder) = kv.put(LIVE_VOTES_KV_KEY, json)
    {
        let _ = builder.expiration_ttl(LIVE_VOTES_TTL_SECS).execute().await;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedNft {
    as_of_ts: u64,
    nft: LiveNftState,
}

pub async fn get_cached_nft(env: &Env, token_id: u64, now_u64: u64) -> Option<LiveNftState> {
    let kv = env.kv(KV_BINDING).ok()?;
    let key = format!("nft:{token_id}");
    let raw = kv.get(&key).text().await.ok()??;
    let parsed: CachedNft = serde_json::from_str(&raw).ok()?;
    if now_u64.saturating_sub(parsed.as_of_ts) < NFT_CACHE_TTL_SECS {
        Some(parsed.nft)
    } else {
        None
    }
}

pub async fn put_cached_nft(env: &Env, now_u64: u64, nft: &LiveNftState) {
    let Ok(kv) = env.kv(KV_BINDING) else {
        return;
    };
    let payload = CachedNft {
        as_of_ts: now_u64,
        nft: nft.clone(),
    };
    let Ok(json) = serde_json::to_string(&payload) else {
        return;
    };
    let key = format!("nft:{}", nft.token_id);
    if let Ok(builder) = kv.put(&key, json) {
        let _ = builder.expiration_ttl(NFT_CACHE_TTL_SECS).execute().await;
    }
}
