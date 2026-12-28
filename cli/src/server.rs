use aero_autovoter_core::engine::{
    BacktestRequest, BacktestResult, CompetitorSpec, CompoundingMode, run_backtest,
};
use aero_autovoter_core::liquidation::LiquidationModel;
use aero_autovoter_core::policy::{
    PoolMiningRow, StrategySpec, VoteRecommendation, build_mining_rows, build_vote_recommendation,
};
use aero_autovoter_core::ports::SnapshotStore;
use aero_autovoter_core::types::{Address, Bps, PoolId};
use aero_autovoter_core::voter::ObservedVoterId;
use aero_autovoter_indexer::calibration::{AuditReport, audit_anomalies};
use aero_autovoter_indexer::rpc::{RpcPool, resolve_rpc_pool};
use aero_autovoter_indexer::store::LocalFileSnapshotStore;
use aero_autovoter_indexer::sync::{
    LiveNftState, discover_wallet_saero_nfts, fetch_live_gauge_votes, fetch_live_nft_state,
    load_v3_gauges,
};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use tower_http::cors::CorsLayer;

#[derive(Clone)]
pub struct AppState {
    pub data_dir: PathBuf,
}

#[derive(Debug, Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
    pub market_days: usize,
    pub voter_days: usize,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    pub observed_voters: Vec<ObservedVoterId>,
}

#[derive(Debug, Serialize)]
pub struct PoolCatalogItem {
    pub pool_id: PoolId,
    pub symbol: String,
    pub tvl_usd: f64,
    pub total_votes_aero: f64,
}

#[derive(Debug, Serialize)]
pub struct BacktestApiResponse {
    #[serde(flatten)]
    pub result: BacktestResult,
    /// Canonical `PoolId -> display symbol` map for UI rendering (never used as a join key).
    pub pool_symbols: BTreeMap<PoolId, String>,
}

const DEFAULT_WALLET_CACHE_TTL_SECS: u64 = 3 * 24 * 3_600; // 72 hours

fn wallet_cache_ttl_secs() -> u64 {
    std::env::var("WALLET_CACHE_TTL_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_WALLET_CACHE_TTL_SECS)
}

#[derive(Debug, Serialize, Deserialize)]
pub struct WalletNftsResponse {
    pub wallet: Address,
    pub as_of_ts: u64,
    #[serde(default)]
    pub cached: bool,
    pub nfts: Vec<LiveNftState>,
    pub pool_symbols: BTreeMap<PoolId, String>,
}

#[derive(Debug, Deserialize)]
pub struct WalletNftsQuery {
    #[serde(default)]
    pub refresh: bool,
}

#[derive(Debug, Deserialize)]
pub struct RecommendApiRequest {
    pub token_id: Option<u64>,
    pub stake_aero: Option<f64>,
    #[serde(default)]
    pub current_allocations: BTreeMap<PoolId, f64>,
    pub strategy: Option<StrategySpec>,
    pub liquidation: Option<LiquidationModel>,
    #[serde(default = "default_true")]
    pub use_live_votes: bool,
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
pub struct MiningQuery {
    pub stake_aero: Option<f64>,
    pub format: Option<String>,
}

#[derive(Debug, Serialize)]
struct ErrorBody {
    error: String,
}

enum ApiError {
    BadRequest(String),
    Internal(String),
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, error) = match self {
            Self::BadRequest(msg) => (StatusCode::BAD_REQUEST, msg),
            Self::Internal(msg) => (StatusCode::INTERNAL_SERVER_ERROR, msg),
        };
        (status, Json(ErrorBody { error })).into_response()
    }
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/pools", get(pools))
        .route("/api/audit", get(audit))
        .route("/api/snapshot", get(snapshot))
        .route("/api/live-votes", get(live_votes))
        .route("/api/backtest", post(backtest))
        .route("/api/wallet/{address}/nfts", get(wallet_nfts))
        .route("/api/nft/{token_id}", get(single_nft))
        .route("/api/recommend", post(recommend))
        .route("/api/mining/pools", get(mining_pools))
        .layer(CorsLayer::permissive())
        .with_state(state)
}

