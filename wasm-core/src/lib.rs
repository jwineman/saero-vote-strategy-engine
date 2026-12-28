use aero_autovoter_core::engine::{
    BacktestRequest, BacktestResult, CompetitorSpec, CompoundingMode, SimulatedConfig,
    evaluate_strategy, run_backtest,
};
use aero_autovoter_core::liquidation::{LiquidationModel, deepest_token_tvl_map};
use aero_autovoter_core::market::{
    FinalizedMarketDay, PoolDayFacts, PoolKind, RewardSource, snapshot_days_ago,
    trailing_window_days,
};
use aero_autovoter_core::policy::{
    StrategySpec, VotingStrategy, build_vote_recommendation_with_strategy, default_strategy,
    default_waterfill_strategy, forward_lockup_calendar, is_tokenized_stock_symbol,
    net_pool_revenue_for_share, normalize_weights,
};
use aero_autovoter_core::ports::CompactedHistory;
use aero_autovoter_core::types::{Bps, PoolId, TokenId, UtcDay};
use aero_autovoter_core::voter::{FinalizedVoterDay, ObservedVoterId};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::num::NonZeroUsize;

const HOURS_PER_YEAR: f64 = 24.0 * 365.0;

thread_local! {
    static LOADED_HISTORY: RefCell<Option<CompactedHistory>> = const { RefCell::new(None) };
    static RESULT_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static CALLBACK_RESP: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "env")]
unsafe extern "C" {
    /// Host JS callback executed inside the sandboxed browser Web Worker.
    /// Receives UTF-8 JSON for `FilterDayPayload` at `(req_ptr, req_len)`.
    /// Before returning, JS writes UTF-8 JSON into WASM via `wasm_set_callback_response`:
    /// - Return `0`: callback response is `BTreeMap<PoolId, f64>` weights.
    /// - Return non-zero: callback response is an error string explaining the JS failure.
    fn js_vote_day(req_ptr: *const u8, req_len: usize) -> i32;
}

