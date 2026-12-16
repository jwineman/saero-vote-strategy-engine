//! Lightweight Base JSON-RPC batch client for Cloudflare Workers using `worker::Fetch`
//! and shared pure-Rust ABI codecs from `aero_autovoter_core::abi`.

use aero_autovoter_core::abi::{
    LEAF_VOTER, LiveNftState, NftCustody, PORTFOLIO_MANAGER, SAERO_VE, V3GaugeEntry,
    decode_abi_address, decode_abi_address_array, pad_addr, pad_u256, parse_u256_f64,
    parse_u256_u64, selector,
};
use aero_autovoter_core::types::{Address, PoolId};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use worker::{Env, Fetch, Headers, Method, Request, RequestInit};

const DEFAULT_BASE_RPC: &str = "https://mainnet.base.org";
const FALLBACK_DRPC: &str = "https://base.drpc.org";
const MAX_RPC_RESPONSE_BYTES: usize = 2 * 1024 * 1024; // 2 MiB cap on upstream RPC responses

pub struct WorkerRpcPool {
    urls: Vec<String>,
}

impl WorkerRpcPool {
    pub fn from_env(env: &Env) -> Self {
        let mut urls = Vec::new();
        let rpc_url = read_env_str(env, "BASE_RPC_URL");
        let alchemy_key = read_env_str(env, "ALCHEMY_API_KEY");

        if let Some(url) = rpc_url {
            urls.push(url);
        } else if let Some(key) = alchemy_key {
            urls.push(format!("https://base-mainnet.g.alchemy.com/v2/{key}"));
        }

        for fallback in [DEFAULT_BASE_RPC, FALLBACK_DRPC] {
            if !urls.iter().any(|u| u == fallback) {
                urls.push(fallback.to_string());
            }
        }
        Self { urls }
    }

    async fn post_json(&self, url: &str, payload: &Value) -> Result<Value, String> {
        let body = serde_json::to_string(payload).map_err(|e| e.to_string())?;
        let headers = Headers::new();
        let _ = headers.set("Content-Type", "application/json");
        let _ = headers.set("Accept", "application/json");

        let mut init = RequestInit::new();
        init.with_method(Method::Post)
            .with_headers(headers)
            .with_body(Some(body.into()));

        let req = Request::new_with_init(url, &init)
            .map_err(|_| "failed to construct upstream RPC request".to_string())?;
        let mut resp = Fetch::Request(req)
            .send()
            .await
            .map_err(|_| "upstream RPC fetch failed".to_string())?;
        if resp.status_code() >= 400 {
            return Err(format!("upstream RPC HTTP {}", resp.status_code()));
        }
        if let Ok(Some(cl)) = resp.headers().get("content-length")
            && let Ok(len) = cl.trim().parse::<usize>()
            && len > MAX_RPC_RESPONSE_BYTES
        {
            return Err("upstream RPC response exceeded size limit".to_string());
        }
        let mut stream = resp
            .stream()
            .map_err(|_| "failed to read upstream RPC stream".to_string())?;
        let mut bytes = Vec::with_capacity(4096);
        while let Some(chunk_res) = stream.next().await {
            let chunk = chunk_res.map_err(|_| "upstream RPC stream error".to_string())?;
            if bytes.len().saturating_add(chunk.len()) > MAX_RPC_RESPONSE_BYTES {
                return Err("upstream RPC response exceeded size limit".to_string());
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice::<Value>(&bytes)
            .map_err(|_| "invalid JSON from upstream RPC".to_string())
    }

    pub async fn rpc_single(&self, method: &str, params: Value) -> Result<Value, String> {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        });
        let mut last_err = format!("RPC pool exhausted: method {method} failed");
        // Primary-first: always try urls[0] (Alchemy/BASE_RPC_URL) before public fallbacks.
        for url in &self.urls {
            match self.post_json(url, &payload).await {
                Ok(val) if val.get("result").is_some() => return Ok(val),
                Ok(val) => {
                    if let Some(err) = val.get("error") {
                        last_err = format!("RPC error on {method}: {err}");
                    }
                }
                Err(e) => {
                    last_err = e;
                }
            }
        }
        Err(last_err)
    }

