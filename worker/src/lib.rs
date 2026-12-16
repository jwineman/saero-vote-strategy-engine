//! Cloudflare Workers WASM entrypoint serving Wingman's `/api/*` endpoints
//! with identical JSON/CSV contracts to the native Axum server (`cli/src/server.rs`).

mod cache;
mod rpc;

use crate::cache::{
    REFRESH_MIN_COOLDOWN_SECS, WalletNftsResponse, cache_live_votes_in_memory,
    get_cached_live_votes, get_cached_nft, get_cached_wallet, load_compacted_history,
    load_raw_snapshot_bytes, load_v3_gauges, put_cached_nft, put_cached_wallet,
    wallet_cache_ttl_secs, write_live_votes_to_kv,
};
use crate::rpc::{
    WorkerRpcPool, discover_wallet_saero_nfts, fetch_live_gauge_votes, fetch_live_nft_state,
};
use aero_autovoter_core::calibration::audit_anomalies;
use aero_autovoter_core::engine::{
    BacktestRequest, BacktestResult, CompetitorSpec, CompoundingMode, run_backtest,
};
use aero_autovoter_core::liquidation::LiquidationModel;
use aero_autovoter_core::policy::{
    DEFAULT_STAKE_AERO, PoolMiningRow, StrategySpec, build_mining_rows, build_vote_recommendation,
    default_strategy,
};
use aero_autovoter_core::ports::CompactedHistory;
use aero_autovoter_core::types::{Address, Bps, PoolId};
use aero_autovoter_core::voter::ObservedVoterId;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use worker::{
    Context, Date, Env, Headers, Request, Response, Result, Router, console_error, event,
};

const ASSETS_BINDING: &str = "ASSETS";
const MAX_BODY_BYTES: usize = 64 * 1024; // 64 KiB
const MAX_COMPETITORS: usize = 16;
const MAX_TRANCHES: usize = 14;
const MAX_COOLDOWN_HOURS: u32 = 720;
const MAX_TOP_N: usize = 100;
const MAX_LOOKBACK_DAYS: usize = 365;
const MAX_LOCK_DAYS: usize = 30;

#[derive(Debug, Serialize)]
struct HealthResponse {
    status: &'static str,
    market_days: usize,
    voter_days: usize,
    start_date: Option<String>,
    end_date: Option<String>,
    observed_voters: Vec<ObservedVoterId>,
}

#[derive(Debug, Serialize)]
struct PoolCatalogItem {
    pool_id: PoolId,
    symbol: String,
    tvl_usd: f64,
    total_votes_aero: f64,
}

#[derive(Debug, Serialize)]
struct BacktestApiResponse {
    #[serde(flatten)]
    result: BacktestResult,
    pool_symbols: BTreeMap<PoolId, String>,
}

#[derive(Debug, Deserialize)]
struct RecommendApiRequest {
    token_id: Option<u64>,
    stake_aero: Option<f64>,
    #[serde(default)]
    current_allocations: BTreeMap<PoolId, f64>,
    strategy: Option<StrategySpec>,
    liquidation: Option<LiquidationModel>,
    #[serde(default = "default_true")]
    use_live_votes: bool,
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Serialize)]
struct ErrorBody {
    error: String,
}

fn now_unix_secs() -> u64 {
    Date::now().as_millis() / 1000
}

fn apply_security_headers(headers: &mut Headers) {
    let _ = headers.set("X-Content-Type-Options", "nosniff");
    let _ = headers.set("X-Frame-Options", "DENY");
    let _ = headers.set("Referrer-Policy", "no-referrer");
    let _ = headers.set("Cache-Control", "no-store");
}

fn sanitize_csv_field(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| match c {
            ',' | '\r' | '\n' => ' ',
            '"' => '\'',
            _ => c,
        })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.starts_with(['=', '+', '-', '@', '\t']) {
        format!("'{trimmed}")
    } else {
        trimmed.to_string()
    }
}