/// Pre-computed, strictly zero-lookahead pool metrics passed to the user's JS Filter pipeline
/// on each rebalance day `t` (computed purely from `history[0..t-1]`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterPool {
    pub pool_id: PoolId,
    pub symbol: String,
    pub kind: PoolKind,
    pub fee_tier_bps: u32,
    pub tvl_usd: f64,
    pub total_votes_aero: f64,
    pub is_capped: bool,
    pub is_tokenized_stock: bool,
    pub fee_usd: f64,
    pub bribe_usd: f64,
    pub latest_net_apr_pct: f64,
    pub aprs_7d: Vec<f64>,
    pub weekday_aprs_10d: Vec<f64>,
    pub vote_ratio_3d: Option<f64>,
    pub vote_ratio_7d: Option<f64>,
    pub fee_to_tvl_1d: f64,
    pub fee_accel_1d_7d: Option<f64>,
    pub forty_acres_share: f64,
    pub autopilot_share: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterDayPayload {
    pub as_of_day: String,
    pub aero_price_usd: f64,
    pub stake_aero: f64,
    pub stake_usd: f64,
    pub top_n: usize,
    pub lock_days: usize,
    pub weekdays_ahead: usize,
    pub weekend_days_ahead: usize,
    pub pools: Vec<FilterPool>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WasmBacktestRequest {
    pub initial_aero: f64,
    pub start_day: Option<UtcDay>,
    pub end_day: Option<UtcDay>,
    pub liquidation: LiquidationModel,
    #[serde(default)]
    pub stake_lock: aero_autovoter_core::engine::StakeLockMode,
    pub label: String,
    pub tranches: usize,
    pub cooldown_hours: u32,
    pub compounding: CompoundingMode,
    pub protocol_fee: Bps,
    pub top_n: usize,
    pub lock_days: usize,
    #[serde(default)]
    pub probe_mode: bool,
    #[serde(default)]
    pub hold_if_unchanged: bool,
    #[serde(default = "default_true")]
    pub include_forty_acres: bool,
    #[serde(default = "default_true")]
    pub include_autopilot: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WasmRecommendRequest {
    pub stake_aero: f64,
    #[serde(default)]
    pub current_allocations: BTreeMap<PoolId, f64>,
    pub liquidation: LiquidationModel,
    pub top_n: usize,
    pub lock_days: usize,
    #[serde(default)]
    pub probe_mode: bool,
    #[serde(default)]
    pub live_votes: Option<HashMap<PoolId, f64>>,
}

#[derive(Debug, Serialize)]
pub struct BacktestApiResponse {
    #[serde(flatten)]
    pub result: BacktestResult,
    pub pool_symbols: BTreeMap<PoolId, String>,
}

const fn default_true() -> bool {
    true
}

fn median_f64(vals: &[f64]) -> Option<f64> {
    if vals.is_empty() {
        return None;
    }
    let mut s = vals.to_vec();
    s.sort_by(f64::total_cmp);
    let mid = s.len() / 2;
    Some(if s.len() % 2 == 1 {
        s[mid]
    } else {
        0.5 * (s[mid - 1] + s[mid])
    })
}

/// Computes strictly prior (`<= latest.day`) pool features for the JS Filter pipeline using
/// the exact same post-dilution `Metaquoter` quote-curve liquidation math as `core::policy`.
#[must_use]
pub fn build_filter_day_payload(
    history: &[FinalizedMarketDay],
    voter_map: &BTreeMap<ObservedVoterId, Vec<FinalizedVoterDay>>,
    stake_aero: f64,
    top_n: usize,
    lock_days: usize,
    probe_mode: bool,
    liquidation: &LiquidationModel,
) -> Option<FilterDayPayload> {
    let latest = history.last()?;
    let n = top_n.max(1);
    let ld = lock_days.max(1);
    let slice_votes = if probe_mode {
        (stake_aero * 0.05).clamp(1.0, 5_000.0)
    } else {
        (stake_aero / (n as f64)).max(1.0)
    };

    let full_window = trailing_window_days(history, 10);
    let full_tvls: Vec<HashMap<TokenId, f64>> = full_window
        .iter()
        .map(|day| deepest_token_tvl_map(&day.pools))
        .collect();
    let window_7d = trailing_window_days(history, 7);
    let base_offset = full_window.len().saturating_sub(window_7d.len());
    let tvls_7d = &full_tvls[base_offset..];

    let votes_3d_ago: HashMap<&PoolId, f64> = snapshot_days_ago(history, 3)
        .map(|d| {
            d.pools
                .iter()
                .map(|p| (&p.pool_id, p.total_votes_aero))
                .collect()
        })
        .unwrap_or_default();
    let votes_7d_ago: HashMap<&PoolId, f64> = snapshot_days_ago(history, 7)
        .map(|d| {
            d.pools
                .iter()
                .map(|p| (&p.pool_id, p.total_votes_aero))
                .collect()
        })
        .unwrap_or_default();

    let latest_voter_votes = |vid: ObservedVoterId| -> HashMap<&PoolId, f64> {
        voter_map
            .get(&vid)
            .and_then(|list| list.iter().rev().find(|v| v.day <= latest.day))
            .map(|vd| {
                vd.weights
                    .iter()
                    .map(|(pid, &w)| (pid, w * vd.total_allocated_aero))
                    .collect()
            })
            .unwrap_or_default()
    };
    let v40 = latest_voter_votes(ObservedVoterId::FortyAcres);
    let vap = latest_voter_votes(ObservedVoterId::Autopilot);

    let compute_day_apr = |day: &FinalizedMarketDay,
                           day_tvls: &HashMap<TokenId, f64>,
                           pool_id: &PoolId|
     -> Option<f64> {
        let cand = day.pools.iter().find(|c| &c.pool_id == pool_id)?;
        let denom = cand.total_votes_aero + slice_votes;
        if denom <= 0.0 {
            return None;
        }
        let share = (slice_votes / denom).min(1.0);
        let net_usd =
            net_pool_revenue_for_share(cand, share, day_tvls, &day.token_quote_curves, liquidation);
        let day_af = HOURS_PER_YEAR / day.duration_hours.max(1.0);
        let day_px = day.aero_price_usd.max(1e-6);
        Some((net_usd / (slice_votes * day_px)) * day_af * 100.0)
    };

    let latest_tvls = full_tvls.last()?;
    let (weekdays_ahead, weekend_days_ahead) = forward_lockup_calendar(latest.day, ld);
    let aero_px = latest.aero_price_usd.max(1e-6);

    let pools: Vec<FilterPool> = latest
        .pools
        .iter()
        .map(|p: &PoolDayFacts| {
            let aprs_7d: Vec<f64> = window_7d
                .iter()
                .zip(tvls_7d)
                .filter_map(|(day, tvls)| compute_day_apr(day, tvls, &p.pool_id))
                .collect();
            let weekday_aprs_10d: Vec<f64> = full_window
                .iter()
                .zip(&full_tvls)
                .filter(|(day, _)| !day.day.is_weekend())
                .filter_map(|(day, tvls)| compute_day_apr(day, tvls, &p.pool_id))
                .collect();
            let latest_net_apr_pct =
                compute_day_apr(latest, latest_tvls, &p.pool_id).unwrap_or(0.0);

            let fee_usd: f64 = p
                .rewards
                .iter()
                .filter(|r| r.source.is_fee_stream())
                .map(aero_autovoter_core::market::TokenReward::gross_usd)
                .sum();
            let bribe_usd: f64 = p
                .rewards
                .iter()
                .filter(|r| matches!(r.source, RewardSource::BribeIncentive))
                .map(aero_autovoter_core::market::TokenReward::gross_usd)
                .sum();
            let fee_to_tvl_1d = if p.tvl_usd > 0.0 {
                fee_usd / p.tvl_usd
            } else {
                0.0
            };
            let fees_7d: Vec<f64> = window_7d
                .iter()
                .filter_map(|day| {
                    day.pools.iter().find(|c| c.pool_id == p.pool_id).map(|c| {
                        c.rewards
                            .iter()
                            .filter(|r| r.source.is_fee_stream())
                            .map(aero_autovoter_core::market::TokenReward::gross_usd)
                            .sum::<f64>()
                    })
                })
                .collect();
            let fee_accel_1d_7d = median_f64(&fees_7d).and_then(|med_fee| {
                if med_fee > 1.0 {
                    Some(fee_usd / med_fee)
                } else {
                    None
                }
            });

            let vote_ratio_3d = votes_3d_ago.get(&p.pool_id).and_then(|&old| {
                if old > 0.0 {
                    Some(p.total_votes_aero / old)
                } else {
                    None
                }
            });
            let vote_ratio_7d = votes_7d_ago.get(&p.pool_id).and_then(|&old| {
                if old > 0.0 {
                    Some(p.total_votes_aero / old)
                } else {
                    None
                }
            });
            let denom_v = p.total_votes_aero.max(1.0);
            let forty_acres_share = v40.get(&p.pool_id).copied().unwrap_or(0.0) / denom_v;
            let autopilot_share = vap.get(&p.pool_id).copied().unwrap_or(0.0) / denom_v;

            FilterPool {
                pool_id: p.pool_id.clone(),
                symbol: p.symbol.clone(),
                kind: p.kind,
                fee_tier_bps: p.fee_tier.get(),
                tvl_usd: p.tvl_usd,
                total_votes_aero: p.total_votes_aero,
                is_capped: p.is_capped(),
                is_tokenized_stock: is_tokenized_stock_symbol(&p.symbol),
                fee_usd,
                bribe_usd,
                latest_net_apr_pct,
                aprs_7d,
                weekday_aprs_10d,
                vote_ratio_3d,
                vote_ratio_7d,
                fee_to_tvl_1d,
                fee_accel_1d_7d,
                forty_acres_share,
                autopilot_share,
            }
        })
        .collect();

    Some(FilterDayPayload {
        as_of_day: latest.day.to_iso(),
        aero_price_usd: aero_px,
        stake_aero,
        stake_usd: stake_aero * aero_px,
        top_n: n,
        lock_days: ld,
        weekdays_ahead,
        weekend_days_ahead,
        pools,
    })
}

fn build_pool_symbols(history: &CompactedHistory) -> BTreeMap<PoolId, String> {
    let mut map = BTreeMap::new();
    for day in &history.market_days {
        for p in &day.pools {
            map.entry(p.pool_id.clone())
                .or_insert_with(|| p.symbol.clone());
        }
    }
    map
}

struct HostFilterStrategy<'a, F>
where
    F: Fn(&FilterDayPayload) -> Result<BTreeMap<PoolId, f64>, String>,
{
    voter_map: &'a BTreeMap<ObservedVoterId, Vec<FinalizedVoterDay>>,
    top_n: usize,
    lock_days: usize,
    probe_mode: bool,
    eval_fn: F,
    last_error: RefCell<Option<String>>,
}

impl<F> VotingStrategy for HostFilterStrategy<'_, F>
where
    F: Fn(&FilterDayPayload) -> Result<BTreeMap<PoolId, f64>, String>,
{
    fn vote(
        &self,
        history: &[FinalizedMarketDay],
        stake_aero: f64,
        liquidation: &LiquidationModel,
    ) -> BTreeMap<PoolId, f64> {
        if self.last_error.borrow().is_some() {
            return BTreeMap::new();
        }
        let Some(payload) = build_filter_day_payload(
            history,
            self.voter_map,
            stake_aero,
            self.top_n,
            self.lock_days,
            self.probe_mode,
            liquidation,
        ) else {
            return BTreeMap::new();
        };
        match (self.eval_fn)(&payload) {
            Ok(raw) => normalize_weights(raw),
            Err(err) => {
                *self.last_error.borrow_mut() = Some(err);
                BTreeMap::new()
            }
        }
    }
}

pub fn execute_backtest_with_callback<F>(
    history: &CompactedHistory,
    req: &WasmBacktestRequest,
    eval_fn: F,
) -> Result<BacktestApiResponse, String>
where
    F: Fn(&FilterDayPayload) -> Result<BTreeMap<PoolId, f64>, String>,
{
    let voter_map = history.voter_days_by_id();
    let tranches = NonZeroUsize::new(req.tranches.max(1)).ok_or("invalid tranches")?;
    let strategy = HostFilterStrategy {
        voter_map: &voter_map,
        top_n: req.top_n,
        lock_days: req.lock_days,
        probe_mode: req.probe_mode,
        eval_fn,
        last_error: RefCell::new(None),
    };
    let sim_cfg = SimulatedConfig {
        id: "wingman_default".to_string(),
        label: req.label.clone(),
        initial_aero: req.initial_aero,
        start_day: req.start_day,
        end_day: req.end_day,
        tranches,
        cooldown_hours: req.cooldown_hours,
        compounding: req.compounding,
        protocol_fee: req.protocol_fee,
        liquidation: req.liquidation,
        stake_lock: req.stake_lock,
        hold_if_unchanged: req.hold_if_unchanged,
    };
    let sim_res =
        evaluate_strategy(&history.market_days, &strategy, &sim_cfg).map_err(|e| e.to_string())?;
    if let Some(js_err) = strategy.last_error.into_inner() {
        return Err(js_err);
    }

    let mut observed_specs = Vec::new();
    if req.include_forty_acres {
        observed_specs.push(CompetitorSpec::Observed {
            id: "forty_acres".to_string(),
            label: "40acres (Observed)".to_string(),
            voter: ObservedVoterId::FortyAcres,
            compounding: req.compounding,
            protocol_fee: Bps::ZERO,
        });
    }
    if req.include_autopilot {
        observed_specs.push(CompetitorSpec::Observed {
            id: "autopilot".to_string(),
            label: "Autopilot (Observed)".to_string(),
            voter: ObservedVoterId::Autopilot,
            compounding: req.compounding,
            protocol_fee: Bps::ZERO,
        });
    }

    let mut competitors = vec![sim_res];
    let (start_day, end_day) = if !observed_specs.is_empty() {
        let obs_req = BacktestRequest {
            initial_aero: req.initial_aero,
            start_day: req.start_day,
            end_day: req.end_day,
            liquidation: req.liquidation,
            stake_lock: req.stake_lock,
            era: aero_autovoter_core::engine::BacktestEra::V3,
            competitors: observed_specs,
        };
        let obs_res =
            run_backtest(&history.market_days, &voter_map, &obs_req).map_err(|e| e.to_string())?;
        competitors.extend(obs_res.competitors);
        (obs_res.start_day, obs_res.end_day)
    } else {
        let s = competitors[0]
            .series
            .first()
            .map(|d| d.day)
            .ok_or("empty series")?;
        let e = competitors[0]
            .series
            .last()
            .map(|d| d.day)
            .ok_or("empty series")?;
        (s, e)
    };

    Ok(BacktestApiResponse {
        result: BacktestResult {
            start_day,
            end_day,
            competitors,
        },
        pool_symbols: build_pool_symbols(history),
    })
}

pub fn execute_recommend_with_callback<F>(
    history: &CompactedHistory,
    req: &WasmRecommendRequest,
    eval_fn: F,
) -> Result<aero_autovoter_core::policy::VoteRecommendation, String>
where
    F: Fn(&FilterDayPayload) -> Result<BTreeMap<PoolId, f64>, String>,
{
    let voter_map = history.voter_days_by_id();
    let observed_40a_apr_pct =
        if voter_map.contains_key(&ObservedVoterId::FortyAcres) && history.market_days.len() >= 2 {
            let bt_req = BacktestRequest {
                initial_aero: req.stake_aero,
                start_day: None,
                end_day: None,
                liquidation: req.liquidation,
                stake_lock: aero_autovoter_core::engine::StakeLockMode::Perpetual,
                era: aero_autovoter_core::engine::BacktestEra::V3,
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

    let strategy = HostFilterStrategy {
        voter_map: &voter_map,
        top_n: req.top_n,
        lock_days: req.lock_days,
        probe_mode: req.probe_mode,
        eval_fn,
        last_error: RefCell::new(None),
    };

    let mut display_spec = if req.probe_mode {
        default_waterfill_strategy()
    } else {
        default_strategy()
    };
    if let StrategySpec::DefaultStrategy {
        ref mut top_n,
        ref mut lock_days,
        ..
    } = display_spec
    {
        *top_n = req.top_n.max(1);
        *lock_days = req.lock_days.max(1);
    } else if let StrategySpec::WaterFillPersistent {
        ref mut lock_days, ..
    } = display_spec
    {
        *lock_days = req.lock_days.max(1);
    }

    let rec = build_vote_recommendation_with_strategy(
        &history.market_days,
        req.live_votes.as_ref(),
        &strategy,
        &display_spec,
        req.stake_aero,
        &req.current_allocations,
        &req.liquidation,
        observed_40a_apr_pct,
        Some(req.lock_days.max(1)),
    );
    if let Some(js_err) = strategy.last_error.into_inner() {
        return Err(js_err);
    }
    rec.ok_or_else(|| "unable to build vote recommendation".to_string())
}

// ---------------- WASM C-ABI EXPORTS ----------------

fn set_result(bytes: Vec<u8>) {
    RESULT_BUF.with(|b| {
        *b.borrow_mut() = bytes;
    });
}

fn set_error(msg: impl Into<String>) -> i32 {
    let payload = serde_json::json!({ "error": msg.into() });
    set_result(payload.to_string().into_bytes());
    1
}

#[unsafe(no_mangle)]
pub extern "C" fn wasm_alloc(len: usize) -> *mut u8 {
    let mut buf = Vec::<u8>::with_capacity(len);
    let ptr = buf.as_mut_ptr();
    std::mem::forget(buf);
    ptr
}

/// # Safety
/// `ptr` must have been allocated by `wasm_alloc(len)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wasm_dealloc(ptr: *mut u8, len: usize) {
    if !ptr.is_null() && len > 0 {
        // SAFETY: matches allocation created by `wasm_alloc(len)`.
        unsafe {
            let _ = Vec::from_raw_parts(ptr, 0, len);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn wasm_result_ptr() -> *const u8 {
    RESULT_BUF.with(|b| b.borrow().as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn wasm_result_len() -> usize {
    RESULT_BUF.with(|b| b.borrow().len())
}

/// # Safety
/// `(ptr, len)` must point to valid readable bytes in WASM linear memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wasm_set_callback_response(ptr: *const u8, len: usize) {
    let slice = if ptr.is_null() || len == 0 {
        &[]
    } else {
        // SAFETY: caller passes valid linear memory slice.
        unsafe { std::slice::from_raw_parts(ptr, len) }
    };
    CALLBACK_RESP.with(|cb| {
        let mut guard = cb.borrow_mut();
        guard.clear();
        guard.extend_from_slice(slice);
    });
}

/// # Safety
/// `(ptr, len)` must point to valid UTF-8 JSON bytes of `CompactedHistory`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wasm_load_snapshot(ptr: *const u8, len: usize) -> i32 {
    let slice = if ptr.is_null() || len == 0 {
        return set_error("empty snapshot payload");
    } else {
        // SAFETY: caller passes valid linear memory slice.
        unsafe { std::slice::from_raw_parts(ptr, len) }
    };
    match serde_json::from_slice::<CompactedHistory>(slice) {
        Ok(history) => {
            let days = history.market_days.len();
            let voters = history.voter_days.len();
            LOADED_HISTORY.with(|h| {
                *h.borrow_mut() = Some(history);
            });
            let ok = serde_json::json!({ "ok": true, "market_days": days, "voter_days": voters });
            set_result(ok.to_string().into_bytes());
            0
        }
        Err(err) => set_error(format!("failed to parse snapshot JSON: {err}")),
    }
}

#[cfg(target_arch = "wasm32")]
fn invoke_host_js_filter(payload: &FilterDayPayload) -> Result<BTreeMap<PoolId, f64>, String> {
    let json = serde_json::to_vec(payload).map_err(|e| format!("serialize payload: {e}"))?;
    CALLBACK_RESP.with(|cb| cb.borrow_mut().clear());
    // SAFETY: `json` stays alive for the duration of the synchronous host import call.
    let rc = unsafe { js_vote_day(json.as_ptr(), json.len()) };
    let resp_bytes = CALLBACK_RESP.with(|cb| cb.borrow().clone());
    if rc != 0 {
        let err_msg = String::from_utf8_lossy(&resp_bytes).into_owned();
        return Err(if err_msg.is_empty() {
            "JS filter execution failed".to_string()
        } else {
            err_msg
        });
    }
    serde_json::from_slice::<BTreeMap<PoolId, f64>>(&resp_bytes)
        .map_err(|e| format!("invalid weights returned by JS filter pipeline: {e}"))
}

#[cfg(not(target_arch = "wasm32"))]
fn invoke_host_js_filter(_payload: &FilterDayPayload) -> Result<BTreeMap<PoolId, f64>, String> {
    Err("js_vote_day host import is only available on wasm32".to_string())
}

/// # Safety
/// `(ptr, len)` must point to valid UTF-8 JSON bytes of `WasmBacktestRequest`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wasm_run_backtest(ptr: *const u8, len: usize) -> i32 {
    let slice = if ptr.is_null() || len == 0 {
        return set_error("empty backtest request");
    } else {
        // SAFETY: caller passes valid linear memory slice.
        unsafe { std::slice::from_raw_parts(ptr, len) }
    };
    let req: WasmBacktestRequest = match serde_json::from_slice(slice) {
        Ok(r) => r,
        Err(err) => return set_error(format!("invalid backtest request: {err}")),
    };
    LOADED_HISTORY.with(|h| {
        let guard = h.borrow();
        let Some(history) = guard.as_ref() else {
            return set_error("snapshot not loaded in WASM engine");
        };
        match execute_backtest_with_callback(history, &req, invoke_host_js_filter) {
            Ok(resp) => match serde_json::to_vec(&resp) {
                Ok(bytes) => {
                    set_result(bytes);
                    0
                }
                Err(e) => set_error(format!("serialize backtest response: {e}")),
            },
            Err(err) => set_error(err),
        }
    })
}

/// # Safety
/// `(ptr, len)` must point to valid UTF-8 JSON bytes of `WasmRecommendRequest`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wasm_build_recommendation(ptr: *const u8, len: usize) -> i32 {
    let slice = if ptr.is_null() || len == 0 {
        return set_error("empty recommendation request");
    } else {
        // SAFETY: caller passes valid linear memory slice.
        unsafe { std::slice::from_raw_parts(ptr, len) }
    };
    let req: WasmRecommendRequest = match serde_json::from_slice(slice) {
        Ok(r) => r,
        Err(err) => return set_error(format!("invalid recommendation request: {err}")),
    };
    LOADED_HISTORY.with(|h| {
        let guard = h.borrow();
        let Some(history) = guard.as_ref() else {
            return set_error("snapshot not loaded in WASM engine");
        };
        match execute_recommend_with_callback(history, &req, invoke_host_js_filter) {
            Ok(rec) => match serde_json::to_vec(&rec) {
                Ok(bytes) => {
                    set_result(bytes);
                    0
                }
                Err(e) => set_error(format!("serialize recommendation response: {e}")),
            },
            Err(err) => set_error(err),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use aero_autovoter_core::market::{ProtocolEra, SCHEMA_VERSION, TokenReward};

    fn mean(vals: &[f64]) -> f64 {
        if vals.is_empty() {
            return 0.0;
        }
        vals.iter().sum::<f64>() / (vals.len() as f64)
    }

    fn stdev(vals: &[f64]) -> f64 {
        if vals.len() < 2 {
            return 0.0;
        }
        let n = vals.len() as f64;
        let mean = vals.iter().sum::<f64>() / n;
        let var = vals.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (n - 1.0);
        var.max(0.0).sqrt()
    }

    #[test]
    fn filter_callback_pipeline_matches_native_default_strategy_exactly() {
        let p1 = PoolId::parse("0x0000000000000000000000000000000000000001").unwrap();
        let p2 = PoolId::parse("0x0000000000000000000000000000000000000002").unwrap();
        let usdc = TokenId::parse("0x833589fcd6edb6e08f4c7c32d4f71b54bda02913").unwrap();
        let weth = TokenId::parse("0x4200000000000000000000000000000000000006").unwrap();

        let start = UtcDay::parse_iso("2026-12-01").unwrap().days_since_epoch();
        let market_days: Vec<FinalizedMarketDay> = (0..12)
            .map(|k| {
                let day = UtcDay::from_unix_secs(i64::from(start + k) * 86_400);
                FinalizedMarketDay {
                    schema_version: SCHEMA_VERSION,
                    day,
                    era: ProtocolEra::V3,
                    start_block: None,
                    start_timestamp: None,
                    block_number: 70_000_000 + k as u64,
                    block_timestamp: day.end_ts() - 30,
                    duration_hours: 24.0,
                    aero_price_usd: 0.40,
                    token_quote_curves: BTreeMap::new(),
                    pools: vec![
                        PoolDayFacts {
                            pool_id: p1.clone(),
                            gauge_id: None,
                            symbol: "USDC / NVDAc (CL)".to_string(),
                            token0: usdc.clone(),
                            token1: weth.clone(),
                            kind: PoolKind::SlipstreamV3,
                            fee_tier: Bps::new(5).unwrap(),
                            tvl_usd: 500_000.0,
                            total_votes_aero: 1_000_000.0 + (k as f64) * 20_000.0,
                            aero_earning_share: None,
                            gauge_cap_votes: None,
                            rewards: vec![TokenReward {
                                token: usdc.clone(),
                                symbol: "USDC".to_string(),
                                amount: if day.is_weekend() { 150.0 } else { 420.0 },
                                spot_price_usd: 1.0,
                                source: RewardSource::TradingFee,
                            }],
                        },
                        PoolDayFacts {
                            pool_id: p2.clone(),
                            gauge_id: None,
                            symbol: "WETH / USDC (CL)".to_string(),
                            token0: weth.clone(),
                            token1: usdc.clone(),
                            kind: PoolKind::SlipstreamV3,
                            fee_tier: Bps::new(5).unwrap(),
                            tvl_usd: 2_000_000.0,
                            total_votes_aero: 1_200_000.0,
                            aero_earning_share: None,
                            gauge_cap_votes: None,
                            rewards: vec![TokenReward {
                                token: usdc.clone(),
                                symbol: "USDC".to_string(),
                                amount: 360.0,
                                spot_price_usd: 1.0,
                                source: RewardSource::TradingFee,
                            }],
                        },
                    ],
                }
            })
            .collect();

        let history = CompactedHistory {
            schema_version: SCHEMA_VERSION,
            market_days: market_days.clone(),
            voter_days: Vec::new(),
        };

        // Run native DefaultStrategy via engine::run_backtest
        let native_req = BacktestRequest {
            initial_aero: 23_000.0,
            start_day: None,
            end_day: None,
            liquidation: LiquidationModel::default(),
            stake_lock: aero_autovoter_core::engine::StakeLockMode::Perpetual,
            era: aero_autovoter_core::engine::BacktestEra::V3,
            competitors: vec![CompetitorSpec::Simulated {
                id: "native".to_string(),
                label: "Native".to_string(),
                policy: default_strategy(),
                tranches: NonZeroUsize::new(1).unwrap(),
                cooldown_hours: aero_autovoter_core::policy::DEFAULT_COOLDOWN_HOURS,
                compounding: CompoundingMode::PayoutUsdc,
                protocol_fee: Bps::ZERO,
                hold_if_unchanged: false,
            }],
        };
        let native_res = run_backtest(&market_days, &BTreeMap::new(), &native_req).unwrap();

        // Run equivalent filter callback pipeline through wasm-core
        let wasm_req = WasmBacktestRequest {
            initial_aero: 23_000.0,
            start_day: None,
            end_day: None,
            liquidation: LiquidationModel::default(),
            stake_lock: aero_autovoter_core::engine::StakeLockMode::Perpetual,
            label: "Wasm JS".to_string(),
            tranches: 1,
            cooldown_hours: aero_autovoter_core::policy::DEFAULT_COOLDOWN_HOURS,
            compounding: CompoundingMode::PayoutUsdc,
            protocol_fee: Bps::ZERO,
            top_n: 3,
            lock_days: aero_autovoter_core::policy::DEFAULT_LOCK_DAYS,
            probe_mode: false,
            hold_if_unchanged: false,
            include_forty_acres: false,
            include_autopilot: false,
        };
        let cb_res = execute_backtest_with_callback(&history, &wasm_req, |ctx| {
            let mut scored: Vec<(PoolId, f64)> = ctx
                .pools
                .iter()
                .filter(|p| p.tvl_usd >= 50_000.0 && p.total_votes_aero >= 200_000.0)
                .filter_map(|p| {
                    let capped7: Vec<f64> = p.aprs_7d.iter().map(|a| a.min(40.0)).collect();
                    if capped7.is_empty() {
                        return None;
                    }
                    let capped_wd: Vec<f64> =
                        p.weekday_aprs_10d.iter().map(|a| a.min(40.0)).collect();
                    let (base_mean, base_sd) = if p.is_tokenized_stock && capped_wd.len() >= 3 {
                        (mean(&capped_wd), stdev(&capped_wd))
                    } else {
                        (mean(&capped7), stdev(&capped7))
                    };
                    let cal_mult = if p.is_tokenized_stock {
                        (ctx.weekdays_ahead as f64 + (ctx.weekend_days_ahead as f64) * 0.5)
                            / (ctx.lock_days as f64)
                    } else {
                        1.0
                    };
                    let cv = if base_mean > 0.0 {
                        base_sd / base_mean
                    } else {
                        0.0
                    };
                    let mut score = base_mean * cal_mult * (1.0 - 0.25 * cv).max(0.0);
                    if let Some(r3) = p.vote_ratio_3d {
                        score *= (-0.20 * r3.clamp(0.25, 4.0).ln()).exp();
                    }
                    if let Some(r7) = p.vote_ratio_7d {
                        score *= (-0.15 * r7.clamp(1.0, 4.0).ln()).exp();
                    }
                    (score > 0.0).then(|| (p.pool_id.clone(), score))
                })
                .collect();
            scored.sort_by(|a, b| b.1.total_cmp(&a.1));
            scored.truncate(ctx.top_n);
            let w = 1.0 / (scored.len().max(1) as f64);
            Ok(scored.into_iter().map(|(pid, _)| (pid, w)).collect())
        })
        .unwrap();

        let m_native = &native_res.competitors[0].metrics;
        let m_wasm = &cb_res.result.competitors[0].metrics;
        assert!(
            (m_native.realized_apr_pct - m_wasm.realized_apr_pct).abs() < 1e-9,
            "expected bit-for-bit APR parity: native={}, wasm={}",
            m_native.realized_apr_pct,
            m_wasm.realized_apr_pct
        );
        assert!(
            (m_native.total_revenue_usd - m_wasm.total_revenue_usd).abs() < 1e-9,
            "expected exact revenue parity"
        );
    }
}