async fn health(State(state): State<AppState>) -> Result<Json<HealthResponse>, ApiError> {
    let store = LocalFileSnapshotStore::new(&state.data_dir);
    let history = store
        .load_compacted()
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    let voter_map = history.voter_days_by_id();
    Ok(Json(HealthResponse {
        status: "ok",
        market_days: history.market_days.len(),
        voter_days: history.voter_days.len(),
        start_date: history.market_days.first().map(|d| d.day.to_iso()),
        end_date: history.market_days.last().map(|d| d.day.to_iso()),
        observed_voters: voter_map.keys().cloned().collect(),
    }))
}

async fn pools(State(state): State<AppState>) -> Result<Json<Vec<PoolCatalogItem>>, ApiError> {
    let store = LocalFileSnapshotStore::new(&state.data_dir);
    let history = store
        .load_compacted()
        .map_err(|e| ApiError::Internal(e.to_string()))?;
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
    Ok(Json(items))
}

async fn audit(State(state): State<AppState>) -> Result<Json<AuditReport>, ApiError> {
    let store = LocalFileSnapshotStore::new(&state.data_dir);
    let history = store
        .load_compacted()
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    Ok(Json(audit_anomalies(&history)))
}

async fn snapshot(State(state): State<AppState>) -> Result<Response, ApiError> {
    let path = state.data_dir.join("index").join("compacted_v1.json");
    let raw = std::fs::read_to_string(&path).map_err(|e| {
        ApiError::Internal(format!(
            "failed to read compacted snapshot {}: {e}",
            path.display()
        ))
    })?;
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=300"),
        ],
        raw,
    )
        .into_response())
}

