pub use aero_autovoter_core::abi::{
    MULTICALL3, decode_abi_address, decode_abi_address_array, decode_abi_string,
    decode_multicall3_aggregate3, encode_multicall3_aggregate3, pad_addr, pad_u256, parse_u256_f64,
    parse_u256_u64, selector,
};
use aero_autovoter_core::types::Address;
use reqwest::Client;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, Semaphore};
use tokio::task::JoinSet;
use tokio::time::sleep;

pub const DEFAULT_BASE_RPC: &str = "https://mainnet.base.org";
pub const FALLBACK_DRPC: &str = "https://base.drpc.org";
const DEFAULT_BATCH_SIZE: usize = 20;
const DRPC_FREE_MAX_BATCH: usize = 3;
/// Number of sub-calls packed into one `Multicall3.aggregate3` request.
/// Turns `100` RPC sub-requests into `1` HTTP request across Alchemy, Base public RPC, and dRPC.
const MULTICALL3_CHUNK_SIZE: usize = 100;

fn endpoint_max_batch(url: &str) -> usize {
    if url.contains("drpc.org") {
        DRPC_FREE_MAX_BATCH
    } else {
        DEFAULT_BATCH_SIZE
    }
}

#[derive(Debug)]
pub enum RpcError {
    Http(reqwest::Error),
    Exhausted(String),
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http(e) => write!(f, "HTTP error: {e}"),
            Self::Exhausted(msg) => write!(f, "RPC pool exhausted: {msg}"),
        }
    }
}

impl std::error::Error for RpcError {}

impl From<reqwest::Error> for RpcError {
    fn from(value: reqwest::Error) -> Self {
        Self::Http(value)
    }
}