fn validate_strategy_bounds(spec: &StrategySpec) -> std::result::Result<(), String> {
    match *spec {
        StrategySpec::TrailingApr { top_n }
        | StrategySpec::PostDilutionYield { top_n }
        | StrategySpec::LowBetaCore { top_n, .. } => {
            if top_n == 0 || top_n > MAX_TOP_N {
                return Err(format!("top_n must be between 1 and {MAX_TOP_N}"));
            }
        }
        StrategySpec::PersistentOrganicFee {
            top_n,
            lookback_days,
            ..
        } => {
            if top_n == 0 || top_n > MAX_TOP_N {
                return Err(format!("top_n must be between 1 and {MAX_TOP_N}"));
            }
            if lookback_days == 0 || lookback_days > MAX_LOOKBACK_DAYS {
                return Err(format!(
                    "lookback_days must be between 1 and {MAX_LOOKBACK_DAYS}"
                ));
            }
        }
        StrategySpec::DefaultStrategy {
            top_n,
            lookback_days,
            lock_days,
            ..
        } => {
            if top_n == 0 || top_n > MAX_TOP_N {
                return Err(format!("top_n must be between 1 and {MAX_TOP_N}"));
            }
            if lookback_days == 0 || lookback_days > MAX_LOOKBACK_DAYS {
                return Err(format!(
                    "lookback_days must be between 1 and {MAX_LOOKBACK_DAYS}"
                ));
            }
            if lock_days == 0 || lock_days > MAX_LOCK_DAYS {
                return Err(format!("lock_days must be between 1 and {MAX_LOCK_DAYS}"));
            }
        }
        StrategySpec::WaterFillPersistent {
            lookback_days,
            lock_days,
            max_pools,
            ..
        } => {
            if lookback_days == 0 || lookback_days > MAX_LOOKBACK_DAYS {
                return Err(format!(
                    "lookback_days must be between 1 and {MAX_LOOKBACK_DAYS}"
                ));
            }
            if lock_days == 0 || lock_days > MAX_LOCK_DAYS {
                return Err(format!("lock_days must be between 1 and {MAX_LOCK_DAYS}"));
            }
            if max_pools == 0 || max_pools > MAX_TOP_N {
                return Err(format!("max_pools must be between 1 and {MAX_TOP_N}"));
            }
        }
    }
    Ok(())
}

fn validate_backtest_bounds(req: &BacktestRequest) -> std::result::Result<(), String> {
    if req.competitors.len() > MAX_COMPETITORS {
        return Err(format!(
            "at most {MAX_COMPETITORS} competitors are allowed per backtest"
        ));
    }
    for comp in &req.competitors {
        if let CompetitorSpec::Simulated {
            tranches,
            cooldown_hours,
            policy,
            ..
        } = comp
        {
            if tranches.get() > MAX_TRANCHES {
                return Err(format!("tranches must be <= {MAX_TRANCHES}"));
            }
            if *cooldown_hours == 0 || *cooldown_hours > MAX_COOLDOWN_HOURS {
                return Err(format!(
                    "cooldown_hours must be between 1 and {MAX_COOLDOWN_HOURS}"
                ));
            }
            validate_strategy_bounds(policy)?;
        }
    }
    Ok(())
}

fn json_ok<T: Serialize>(data: &T) -> Result<Response> {
    let mut resp = Response::from_json(data)?;
    apply_security_headers(resp.headers_mut());
    Ok(resp)
}

fn json_error(status: u16, msg: impl Into<String>) -> Result<Response> {
    let mut resp = Response::from_json(&ErrorBody { error: msg.into() })?.with_status(status);
    apply_security_headers(resp.headers_mut());
    Ok(resp)
}

fn internal_error(path: &str, public_msg: &str, detail: &str) -> Result<Response> {
    let log = serde_json::json!({
        "level": "error",
        "path": path,
        "message": public_msg,
        "detail": detail,
    });
    console_error!("{}", log);
    json_error(500, public_msg)
}

fn is_json_content_type(headers: &Headers) -> bool {
    headers
        .get("content-type")
        .ok()
        .flatten()
        .is_some_and(|raw| {
            raw.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/json")
        })
}