    pub async fn eth_call_batch<S: AsRef<str>>(
        &self,
        calls: &[(S, String)],
        block_tag: &str,
    ) -> Result<Vec<Option<String>>, String> {
        // Use 40-call JSON-RPC batches on dedicated RPCs (Alchemy/BASE_RPC_URL) so large
        // multi-NFT wallets stay well under both Alchemy batch limits and Cloudflare's 50-subrequest cap.
        let has_dedicated_rpc = self
            .urls
            .first()
            .is_some_and(|u| u != DEFAULT_BASE_RPC && u != FALLBACK_DRPC);
        let chunk_size = if has_dedicated_rpc { 40 } else { 20 };
        let mut out = vec![None; calls.len()];

        for (start, chunk) in calls.chunks(chunk_size).enumerate() {
            let base_id = start * chunk_size;
            let mut pending: Vec<usize> = (0..chunk.len()).collect();

            // Try primary URL first, then fallbacks only if calls remain pending.
            for attempt in 0..self.urls.len().max(2) {
                if pending.is_empty() {
                    break;
                }
                let url = &self.urls[attempt % self.urls.len()];
                let payload: Value = Value::Array(
                    pending
                        .iter()
                        .map(|&idx| {
                            json!({
                                "jsonrpc": "2.0",
                                "id": base_id + idx,
                                "method": "eth_call",
                                "params": [{"to": chunk[idx].0.as_ref(), "data": chunk[idx].1}, block_tag],
                            })
                        })
                        .collect(),
                );

                let mut next_pending = Vec::new();
                match self.post_json(url, &payload).await {
                    Ok(Value::Array(items)) => {
                        let mut by_id: HashMap<usize, Value> = HashMap::new();
                        for item in items {
                            if let Some(id) = item.get("id").and_then(Value::as_u64) {
                                by_id.insert(id as usize, item);
                            }
                        }
                        for idx in pending {
                            match by_id.get(&(base_id + idx)) {
                                Some(it) if it.get("result").and_then(Value::as_str).is_some() => {
                                    out[base_id + idx] = it
                                        .get("result")
                                        .and_then(Value::as_str)
                                        .map(str::to_string);
                                }
                                Some(it)
                                    if it.get("error").is_some() && !is_retryable_rpc_error(it) =>
                                {
                                    // Deterministic EVM call error / revert (e.g. unimplemented selector): do not retry.
                                    out[base_id + idx] = None;
                                }
                                _ => next_pending.push(idx),
                            }
                        }
                    }
                    _ => next_pending = pending,
                }
                pending = next_pending;
            }
            if !pending.is_empty() {
                return Err(format!(
                    "upstream RPC batch failed ({} of {} calls unresolved)",
                    pending.len(),
                    chunk.len()
                ));
            }
        }
        Ok(out)
    }
}

fn is_retryable_rpc_error(item: &Value) -> bool {
    let Some(err) = item.get("error") else {
        return false;
    };
    if let Some(code) = err.get("code").and_then(Value::as_i64)
        && matches!(code, 429 | -32005 | -32097 | -32098 | -32016)
    {
        return true;
    }
    err.get("message")
        .and_then(Value::as_str)
        .is_some_and(|msg| {
            let lower = msg.to_ascii_lowercase();
            lower.contains("rate")
                || lower.contains("too many")
                || lower.contains("limit")
                || lower.contains("timeout")
                || lower.contains("capacity")
                || lower.contains("compute unit")
                || lower.contains("overload")
                || lower.contains("busy")
                || lower.contains("temporarily")
        })
}

fn read_env_str(env: &Env, key: &str) -> Option<String> {
    env.secret(key)
        .ok()
        .map(|s| s.to_string())
        .or_else(|| env.var(key).ok().map(|v| v.to_string()))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Fetches a single `sAERO` NFT's live voting power, cooldown state, and current allocations.
pub async fn fetch_live_nft_state(
    rpc: &WorkerRpcPool,
    gauges: &[V3GaugeEntry],
    token_id: u64,
    now_u64: u64,
) -> Result<LiveNftState, String> {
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
        custody: NftCustody::Wallet,
        holder_address: None,
        voting_power_aero,
        total_allocated_aero,
        last_allocated_ts,
        cooldown_secs,
        cooldown_unlock_ts,
        is_unlocked_now,
        current_allocations,
    })
}

/// Discovers all `sAERO` NFTs associated with `wallet` (direct wallet + 40acres escrow).
pub async fn discover_wallet_saero_nfts(
    rpc: &WorkerRpcPool,
    gauges: &[V3GaugeEntry],
    wallet: &Address,
    now_u64: u64,
) -> Result<Vec<LiveNftState>, String> {
    let sel_factories = selector("getAllFactories()");
    let fac_res = rpc
        .rpc_single(
            "eth_call",
            json!([{"to": PORTFOLIO_MANAGER, "data": sel_factories}, "latest"]),
        )
        .await?;
    let factories = decode_abi_address_array(fac_res.get("result").and_then(Value::as_str));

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

    struct ParsedNftMeta {
        tid: u64,
        custody: NftCustody,
        holder: Address,
        bal_nft_aero: f64,
        last_allocated_ts: Option<u64>,
        cooldown_unlock_ts: Option<u64>,
    }

    let mut parsed_meta: Vec<ParsedNftMeta> = Vec::with_capacity(discovered.len());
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
        parsed_meta.push(ParsedNftMeta {
            tid,
            custody,
            holder,
            bal_nft_aero,
            last_allocated_ts,
            cooldown_unlock_ts,
        });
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
    for (meta, current_allocations) in parsed_meta.into_iter().zip(per_nft_allocs) {
        let total_allocated_aero: f64 = current_allocations.values().sum();
        let voting_power_aero = if meta.bal_nft_aero > 0.0 {
            meta.bal_nft_aero
        } else {
            total_allocated_aero
        };
        let is_unlocked_now = meta
            .cooldown_unlock_ts
            .is_none_or(|unlock| now_u64 >= unlock);
        out.push(LiveNftState {
            token_id: meta.tid,
            custody: meta.custody,
            holder_address: Some(meta.holder),
            voting_power_aero,
            total_allocated_aero,
            last_allocated_ts: meta.last_allocated_ts,
            cooldown_secs,
            cooldown_unlock_ts: meta.cooldown_unlock_ts,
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
    rpc: &WorkerRpcPool,
    gauges: &[V3GaugeEntry],
) -> Result<HashMap<PoolId, f64>, String> {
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