fn read_dotenv_value(key: &str) -> Option<String> {
    let raw = std::fs::read_to_string(".env").ok()?;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=')
            && k.trim() == key
        {
            let val = v.trim().trim_matches('"').trim_matches('\'');
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

/// Resolves a deduplicated list of archive-capable Base RPC endpoints.
#[must_use]
pub fn resolve_rpc_pool() -> Vec<String> {
    let mut urls = Vec::new();
    let primary = std::env::var("BASE_RPC_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("ALCHEMY_API_KEY")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(|k| format!("https://base-mainnet.g.alchemy.com/v2/{}", k.trim()))
        })
        .or_else(|| read_dotenv_value("BASE_RPC_URL"))
        .or_else(|| {
            read_dotenv_value("ALCHEMY_API_KEY")
                .map(|k| format!("https://base-mainnet.g.alchemy.com/v2/{k}"))
        })
        .unwrap_or_else(|| DEFAULT_BASE_RPC.to_string());

    for candidate in [
        primary,
        DEFAULT_BASE_RPC.to_string(),
        FALLBACK_DRPC.to_string(),
    ] {
        if !urls.contains(&candidate) {
            urls.push(candidate);
        }
    }
    urls
}

/// Round-robin multi-RPC client packing calls into `Multicall3.aggregate3` across all endpoints
/// (one in-flight request per endpoint with per-endpoint `429` cooldown and JSON-RPC batch fallback).
#[derive(Clone)]
pub struct RpcPool {
    http: Client,
    urls: Arc<Vec<String>>,
    rr_idx: Arc<AtomicUsize>,
    cooldown_until: Arc<Mutex<Vec<Option<Instant>>>>,
}

impl RpcPool {
    pub fn new(urls: Vec<String>) -> Result<Self, RpcError> {
        let http = Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent("aero-autovoter/0.2")
            .build()?;
        let urls = if urls.is_empty() {
            vec![DEFAULT_BASE_RPC.to_string()]
        } else {
            urls
        };
        let n = urls.len();
        Ok(Self {
            http,
            urls: Arc::new(urls),
            rr_idx: Arc::new(AtomicUsize::new(0)),
            cooldown_until: Arc::new(Mutex::new(vec![None; n])),
        })
    }

    #[must_use]
    pub fn endpoint_count(&self) -> usize {
        self.urls.len()
    }

    /// Selects the next round-robin endpoint capable of handling `batch_len` calls
    /// (skipping free-tier `drpc.org` when `batch_len > 3` to avoid HTTP 400 code 31 retries).
    #[cfg_attr(not(test), allow(dead_code))]
    fn next_batch_url(&self, batch_len: usize) -> &str {
        let n = self.urls.len();
        let start = self.rr_idx.fetch_add(1, Ordering::Relaxed);
        for offset in 0..n {
            let candidate = &self.urls[(start + offset) % n];
            if endpoint_max_batch(candidate) >= batch_len {
                return candidate;
            }
        }
        &self.urls[start % n]
    }

    async fn pick_endpoint(&self, min_batch: usize) -> (usize, String) {
        let n = self.urls.len();
        let start = self.rr_idx.fetch_add(1, Ordering::Relaxed);
        let now = Instant::now();
        let cds = self.cooldown_until.lock().await;
        // Prefer a healthy (not cooled-down) endpoint supporting `min_batch`.
        for offset in 0..n {
            let idx = (start + offset) % n;
            let ready = cds[idx].is_none_or(|until| until <= now);
            if ready && endpoint_max_batch(&self.urls[idx]) >= min_batch {
                return (idx, self.urls[idx].clone());
            }
        }
        // Otherwise pick the endpoint whose cooldown expires earliest.
        let best_idx = (0..n)
            .filter(|&i| endpoint_max_batch(&self.urls[i]) >= min_batch)
            .min_by_key(|&i| cds[i].unwrap_or(now))
            .unwrap_or(start % n);
        (best_idx, self.urls[best_idx].clone())
    }

    async fn mark_cooldown(&self, idx: usize, dur: Duration) {
        let mut cds = self.cooldown_until.lock().await;
        if let Some(slot) = cds.get_mut(idx) {
            *slot = Some(Instant::now() + dur);
        }
    }

    pub async fn rpc_single(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        });
        for attempt in 0..6 {
            let (ep_idx, url) = self.pick_endpoint(1).await;
            match self.http.post(&url).json(&payload).send().await {
                Ok(resp) if resp.status().as_u16() == 429 => {
                    self.mark_cooldown(ep_idx, Duration::from_secs(2 * (attempt as u64 + 1)))
                        .await;
                }
                Ok(resp) => {
                    if let Ok(val) = resp.json::<Value>().await {
                        if val.get("result").is_some() {
                            return Ok(val);
                        }
                        if val
                            .get("error")
                            .and_then(|e| e.get("code"))
                            .and_then(Value::as_i64)
                            == Some(-32007)
                        {
                            self.mark_cooldown(
                                ep_idx,
                                Duration::from_secs(2 * (attempt as u64 + 1)),
                            )
                            .await;
                        }
                    }
                }
                Err(_) => {}
            }
            sleep(Duration::from_millis(300 * (attempt as u64 + 1))).await;
        }
        Err(RpcError::Exhausted(format!("method {method} failed")))
    }

    async fn execute_multicall_chunk(
        &self,
        calls: &[(String, String)],
        block_tag: &str,
    ) -> Option<Vec<Option<String>>> {
        let calldata = encode_multicall3_aggregate3(calls);
        let payload = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "eth_call",
            "params": [{"to": MULTICALL3, "data": calldata}, block_tag],
        });
        for attempt in 0..4 {
            let (ep_idx, url) = self.pick_endpoint(1).await;
            match self.http.post(&url).json(&payload).send().await {
                Ok(resp) if resp.status().as_u16() == 429 => {
                    self.mark_cooldown(ep_idx, Duration::from_secs(2 * (attempt as u64 + 1)))
                        .await;
                }
                Ok(resp) => {
                    if let Ok(val) = resp.json::<Value>().await {
                        if let Some(hex) = val.get("result").and_then(Value::as_str)
                            && let Some(decoded) =
                                decode_multicall3_aggregate3(Some(hex), calls.len())
                        {
                            return Some(decoded);
                        }
                        let err_code = val
                            .get("error")
                            .and_then(|e| e.get("code"))
                            .and_then(Value::as_i64);
                        if err_code == Some(-32007) || err_code == Some(429) {
                            self.mark_cooldown(
                                ep_idx,
                                Duration::from_secs(2 * (attempt as u64 + 1)),
                            )
                            .await;
                        } else if err_code == Some(3) {
                            // Contract missing/reverted on this block: let plain fallback handle it.
                            return None;
                        }
                    }
                }
                Err(_) => {}
            }
            sleep(Duration::from_millis(250 * (attempt as u64 + 1))).await;
        }
        None
    }

    async fn execute_plain_batch(
        &self,
        base_id: usize,
        calls: &[(String, String)],
        block_tag: &str,
    ) -> Vec<Option<String>> {
        let mut out = vec![None; calls.len()];
        let max_sub = self
            .urls
            .iter()
            .map(|u| endpoint_max_batch(u))
            .max()
            .unwrap_or(DEFAULT_BATCH_SIZE)
            .min(DEFAULT_BATCH_SIZE)
            .max(1);

        for (sub_off, sub) in calls.chunks(max_sub).enumerate() {
            let sub_base = base_id + sub_off * max_sub;
            let mut pending: Vec<usize> = (0..sub.len()).collect();
            for attempt in 0..6 {
                if pending.is_empty() {
                    break;
                }
                let (ep_idx, url) = self.pick_endpoint(pending.len()).await;
                let payload: Vec<Value> = pending
                    .iter()
                    .map(|&idx| {
                        json!({
                            "jsonrpc": "2.0",
                            "id": sub_base + idx,
                            "method": "eth_call",
                            "params": [{"to": sub[idx].0, "data": sub[idx].1}, block_tag],
                        })
                    })
                    .collect();

                let mut next_pending = Vec::new();
                match self.http.post(&url).json(&payload).send().await {
                    Ok(resp) if resp.status().as_u16() == 429 => {
                        self.mark_cooldown(ep_idx, Duration::from_secs(2 * (attempt as u64 + 1)))
                            .await;
                        next_pending = pending;
                    }
                    Ok(resp) => match resp.json::<Value>().await {
                        Ok(Value::Array(items)) => {
                            let mut by_id: HashMap<usize, Value> = HashMap::new();
                            for item in items {
                                if let Some(id) = item.get("id").and_then(Value::as_u64) {
                                    by_id.insert(id as usize, item);
                                }
                            }
                            for idx in pending {
                                match by_id.get(&(sub_base + idx)) {
                                    Some(it)
                                        if it.get("result").and_then(Value::as_str).is_some() =>
                                    {
                                        out[sub_off * max_sub + idx] = it
                                            .get("result")
                                            .and_then(Value::as_str)
                                            .map(str::to_string);
                                    }
                                    Some(it)
                                        if it
                                            .get("error")
                                            .and_then(|e| e.get("code"))
                                            .and_then(Value::as_i64)
                                            == Some(3) =>
                                    {
                                        out[sub_off * max_sub + idx] = None;
                                    }
                                    Some(it)
                                        if it
                                            .get("error")
                                            .and_then(|e| e.get("code"))
                                            .and_then(Value::as_i64)
                                            == Some(-32007) =>
                                    {
                                        self.mark_cooldown(
                                            ep_idx,
                                            Duration::from_secs(2 * (attempt as u64 + 1)),
                                        )
                                        .await;
                                        next_pending.push(idx);
                                    }
                                    _ => next_pending.push(idx),
                                }
                            }
                        }
                        _ => next_pending = pending,
                    },
                    Err(_) => next_pending = pending,
                }
                pending = next_pending;
                if !pending.is_empty() {
                    sleep(Duration::from_millis(300 * (attempt as u64 + 1))).await;
                }
            }
        }
        out
    }

    /// Executes batched `eth_call`s at an explicit historical `block_tag` (`0x...`),
    /// packing up to 100 calls per `Multicall3.aggregate3` request across all endpoints
    /// (at most 1 concurrent request per endpoint) while preserving exact input ordering.
    pub async fn eth_call_batch<S: AsRef<str>>(
        &self,
        calls: &[(S, String)],
        block_tag: &str,
    ) -> Result<Vec<Option<String>>, RpcError> {
        if calls.is_empty() {
            return Ok(Vec::new());
        }
        let concurrency = self.urls.len().max(1);
        let sem = Arc::new(Semaphore::new(concurrency));
        let mut join_set = JoinSet::new();

        for (start, chunk) in calls.chunks(MULTICALL3_CHUNK_SIZE).enumerate() {
            let base_id = start * MULTICALL3_CHUNK_SIZE;
            let owned_chunk: Vec<(String, String)> = chunk
                .iter()
                .map(|(to, data)| (to.as_ref().to_string(), data.clone()))
                .collect();
            let pool = self.clone();
            let tag = block_tag.to_string();
            let sem_clone = Arc::clone(&sem);

            join_set.spawn(async move {
                let _permit = sem_clone
                    .acquire_owned()
                    .await
                    .map_err(|_| RpcError::Exhausted("semaphore closed".to_string()))?;
                let chunk_out = match pool.execute_multicall_chunk(&owned_chunk, &tag).await {
                    Some(res) => res,
                    None => pool.execute_plain_batch(base_id, &owned_chunk, &tag).await,
                };
                Ok::<(usize, Vec<Option<String>>), RpcError>((base_id, chunk_out))
            });
        }

        let mut out = vec![None; calls.len()];
        while let Some(res) = join_set.join_next().await {
            let (base_id, chunk_out) =
                res.map_err(|e| RpcError::Exhausted(format!("batch task failed: {e}")))??;
            for (idx, val) in chunk_out.into_iter().enumerate() {
                out[base_id + idx] = val;
            }
        }
        Ok(out)
    }

    /// Binary-searches Base blocks to find `(block_number, block_timestamp)` closest
    /// to `target_ts` (guaranteeing exact archive block alignment).
    pub async fn find_block_at_timestamp(
        &self,
        target_ts: i64,
        lo_hint: u64,
    ) -> Result<(u64, i64), RpcError> {
        let latest_hex = self
            .rpc_single("eth_blockNumber", json!([]))
            .await?
            .get("result")
            .and_then(Value::as_str)
            .map(str::to_string);
        let mut hi = parse_u256_u64(latest_hex.as_deref());
        let mut lo = lo_hint.min(hi);
        let mut best = (lo, 0_i64);

        while lo <= hi {
            let mid = lo + (hi - lo) / 2;
            let tag = format!("0x{mid:x}");
            let res = self
                .rpc_single("eth_getBlockByNumber", json!([tag, false]))
                .await?;
            let ts = parse_u256_u64(
                res.get("result")
                    .and_then(|b| b.get("timestamp"))
                    .and_then(Value::as_str),
            ) as i64;
            if ts <= target_ts {
                best = (mid, ts);
                lo = mid + 1;
            } else if mid == 0 {
                break;
            } else {
                hi = mid - 1;
            }
        }
        Ok(best)
    }

    /// Fetches historical DeFiLlama USD prices for Base token addresses at `ts`,
    /// retrying transient HTTP/rate-limit errors per chunk.
    pub async fn fetch_llama_prices(&self, ts: i64, tokens: &[Address]) -> HashMap<Address, f64> {
        let mut out = HashMap::new();
        for chunk in tokens.chunks(30) {
            let query: String = chunk
                .iter()
                .map(|t| format!("base:{}", t.as_str()))
                .collect::<Vec<_>>()
                .join(",");
            let url = format!("https://coins.llama.fi/prices/historical/{ts}/{query}");
            for attempt in 0..4 {
                if let Ok(resp) = self.http.get(&url).send().await
                    && resp.status().is_success()
                    && let Ok(val) = resp.json::<Value>().await
                    && let Some(coins) = val.get("coins").and_then(Value::as_object)
                {
                    for (k, v) in coins {
                        if let Some(addr_str) = k.strip_prefix("base:")
                            && let Ok(addr) = Address::parse(addr_str)
                            && let Some(px) = v.get("price").and_then(Value::as_f64)
                            && px.is_finite()
                            && px > 0.0
                        {
                            out.insert(addr, px);
                        }
                    }
                    break;
                }
                sleep(Duration::from_millis(500 * (attempt as u64 + 1))).await;
            }
            sleep(Duration::from_millis(150)).await;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selectors_and_abi_decoders_match_solidity_specs() {
        assert_eq!(selector("gauges(address)"), "0xb9a09fd5");
        assert_eq!(selector("weights(address)"), "0xa7cac846");
        assert_eq!(selector("balanceOfNFT(uint256)"), "0xe7e242d4");
        assert_eq!(selector("allocatedGauges(uint256)"), "0xd596efe1");

        let addr = Address::parse("0x16613524e02ad97edfef371bc883f2f5d6c480a5").unwrap();
        let arr = format!("0x{:064x}{:064x}{}", 32, 1, pad_addr(&addr));
        assert_eq!(decode_abi_address_array(Some(&arr)), vec![addr]);

        let aero = format!("0x{:064x}{:064x}{:0<64}", 32, 4, "4145524f");
        assert_eq!(decode_abi_string(Some(&aero)).as_deref(), Some("AERO"));
    }

    #[test]
    fn batch_url_selection_skips_drpc_for_large_batches() {
        let pool = RpcPool::new(vec![
            "https://base-mainnet.g.alchemy.com/v2/test".to_string(),
            DEFAULT_BASE_RPC.to_string(),
            FALLBACK_DRPC.to_string(),
        ])
        .unwrap();

        for _ in 0..10 {
            let url = pool.next_batch_url(20);
            assert!(
                !url.contains("drpc.org"),
                "must never send 20-call batch to free drpc.org, got {url}"
            );
        }

        let small_seen: Vec<&str> = (0..6).map(|_| pool.next_batch_url(3)).collect();
        assert!(
            small_seen.iter().any(|u| u.contains("drpc.org")),
            "small batches (<=3) may still round-robin through drpc.org: {small_seen:?}"
        );
    }
}