async fn read_bounded_json<T: for<'de> Deserialize<'de>>(
    mut req: Request,
) -> std::result::Result<T, (u16, String)> {
    if !is_json_content_type(req.headers()) {
        return Err((415, "Content-Type must be application/json".to_string()));
    }
    if let Ok(Some(cl)) = req.headers().get("content-length")
        && let Ok(len) = cl.trim().parse::<usize>()
        && len > MAX_BODY_BYTES
    {
        return Err((413, format!("request body exceeds {MAX_BODY_BYTES} bytes")));
    }

    let mut stream = req
        .stream()
        .map_err(|e| (400, format!("failed to read request body: {e}")))?;
    let mut bytes = Vec::with_capacity(4096);
    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|e| (400, format!("body stream error: {e}")))?;
        if bytes.len().saturating_add(chunk.len()) > MAX_BODY_BYTES {
            return Err((413, format!("request body exceeds {MAX_BODY_BYTES} bytes")));
        }
        bytes.extend_from_slice(&chunk);
    }

    serde_json::from_slice(&bytes).map_err(|e| (400, format!("invalid JSON payload: {e}")))
}

fn build_pool_symbols(history: &CompactedHistory) -> BTreeMap<PoolId, String> {
    let mut pool_symbols = BTreeMap::new();
    for day in &history.market_days {
        for p in &day.pools {
            pool_symbols
                .entry(p.pool_id.clone())
                .or_insert_with(|| p.symbol.clone());
        }
    }
    pool_symbols
}

fn query_param(req: &Request, key: &str) -> Option<String> {
    let url = req.url().ok()?;
    url.query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}