async fn live_votes(State(state): State<AppState>) -> Result<Json<serde_json::Value>, ApiError> {
    let now_ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let gauges = load_v3_gauges(&state.data_dir).unwrap_or_default();
    let votes = if !gauges.is_empty()
        && let Ok(rpc) = RpcPool::new(resolve_rpc_pool())
    {
        fetch_live_gauge_votes(&rpc, &gauges)
            .await
            .unwrap_or_default()
    } else {
        std::collections::HashMap::new()
    };
    Ok(Json(serde_json::json!({
        "as_of_ts": now_ts,
        "votes": votes,
    })))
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

async fn backtest(
    State(state): State<AppState>,
    Json(req): Json<BacktestRequest>,
) -> Result<Json<BacktestApiResponse>, ApiError> {
    if req.competitors.len() > 16 {
        return Err(ApiError::BadRequest(
            "at most 16 competitors are allowed per backtest".to_string(),
        ));
    }
    for comp in &req.competitors {
        if let CompetitorSpec::Simulated {
            tranches,
            cooldown_hours,
            ..
        } = comp
        {
            if tranches.get() > 14 {
                return Err(ApiError::BadRequest("tranches must be <= 14".to_string()));
            }
            if *cooldown_hours == 0 || *cooldown_hours > 720 {
                return Err(ApiError::BadRequest(
                    "cooldown_hours must be between 1 and 720".to_string(),
                ));
            }
        }
    }
    let store = LocalFileSnapshotStore::new(&state.data_dir);
    let history = store
        .load_compacted()
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    let voter_map = history.voter_days_by_id();
    let result = run_backtest(&history.market_days, &voter_map, &req)
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;

    let mut pool_symbols: BTreeMap<PoolId, String> = BTreeMap::new();
    for day in &history.market_days {
        for p in &day.pools {
            pool_symbols
                .entry(p.pool_id.clone())
                .or_insert_with(|| p.symbol.clone());
        }
    }

    Ok(Json(BacktestApiResponse {
        result,
        pool_symbols,
    }))
}

fn build_pool_symbols(
    history: &aero_autovoter_core::ports::CompactedHistory,
) -> BTreeMap<PoolId, String> {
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

fn wallet_cache_path(data_dir: &std::path::Path, wallet: &Address) -> PathBuf {
    data_dir
        .join("cache")
        .join(format!("wallet_{}.json", wallet.as_str()))
}

fn read_fresh_wallet_cache(
    data_dir: &std::path::Path,
    wallet: &Address,
    now_ts: u64,
) -> Option<WalletNftsResponse> {
    let raw = std::fs::read_to_string(wallet_cache_path(data_dir, wallet)).ok()?;
    let mut parsed: WalletNftsResponse = serde_json::from_str(&raw).ok()?;
    if now_ts.saturating_sub(parsed.as_of_ts) < wallet_cache_ttl_secs() {
        parsed.cached = true;
        Some(parsed)
    } else {
        None
    }
}

fn write_wallet_cache(data_dir: &std::path::Path, resp: &WalletNftsResponse) {
    let path = wallet_cache_path(data_dir, &resp.wallet);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(resp) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

async fn wallet_nfts(
    State(state): State<AppState>,
    AxumPath(address_raw): AxumPath<String>,
    Query(query): Query<WalletNftsQuery>,
) -> Result<Json<WalletNftsResponse>, ApiError> {
    let wallet = Address::parse(&address_raw)
        .map_err(|e| ApiError::BadRequest(format!("invalid wallet address: {e}")))?;
    let now_ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());

    if !query.refresh
        && let Some(cached) = read_fresh_wallet_cache(&state.data_dir, &wallet, now_ts)
    {
        return Ok(Json(cached));
    }

    let rpc = RpcPool::new(resolve_rpc_pool())
        .map_err(|e| ApiError::Internal(format!("rpc pool init failed: {e}")))?;
    let gauges = load_v3_gauges(&state.data_dir).unwrap_or_default();
    let nfts = discover_wallet_saero_nfts(&rpc, &gauges, &wallet)
        .await
        .map_err(|e| ApiError::Internal(format!("wallet NFT discovery failed: {e}")))?;

    let store = LocalFileSnapshotStore::new(&state.data_dir);
    let mut pool_symbols = store
        .load_compacted()
        .map(|h| build_pool_symbols(&h))
        .unwrap_or_default();
    for g in &gauges {
        pool_symbols
            .entry(g.pool_id.clone())
            .or_insert_with(|| g.display_symbol());
    }

    let resp = WalletNftsResponse {
        wallet,
        as_of_ts: now_ts,
        cached: false,
        nfts,
        pool_symbols,
    };
    write_wallet_cache(&state.data_dir, &resp);
    Ok(Json(resp))
}

async fn single_nft(
    State(state): State<AppState>,
    AxumPath(token_id): AxumPath<u64>,
) -> Result<Json<LiveNftState>, ApiError> {
    if token_id == 0 {
        return Err(ApiError::BadRequest(
            "token_id must be positive".to_string(),
        ));
    }
    let rpc = RpcPool::new(resolve_rpc_pool())
        .map_err(|e| ApiError::Internal(format!("rpc pool init failed: {e}")))?;
    let gauges = load_v3_gauges(&state.data_dir).unwrap_or_default();
    let nft = fetch_live_nft_state(&rpc, &gauges, token_id)
        .await
        .map_err(|e| ApiError::Internal(format!("NFT lookup failed: {e}")))?;
    Ok(Json(nft))
}

async fn recommend(
    State(state): State<AppState>,
    Json(req): Json<RecommendApiRequest>,
) -> Result<Json<VoteRecommendation>, ApiError> {
    let store = LocalFileSnapshotStore::new(&state.data_dir);
    let history = store
        .load_compacted()
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    if history.market_days.is_empty() {
        return Err(ApiError::BadRequest(
            "no finalized market days in store".to_string(),
        ));
    }

    let gauges = load_v3_gauges(&state.data_dir).unwrap_or_default();
    let mut stake_aero = req.stake_aero.unwrap_or(0.0);
    let mut current_allocations = req.current_allocations;

    let rpc_opt = RpcPool::new(resolve_rpc_pool()).ok();
    if let Some(tid) = req.token_id
        && (stake_aero <= 0.0 || current_allocations.is_empty())
        && let Some(ref rpc) = rpc_opt
        && let Ok(nft) = fetch_live_nft_state(rpc, &gauges, tid).await
    {
        if stake_aero <= 0.0 {
            stake_aero = nft.voting_power_aero;
        }
        if current_allocations.is_empty() {
            current_allocations = nft.current_allocations;
        }
    }

    if stake_aero <= 0.0 {
        return Err(ApiError::BadRequest(
            "provide positive stake_aero or a valid token_id".to_string(),
        ));
    }

    let live_votes = if req.use_live_votes && !gauges.is_empty() {
        if let Some(ref rpc) = rpc_opt {
            fetch_live_gauge_votes(rpc, &gauges).await.ok()
        } else {
            None
        }
    } else {
        None
    };

    let spec = req
        .strategy
        .unwrap_or_else(aero_autovoter_core::policy::default_strategy);
    let liquidation = req.liquidation.unwrap_or_default();

    // Compute observed 40acres Relayer Net APR over the available corpus for savings-first framing.
    let voter_map = history.voter_days_by_id();
    let observed_40a_apr_pct =
        if voter_map.contains_key(&ObservedVoterId::FortyAcres) && history.market_days.len() >= 2 {
            let bt_req = BacktestRequest {
                initial_aero: stake_aero,
                start_day: None,
                end_day: None,
                liquidation: liquidation.clone(),
                stake_lock: aero_autovoter_core::engine::StakeLockMode::Perpetual,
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

    let rec = build_vote_recommendation(
        &history.market_days,
        live_votes.as_ref(),
        &spec,
        stake_aero,
        &current_allocations,
        &liquidation,
        observed_40a_apr_pct,
    )
    .ok_or_else(|| ApiError::Internal("unable to build vote recommendation".to_string()))?;

    Ok(Json(rec))
}

async fn mining_pools(
    State(state): State<AppState>,
    Query(q): Query<MiningQuery>,
) -> Result<Response, ApiError> {
    let store = LocalFileSnapshotStore::new(&state.data_dir);
    let history = store
        .load_compacted()
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    let voter_map = history.voter_days_by_id();
    let stake_aero = q
        .stake_aero
        .unwrap_or(aero_autovoter_core::policy::DEFAULT_STAKE_AERO)
        .max(1.0);
    let rows: Vec<PoolMiningRow> = build_mining_rows(
        &history.market_days,
        &voter_map,
        stake_aero,
        &LiquidationModel::default(),
    );

    if q.format.as_deref() == Some("csv") {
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
        return Ok((
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/csv; charset=utf-8")],
            csv,
        )
            .into_response());
    }

    Ok(Json(rows).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use aero_autovoter_core::engine::{CompetitorSpec, CompoundingMode};
    use aero_autovoter_core::liquidation::LiquidationModel;
    use aero_autovoter_core::market::{
        FinalizedMarketDay, PoolDayFacts, PoolKind, ProtocolEra, RewardSource, SCHEMA_VERSION,
        TokenReward,
    };
    use aero_autovoter_core::policy::StrategySpec;
    use aero_autovoter_core::types::{Bps, TokenId, UtcDay};
    use axum::body::Body;
    use axum::http::Request;
    use std::num::NonZeroUsize;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tower::ServiceExt;

    #[tokio::test]
    async fn health_and_backtest_endpoints_work_against_immutable_store() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("aero-v2-server-test-{nanos}"));
        let mut store = LocalFileSnapshotStore::new(&dir);

        let pool_id = PoolId::parse("0x1111111111111111111111111111111111111111").unwrap();
        let usdc = TokenId::parse("0x833589fcd6edb6e08f4c7c32d4f71b54bda02913").unwrap();
        let weth = TokenId::parse("0x4200000000000000000000000000000000000006").unwrap();

        for iso in ["2026-12-12", "2026-12-13"] {
            let day = UtcDay::parse_iso(iso).unwrap();
            let snap = FinalizedMarketDay {
                schema_version: SCHEMA_VERSION,
                day,
                era: ProtocolEra::V3,
                block_number: 70_000_000,
                block_timestamp: day.end_ts() - 30,
                duration_hours: 24.0,
                aero_price_usd: 0.34,
                pools: vec![PoolDayFacts {
                    pool_id: pool_id.clone(),
                    gauge_id: None,
                    symbol: "WETH / USDC (CL)".to_string(),
                    token0: weth.clone(),
                    token1: usdc.clone(),
                    kind: PoolKind::SlipstreamV3,
                    fee_tier: Bps::new(5).unwrap(),
                    tvl_usd: 20_000_000.0,
                    total_votes_aero: 1_000_000.0,
                    aero_earning_share: None,
                    gauge_cap_votes: None,
                    rewards: vec![TokenReward {
                        token: usdc.clone(),
                        symbol: "USDC".to_string(),
                        amount: 5_000.0,
                        spot_price_usd: 1.0,
                        source: RewardSource::TradingFee,
                    }],
                    substep_fees_usd: Vec::new(),
                }],
                token_quote_curves: BTreeMap::new(),
            };
            store
                .put_validated_market_day(&snap, day.end_ts() + 600)
                .unwrap();
        }
        store.rebuild_compacted_index().unwrap();

        let app = build_router(AppState {
            data_dir: dir.clone(),
        });

        let health_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(health_resp.status(), StatusCode::OK);

        let req = BacktestRequest {
            initial_aero: 10_000.0,
            start_day: None,
            end_day: None,
            liquidation: LiquidationModel::default(),
            stake_lock: aero_autovoter_core::engine::StakeLockMode::Perpetual,
            competitors: vec![CompetitorSpec::Simulated {
                id: "sim".to_string(),
                label: "Wingman".to_string(),
                policy: aero_autovoter_core::policy::default_strategy(),
                tranches: NonZeroUsize::new(3).unwrap(),
                cooldown_hours: aero_autovoter_core::policy::DEFAULT_COOLDOWN_HOURS,
                compounding: CompoundingMode::PayoutUsdc,
                protocol_fee: Bps::ZERO,
            }],
        };
        let bt_resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/backtest")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&req).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bt_resp.status(), StatusCode::OK);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_default_strategy_json_deserializes_with_v2_defaults() {
        let legacy = r#"{
            "kind": "default_strategy",
            "top_n": 3,
            "lookback_days": 7,
            "apr_cap_pct": 60.0,
            "vol_penalty": 0.25,
            "vote_flow_beta": 0.20,
            "min_tvl_usd": 50000.0,
            "min_votes_aero": 200000.0
        }"#;
        let parsed: StrategySpec = serde_json::from_str(legacy).unwrap();
        match parsed {
            StrategySpec::DefaultStrategy {
                vote_flow_7d_inflow_beta,
                calendar_stock_haircut,
                lock_days,
                ..
            } => {
                assert!((vote_flow_7d_inflow_beta - 0.15).abs() < 1e-9);
                assert!((calendar_stock_haircut - 0.50).abs() < 1e-9);
                assert_eq!(lock_days, 2);
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    #[test]
    fn sanitize_csv_field_neutralizes_formula_and_row_injection() {
        assert_eq!(sanitize_csv_field("WETH / USDC (CL)"), "WETH / USDC (CL)");
        assert_eq!(
            sanitize_csv_field("=HYPERLINK(\"http://evil\", \"click\")"),
            "'=HYPERLINK('http://evil'  'click')"
        );
        assert_eq!(sanitize_csv_field("+SUM(A1:A2)"), "'+SUM(A1:A2)");
        assert_eq!(sanitize_csv_field("TOK\r\nFAKE,ROW"), "TOK  FAKE ROW");
    }
}