#[event(fetch)]
async fn fetch(req: Request, env: Env, ctx: Context) -> Result<Response> {
    let router = Router::with_data(ctx);
    router
        .get_async("/api/health", |_req, ctx| async move {
            let now = now_unix_secs();
            let history = match load_compacted_history(&ctx.env, now).await {
                Ok(h) => h,
                Err(e) => return internal_error("/api/health", "snapshot store unavailable", &e),
            };
            let voter_map = history.voter_days_by_id();
            json_ok(&HealthResponse {
                status: "ok",
                market_days: history.market_days.len(),
                voter_days: history.voter_days.len(),
                start_date: history.market_days.first().map(|d| d.day.to_iso()),
                end_date: history.market_days.last().map(|d| d.day.to_iso()),
                observed_voters: voter_map.keys().cloned().collect(),
            })
        })
        .get_async("/api/pools", |_req, ctx| async move {
            let now = now_unix_secs();
            let history = match load_compacted_history(&ctx.env, now).await {
                Ok(h) => h,
                Err(e) => return internal_error("/api/pools", "snapshot store unavailable", &e),
            };
            let mut items: Vec<PoolCatalogItem> = history
                .market_days
                .last()
                .map(|latest| {
                    latest
                        .pools
                        .iter()
                        .map(|p| PoolCatalogItem {
                            pool_id: p.pool_id.clone(),
                            symbol: p.symbol.clone(),
                            tvl_usd: p.tvl_usd,
                            total_votes_aero: p.total_votes_aero,
                        })
                        .collect()
                })
                .unwrap_or_default();
            items.sort_by(|a, b| b.total_votes_aero.total_cmp(&a.total_votes_aero));
            json_ok(&items)
        })
        .get_async("/api/audit", |_req, ctx| async move {
            let now = now_unix_secs();
            let history = match load_compacted_history(&ctx.env, now).await {
                Ok(h) => h,
                Err(e) => return internal_error("/api/audit", "snapshot store unavailable", &e),
            };
            json_ok(&audit_anomalies(&history))
        })
        .get_async("/api/snapshot", |_req, ctx| async move {
            let bytes = match load_raw_snapshot_bytes(&ctx.env).await {
                Ok(b) => b,
                Err(e) => return internal_error("/api/snapshot", "snapshot store unavailable", &e),
            };
            let mut resp = Response::from_bytes(bytes)?;
            apply_security_headers(resp.headers_mut());
            let _ = resp
                .headers_mut()
                .set("Content-Type", "application/json; charset=utf-8");
            let _ = resp
                .headers_mut()
                .set("Cache-Control", "public, max-age=300, stale-while-revalidate=60");
            Ok(resp)
        })
        .get_async("/api/live-votes", |_req, ctx| async move {
            let now = now_unix_secs();
            let gauges = match load_v3_gauges(&ctx.env, now).await {
                Ok(g) => g,
                Err(e) => {
                    console_error!(
                        "{}",
                        serde_json::json!({
                            "level": "error",
                            "path": "/api/live-votes",
                            "message": "failed to load v3 gauges from KV",
                            "detail": e,
                        })
                    );
                    return json_ok(&serde_json::json!({ "as_of_ts": now, "votes": {} }));
                }
            };
            let votes = if gauges.is_empty() {
                std::collections::HashMap::new()
            } else if let Some(cached) = get_cached_live_votes(&ctx.env, now).await {
                (*cached).clone()
            } else {
                let rpc = WorkerRpcPool::from_env(&ctx.env);
                match fetch_live_gauge_votes(&rpc, &gauges).await {
                    Ok(fresh) => {
                        let stored = cache_live_votes_in_memory(now, fresh.clone());
                        let env_bg = ctx.env.clone();
                        ctx.data.wait_until(async move {
                            write_live_votes_to_kv(&env_bg, now, fresh).await;
                        });
                        (*stored).clone()
                    }
                    Err(e) => {
                        console_error!(
                            "{}",
                            serde_json::json!({
                                "level": "error",
                                "path": "/api/live-votes",
                                "message": "upstream live gauge vote fetch failed",
                                "detail": e,
                            })
                        );
                        std::collections::HashMap::new()
                    }
                }
            };
            json_ok(&serde_json::json!({ "as_of_ts": now, "votes": votes }))
        })
        .post_async("/api/backtest", |req, ctx| async move {
            let bt_req: BacktestRequest = match read_bounded_json(req).await {
                Ok(v) => v,
                Err((status, msg)) => return json_error(status, msg),
            };
            if let Err(msg) = validate_backtest_bounds(&bt_req) {
                return json_error(400, msg);
            }
            let now = now_unix_secs();
            let history = match load_compacted_history(&ctx.env, now).await {
                Ok(h) => h,
                Err(e) => return internal_error("/api/backtest", "snapshot store unavailable", &e),
            };
            let voter_map = history.voter_days_by_id();
            let result = match run_backtest(&history.market_days, &voter_map, &bt_req) {
                Ok(r) => r,
                Err(e) => return json_error(400, e.to_string()),
            };
            let pool_symbols = build_pool_symbols(&history);
            json_ok(&BacktestApiResponse {
                result,
                pool_symbols,
            })
        })
        .get_async("/api/mining/pools", |req, ctx| async move {
            let now = now_unix_secs();
            let history = match load_compacted_history(&ctx.env, now).await {
                Ok(h) => h,
                Err(e) => {
                    return internal_error("/api/mining/pools", "snapshot store unavailable", &e);
                }
            };
            let voter_map = history.voter_days_by_id();
            let stake_aero = query_param(&req, "stake_aero")
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|v| v.is_finite())
                .unwrap_or(DEFAULT_STAKE_AERO)
                .max(1.0);
            let rows: Vec<PoolMiningRow> = build_mining_rows(
                &history.market_days,
                &voter_map,
                stake_aero,
                &LiquidationModel::default(),
            );

            if query_param(&req, "format").as_deref() == Some("csv") {
                let mut csv = String::from(
                    "day,pool_id,symbol,kind,fee_tier_bps,tvl_usd,total_votes_aero,fee_usd,bribe_usd,latest_net_apr_pct,median_7d_net_apr_pct,apr_7d_stdev_pct,vote_flow_3d_pct,forty_acres_weight_pct,autopilot_weight_pct\n",
                );
                for r in &rows {
                    let sym = sanitize_csv_field(&r.symbol);
                    let vf = r
                        .vote_flow_3d_pct
                        .map_or_else(String::new, |v| format!("{v:.2}"));
                    csv.push_str(&format!(
                        "{},{},{},{:?},{},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{},{:.2},{:.2}\n",
                        r.day,
                        r.pool_id.as_str(),
                        sym,
                        r.kind,
                        r.fee_tier_bps,
                        r.tvl_usd,
                        r.total_votes_aero,
                        r.fee_usd,
                        r.bribe_usd,
                        r.latest_net_apr_pct,
                        r.median_7d_net_apr_pct,
                        r.apr_7d_stdev_pct,
                        vf,
                        r.forty_acres_weight_pct,
                        r.autopilot_weight_pct
                    ));
                }
                let mut resp = Response::ok(csv)?;
                let headers = resp.headers_mut();
                let _ = headers.set("Content-Type", "text/csv; charset=utf-8");
                apply_security_headers(headers);
                return Ok(resp);
            }

            json_ok(&rows)
        })
        .get_async("/api/wallet/:address/nfts", |req, ctx| async move {
            let Some(address_raw) = ctx.param("address") else {
                return json_error(400, "missing wallet address");
            };
            let wallet = match Address::parse(address_raw) {
                Ok(a) => a,
                Err(e) => return json_error(400, format!("invalid wallet address: {e}")),
            };
            let now = now_unix_secs();
            let ttl_secs = wallet_cache_ttl_secs(&ctx.env);
            let refresh_requested = query_param(&req, "refresh")
                .is_some_and(|v| v == "true" || v == "1");

            if let Some(cached) = get_cached_wallet(&ctx.env, &wallet, now, ttl_secs).await {
                let age_secs = now.saturating_sub(cached.as_of_ts);
                // Serve cached result when not refreshing OR within the 60s anti-abuse floor.
                if !refresh_requested || age_secs < REFRESH_MIN_COOLDOWN_SECS {
                    return json_ok(&cached);
                }
            }

            let rpc = WorkerRpcPool::from_env(&ctx.env);
            let gauges = load_v3_gauges(&ctx.env, now).await.unwrap_or_default();
            let nfts = match discover_wallet_saero_nfts(&rpc, &gauges, &wallet, now).await {
                Ok(v) => v,
                Err(e) => {
                    return internal_error(
                        "/api/wallet/:address/nfts",
                        "wallet NFT discovery failed",
                        &e,
                    );
                }
            };

            let mut pool_symbols = load_compacted_history(&ctx.env, now)
                .await
                .map(|h| build_pool_symbols(&h))
                .unwrap_or_default();
            for g in gauges.iter() {
                pool_symbols
                    .entry(g.pool_id.clone())
                    .or_insert_with(|| g.display_symbol());
            }

            let resp = WalletNftsResponse {
                wallet,
                as_of_ts: now,
                cached: false,
                nfts,
                pool_symbols,
            };
            let resp_bg = resp.clone();
            let env_bg = ctx.env.clone();
            ctx.data.wait_until(async move {
                put_cached_wallet(&env_bg, &resp_bg, ttl_secs).await;
            });
            json_ok(&resp)
        })
        .get_async("/api/nft/:token_id", |_req, ctx| async move {
            let token_id = match ctx
                .param("token_id")
                .and_then(|raw| raw.parse::<u64>().ok())
            {
                Some(id) if id > 0 => id,
                _ => return json_error(400, "token_id must be a positive integer"),
            };
            let now = now_unix_secs();
            if let Some(cached) = get_cached_nft(&ctx.env, token_id, now).await {
                return json_ok(&cached);
            }
            let rpc = WorkerRpcPool::from_env(&ctx.env);
            let gauges = load_v3_gauges(&ctx.env, now).await.unwrap_or_default();
            match fetch_live_nft_state(&rpc, &gauges, token_id, now).await {
                Ok(nft) => {
                    let nft_bg = nft.clone();
                    let env_bg = ctx.env.clone();
                    ctx.data.wait_until(async move {
                        put_cached_nft(&env_bg, now, &nft_bg).await;
                    });
                    json_ok(&nft)
                }
                Err(e) => internal_error("/api/nft/:token_id", "NFT lookup failed", &e),
            }
        })
        .post_async("/api/recommend", |req, ctx| async move {
            let rec_req: RecommendApiRequest = match read_bounded_json(req).await {
                Ok(v) => v,
                Err((status, msg)) => return json_error(status, msg),
            };
            let now = now_unix_secs();
            let history = match load_compacted_history(&ctx.env, now).await {
                Ok(h) => h,
                Err(e) => return internal_error("/api/recommend", "snapshot store unavailable", &e),
            };
            if history.market_days.is_empty() {
                return json_error(400, "no finalized market days in store");
            }

            let gauges = load_v3_gauges(&ctx.env, now).await.unwrap_or_default();
            let mut stake_aero = rec_req.stake_aero.unwrap_or(0.0);
            let mut current_allocations = rec_req.current_allocations;
            let rpc = WorkerRpcPool::from_env(&ctx.env);

            if let Some(tid) = rec_req.token_id
                && (stake_aero <= 0.0 || current_allocations.is_empty())
                && let Ok(nft) = fetch_live_nft_state(&rpc, &gauges, tid, now).await
            {
                if stake_aero <= 0.0 {
                    stake_aero = nft.voting_power_aero;
                }
                if current_allocations.is_empty() {
                    current_allocations = nft.current_allocations;
                }
            }

            if stake_aero <= 0.0 {
                return json_error(400, "provide positive stake_aero or a valid token_id");
            }

            let live_votes = if rec_req.use_live_votes && !gauges.is_empty() {
                if let Some(cached) = get_cached_live_votes(&ctx.env, now).await {
                    Some(cached)
                } else if let Ok(fresh) = fetch_live_gauge_votes(&rpc, &gauges).await {
                    let stored = cache_live_votes_in_memory(now, fresh.clone());
                    let env_bg = ctx.env.clone();
                    ctx.data.wait_until(async move {
                        write_live_votes_to_kv(&env_bg, now, fresh).await;
                    });
                    Some(stored)
                } else {
                    None
                }
            } else {
                None
            };

            let spec = rec_req.strategy.unwrap_or_else(default_strategy);
            if let Err(msg) = validate_strategy_bounds(&spec) {
                return json_error(400, msg);
            }
            let liquidation = rec_req.liquidation.unwrap_or_default();

            let voter_map = history.voter_days_by_id();
            let observed_40a_apr_pct = if voter_map.contains_key(&ObservedVoterId::FortyAcres)
                && history.market_days.len() >= 2
            {
                let bt_req = BacktestRequest {
                    initial_aero: stake_aero,
                    start_day: None,
                    end_day: None,
                    liquidation,
                    competitors: vec![CompetitorSpec::Observed {
                        id: "40a".to_string(),
                        label: "40acres Relayer".to_string(),
                        voter: ObservedVoterId::FortyAcres,
                        compounding: CompoundingMode::PayoutUsdc,
                        protocol_fee: Bps::ZERO,
                    }],
                };
                run_backtest(&history.market_days, &voter_map, &bt_req)
                    .ok()
                    .and_then(|r| r.competitors.first().map(|c| c.metrics.realized_apr_pct))
            } else {
                None
            };

            match build_vote_recommendation(
                &history.market_days,
                live_votes.as_deref(),
                &spec,
                stake_aero,
                &current_allocations,
                &liquidation,
                observed_40a_apr_pct,
            ) {
                Some(rec) => json_ok(&rec),
                None => json_error(500, "unable to build vote recommendation"),
            }
        })
        .or_else_any_method_async("/*catchall", |req, ctx| async move {
            let path = req.path();
            if path.starts_with("/api/") {
                return json_error(404, "unknown API route");
            }
            match ctx.env.assets(ASSETS_BINDING) {
                Ok(assets) => assets.fetch_request(req).await,
                Err(_) => json_error(404, "not found"),
            }
        })
        .run(req, env)
        .await
}
