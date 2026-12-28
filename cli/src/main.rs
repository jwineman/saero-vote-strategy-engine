mod output;
mod server;

use aero_autovoter_core::engine::{
    BacktestEra, BacktestRequest, BacktestResult, CompetitorSpec, CompoundingMode, run_backtest,
    run_backtest_with_eras,
};
use aero_autovoter_core::liquidation::LiquidationModel;
use aero_autovoter_core::market::ProtocolEra;
use aero_autovoter_core::policy::{
    DEFAULT_COOLDOWN_HOURS, DEFAULT_FEE_ACCEL_BETA, DEFAULT_FEE_TO_TVL_BETA, DEFAULT_LOCK_DAYS,
    DEFAULT_STAKE_AERO, NftStake, StrategySpec, assign_weights_across_nfts, build_mining_rows,
    build_vote_recommendation, recommended_scale_params, weights_to_integer_pct,
};
use aero_autovoter_core::ports::SnapshotStore;
use aero_autovoter_core::types::{Address, Bps, PoolId, UtcDay};
use aero_autovoter_core::voter::ObservedVoterId;
use aero_autovoter_indexer::calibration::{
    CalibrationFixture, CalibrationReport, audit_anomalies, verify_calibration,
};
use aero_autovoter_indexer::rpc::{RpcPool, resolve_rpc_pool};
use aero_autovoter_indexer::store::LocalFileSnapshotStore;
use aero_autovoter_indexer::sync::{
    INCENTIVE_CACHE_TTL_SECS, discover_40a_saero_token_ids, discover_v3_gauges,
    discover_wallet_saero_nfts, fetch_live_gauge_votes, fetch_live_nft_state,
    load_or_fetch_v3_incentive_programs, load_v3_gauges, sync_40a_v3_voter_day,
    sync_autopilot_v3_voter_day, sync_v3_market_day, sync_v3_market_day_adaptive,
};
use aero_autovoter_indexer::sync_v2::{
    DEFAULT_V2_DISCOVERY_MIN_VOTES, V2EpochCache, discover_v2_gauges, fetch_v2_epoch_cache,
    load_v2_gauges, sync_v2_market_day, v2_epoch_start,
};
use clap::{Parser, Subcommand};
use output::{OutputFormat, OutputFormatArgs, format_structured};
use serde::Serialize;
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Wait 10 minutes past UTC midnight before attempting to index a newly closed UTC day.
const FINALIZATION_BUFFER_SECS: i64 = 600;

#[derive(Parser)]
#[command(
    name = "aero-autovoter",
    about = "Immutable local Aerodrome veAERO/sAERO autovoter backtester & verifier"
)]
struct Cli {
    /// Directory holding append-only immutable snapshots (market/, voter/, index/)
    #[arg(long, default_value = "data")]
    data_dir: PathBuf,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Discover Aerodrome V3 gauges on Base and cache in registry/v3_gauges.json
    DiscoverGauges {
        #[arg(long, default_value_t = 0.0)]
        min_votes: f64,
    },
    /// Discover legacy Aerodrome V2 gauges across start/mid/end snapshots in registry/v2_gauges.json
    DiscoverV2Gauges {
        #[arg(long, default_value = "2026-04-20")]
        from: String,
        #[arg(long, default_value = "2026-10-20")]
        to: String,
        #[arg(long, default_value_t = DEFAULT_V2_DISCOVERY_MIN_VOTES)]
        min_votes: f64,
    },
    /// Index one finalized legacy V2 UTC day into market/v2/ and rebuild compacted_v2.json
    SyncV2Day {
        #[arg(long)]
        date: String,
    },
    /// Backfill a range of finalized legacy V2 UTC days (epoch-cached) into compacted_v2.json
    BackfillV2 {
        #[arg(long)]
        from: String,
        #[arg(long)]
        to: String,
    },
    /// Index one finalized V3 UTC day (YYYY-MM-DD) from Base archive RPC into immutable storage
    SyncDay {
        #[arg(long)]
        date: String,
        /// Emit adaptive 3h slices on surge days (peak 3h fee >= 1.5x median) instead of 1 x 24h day
        #[arg(long, default_value_t = false)]
        adaptive: bool,
    },
    /// Index 40acres's historical on-chain V3 allocations for one finalized UTC day
    SyncVoterDay {
        #[arg(long)]
        date: String,
    },
    /// Index Aero's official public Autopilot Relays (sAERO Maxi + USDC Maxi) daily across a range
    SyncAutopilot {
        #[arg(long)]
        from: String,
        #[arg(long)]
        to: String,
    },
    /// Backfill a range of finalized V3 UTC days (inclusive) and rebuild compacted index
    Backfill {
        #[arg(long)]
        from: String,
        #[arg(long)]
        to: String,
        /// Optional cadence (in days) to also index 40acres on-chain V3 allocations (e.g. 3 or 7)
        #[arg(long)]
        voter_every_days: Option<usize>,
    },
    /// Hydrate per-day immutable blobs under market/ & voter/ from index/compacted_v1.json
    Hydrate,
    /// Catch up all missing finalized UTC days (market + 40acres + Autopilot) through yesterday
    SyncLatest {
        /// Optional override start date (YYYY-MM-DD); defaults to day after latest indexed market day
        #[arg(long)]
        from: Option<String>,
        /// Maximum number of finalized days to index in a single run
        #[arg(long, default_value_t = 14)]
        max_days: usize,
        /// Skip refreshing registry/v3_gauges.json before syncing new days
        #[arg(long, default_value_t = false)]
        skip_discover_gauges: bool,
    },
    /// Run a multi-competitor backtest (Simulated strategies + Observed benchmarks)
    Backtest {
        #[arg(long, default_value_t = 10_000.0)]
        initial_aero: f64,
        /// Disable AMM slippage & gas (compare Gross vs Net live with zero re-indexing)
        #[arg(long, default_value_t = false)]
        gross: bool,
        /// Allocation Cooldown in hours (defaults to protocol ~47h)
        #[arg(long, default_value_t = DEFAULT_COOLDOWN_HOURS)]
        cooldown_hours: u32,
        /// Keep unlocked tranches out of cooldown when target weights are unchanged
        #[arg(long, default_value_t = false)]
        hold_if_unchanged: bool,
        /// Fixed-term sAERO remaining lock days at start (omitted = Perpetual 1:1 stake)
        #[arg(long)]
        fixed_term_days: Option<f64>,
        /// Protocol era corpus to evaluate (`v3`, `v2`, or `all` stitched sequentially)
        #[arg(long, default_value = "v3")]
        era: String,
        /// Optional evaluation start date (YYYY-MM-DD)
        #[arg(long)]
        start_day: Option<String>,
        /// Optional evaluation end date (YYYY-MM-DD)
        #[arg(long)]
        end_day: Option<String>,
        /// Optional path to a raw core `BacktestRequest` JSON file (or `-` for stdin),
        /// providing 1:1 parity with `POST /api/backtest`
        #[arg(long)]
        request_json: Option<String>,
        #[command(flatten)]
        output: OutputFormatArgs,
    },
    /// Layer 3 Verification: compare Observed voter APRs against a ground-truth fixture
    Verify {
        #[arg(long, default_value = "fixtures/ground_truth_40a.json")]
        fixture: PathBuf,
        #[command(flatten)]
        output: OutputFormatArgs,
    },
    /// Report corpus health and finalized day range (parity with GET /api/health)
    Health {
        #[command(flatten)]
        output: OutputFormatArgs,
    },
    /// List latest finalized pools sorted by total votes (parity with GET /api/pools)
    Pools {
        #[command(flatten)]
        output: OutputFormatArgs,
    },
    /// Export engineered pool signal rows (parity with GET /api/mining/pools)
    MiningPools {
        #[arg(long, default_value_t = DEFAULT_STAKE_AERO)]
        stake_aero: f64,
        #[command(flatten)]
        output: OutputFormatArgs,
    },
    /// Layer 4 Verification: scan immutable snapshots for illiquid-token & price anomalies
    Audit {
        #[command(flatten)]
        output: OutputFormatArgs,
    },
    /// Rebuild compacted index/compacted_v1.json from all immutable per-day blobs
    RebuildIndex,
    /// Start local read-only HTTP API server for the React frontend
    Serve {
        #[arg(long, default_value_t = 8790)]
        port: u16,
    },
    /// Recommend optimal live V3 gauge votes for one or more sAERO NFTs (or a wallet address)
    Recommend {
        /// Single sAERO NFT tokenId on Base (queries live voting power & current allocations)
        #[arg(long)]
        nft_id: Option<u64>,
        /// Multiple sAERO NFT tokenIds on Base (comma-separated, e.g. --nft-ids 101,202,303)
        #[arg(long, value_delimiter = ',')]
        nft_ids: Vec<u64>,
        /// Wallet address on Base (auto-discovers all owned & 40acres-custodied sAERO NFTs)
        #[arg(long)]
        wallet: Option<String>,
        /// Optional manual voting power (sAERO) if no NFT/wallet is passed or --offline is set
        #[arg(long)]
        stake_aero: Option<f64>,
        /// Skip live Base RPC calls and score purely from local finalized snapshots
        #[arg(long, default_value_t = false)]
        offline: bool,
        /// Number of top pools to split votes across (default: auto by USD stack size)
        #[arg(long)]
        top_n: Option<usize>,
        /// Trailing lookback window in days
        #[arg(long, default_value_t = 7)]
        lookback_days: usize,
        /// 3-day vote-flow crowding fade exponent beta
        #[arg(long, default_value_t = 0.20)]
        vote_flow_beta: f64,
        #[command(flatten)]
        output: OutputFormatArgs,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    let mut store = LocalFileSnapshotStore::new(&cli.data_dir);

    match cli.command {
        Commands::DiscoverGauges { min_votes } => {
            let rpc = RpcPool::new(resolve_rpc_pool())?;
            println!(
                "Discovering active V3 gauges (min_votes >= {min_votes:.0}) across {} RPCs...",
                rpc.endpoint_count()
            );
            let entries = discover_v3_gauges(&rpc, &cli.data_dir, min_votes).await?;
            println!(
                "Cached {} V3 gauges in {}/registry/v3_gauges.json.",
                entries.len(),
                cli.data_dir.display()
            );
            Ok(ExitCode::SUCCESS)
        }
        Commands::DiscoverV2Gauges {
            from,
            to,
            min_votes,
        } => {
            let start = UtcDay::parse_iso(&from)?;
            let end = UtcDay::parse_iso(&to)?;
            let rpc = RpcPool::new(resolve_rpc_pool())?;
            println!(
                "Discovering legacy Aerodrome V2 gauges across {from}..{to} (min_votes={min_votes:.0})..."
            );
            let entries = discover_v2_gauges(&rpc, &cli.data_dir, start, end, min_votes).await?;
            println!(
                "Cached {} V2 gauges in {}/registry/v2_gauges.json.",
                entries.len(),
                cli.data_dir.display()
            );
            Ok(ExitCode::SUCCESS)
        }
        Commands::SyncV2Day { date } => {
            let day = UtcDay::parse_iso(&date)?;
            let rpc = RpcPool::new(resolve_rpc_pool())?;
            let gauges = load_v2_gauges(&cli.data_dir)?;
            let epoch_start = v2_epoch_start(day.start_ts());
            let ep_cache = fetch_v2_epoch_cache(&rpc, &gauges, epoch_start).await?;
            let snap = sync_v2_market_day(&rpc, &mut store, &gauges, &ep_cache, day).await?;
            store.rebuild_compacted_index_v2()?;
            let fees_usd: f64 = snap.pools.iter().map(|p| p.fee_stream_usd()).sum();
            let bribes_usd: f64 = snap
                .pools
                .iter()
                .map(|p| (p.gross_revenue_usd() - p.fee_stream_usd()).max(0.0))
                .sum();
            println!(
                "Synced V2 {} | block={} | pools={} | fees(1/7)=${fees_usd:.2} | bribes(1/7)=${bribes_usd:.2} | AERO=${:.4}",
                snap.day.to_iso(),
                snap.block_number,
                snap.pools.len(),
                snap.aero_price_usd
            );
            Ok(ExitCode::SUCCESS)
        }
        Commands::BackfillV2 { from, to } => {
            let start = UtcDay::parse_iso(&from)?;
            let end = UtcDay::parse_iso(&to)?;
            let mut days: Vec<UtcDay> = Vec::new();
            let mut d = start;
            while d <= end {
                days.push(d);
                d = d.next_day();
            }
            let rpc = RpcPool::new(resolve_rpc_pool())?;
            let gauges = load_v2_gauges(&cli.data_dir)?;
            let total_days = days.len();
            let started_at = Instant::now();
            let mut cached_epoch: Option<V2EpochCache> = None;

            println!(
                "Backfill V2 {from}..{to}: {total_days} days across {} V2 gauges & {} RPCs...",
                gauges.len(),
                rpc.endpoint_count()
            );
            let _ = io::stdout().flush();

            for (idx, cur) in days.into_iter().enumerate() {
                let day_start = Instant::now();
                let was_cached = store.get_market_day(ProtocolEra::LegacyV2, cur)?.is_some();
                let ep_start = v2_epoch_start(cur.start_ts());
                if !was_cached
                    && cached_epoch
                        .as_ref()
                        .is_none_or(|c| c.epoch_start != ep_start)
                {
                    cached_epoch = Some(fetch_v2_epoch_cache(&rpc, &gauges, ep_start).await?);
                }
                let snap = if was_cached {
                    store
                        .get_market_day(ProtocolEra::LegacyV2, cur)?
                        .ok_or("cached V2 day disappeared")?
                } else {
                    let ep = cached_epoch.as_ref().ok_or("missing V2 epoch cache")?;
                    sync_v2_market_day(&rpc, &mut store, &gauges, ep, cur).await?
                };
                let fees_usd: f64 = snap.pools.iter().map(|p| p.fee_stream_usd()).sum();
                let bribes_usd: f64 = snap
                    .pools
                    .iter()
                    .map(|p| (p.gross_revenue_usd() - p.fee_stream_usd()).max(0.0))
                    .sum();
                let status = if was_cached {
                    "cached".to_string()
                } else {
                    format!("{:.1}s", day_start.elapsed().as_secs_f64())
                };
                println!(
                    "  [{}/{total_days}] V2 {} ({status}) | pools={} | fees=${fees_usd:.0} | bribes(1/7)=${bribes_usd:.0} | AERO=${:.4}",
                    idx + 1,
                    snap.day.to_iso(),
                    snap.pools.len(),
                    snap.aero_price_usd
                );
                let _ = io::stdout().flush();
            }
            let compacted = store.rebuild_compacted_index_v2()?;
            println!(
                "Backfill V2 complete in {}: {} legacy V2 days indexed in compacted_v2.json.",
                format_duration_hms(started_at.elapsed().as_secs()),
                compacted.market_days.len()
            );
            Ok(ExitCode::SUCCESS)
        }
        Commands::SyncDay { date, adaptive } => {
            let day = UtcDay::parse_iso(&date)?;
            let rpc = RpcPool::new(resolve_rpc_pool())?;
            let gauges = load_v3_gauges(&cli.data_dir)?;
            let incentives = load_or_fetch_v3_incentive_programs(
                &rpc,
                &cli.data_dir,
                &gauges,
                INCENTIVE_CACHE_TTL_SECS,
            )
            .await?;
            let snaps =
                sync_v3_market_day_adaptive(&rpc, &mut store, &gauges, &incentives, day, adaptive)
                    .await?;
            store.rebuild_compacted_index()?;
            let gross_usd: f64 = snaps
                .iter()
                .flat_map(|s| s.pools.iter())
                .map(|p| p.gross_revenue_usd())
                .sum();
            let last = snaps.last().ok_or("no intervals returned")?;
            println!(
                "Synced {} ({} interval{}): last_block={}, pools={}, gross_rev=${gross_usd:.2}, AERO=${:.4} ({} bribe programs)",
                last.day.to_iso(),
                snaps.len(),
                if snaps.len() == 1 { "" } else { "s" },
                last.block_number,
                last.pools.len(),
                last.aero_price_usd,
                incentives.len()
            );
            Ok(ExitCode::SUCCESS)
        }
        Commands::SyncVoterDay { date } => {
            let day = UtcDay::parse_iso(&date)?;
            let rpc = RpcPool::new(resolve_rpc_pool())?;
            let gauges = load_v3_gauges(&cli.data_dir)?;
            println!(
                "Discovering 40acres sAERO tokenIds & syncing {} at historical archive block...",
                day.to_iso()
            );
            let voter_day = sync_40a_v3_voter_day(&rpc, &mut store, &gauges, &[], day).await?;
            store.rebuild_compacted_index()?;
            println!(
                "Synced 40acres {}: block={}, allocated={:.0} AERO across {} pools",
                voter_day.day.to_iso(),
                voter_day.block_number,
                voter_day.total_allocated_aero,
                voter_day.weights.len()
            );
            Ok(ExitCode::SUCCESS)
        }
        Commands::SyncAutopilot { from, to } => {
            let start = UtcDay::parse_iso(&from)?;
            let end = UtcDay::parse_iso(&to)?;
            let rpc = RpcPool::new(resolve_rpc_pool())?;
            let gauges = load_v3_gauges(&cli.data_dir)?;
            let mut cur = start;
            let mut synced = 0usize;
            while cur <= end {
                match sync_autopilot_v3_voter_day(&rpc, &mut store, &gauges, cur).await {
                    Ok(vd) => {
                        println!(
                            "  [autopilot] {} | block={} | alloc={:.0} AERO across {} pools",
                            vd.day.to_iso(),
                            vd.block_number,
                            vd.total_allocated_aero,
                            vd.weights.len()
                        );
                        synced += 1;
                    }
                    Err(aero_autovoter_indexer::sync::SyncError::MissingData(msg)) => {
                        println!("  [autopilot] {} | skipped ({msg})", cur.to_iso());
                    }
                    Err(e) => return Err(Box::new(e)),
                }
                cur = cur.next_day();
            }
            store.rebuild_compacted_index()?;
            println!("Autopilot sync complete: {synced} finalized V3 voter days indexed.");
            Ok(ExitCode::SUCCESS)
        }
        Commands::Backfill {
            from,
            to,
            voter_every_days,
        } => {
            let start = UtcDay::parse_iso(&from)?;
            let end = UtcDay::parse_iso(&to)?;
            let mut days: Vec<UtcDay> = Vec::new();
            let mut d = start;
            while d <= end {
                days.push(d);
                d = d.next_day();
            }
            let total_days = days.len();
            let pending_fresh_total = days
                .iter()
                .filter(|&&day| {
                    store
                        .get_market_day(ProtocolEra::V3, day)
                        .ok()
                        .flatten()
                        .is_none()
                })
                .count();

            let rpc = RpcPool::new(resolve_rpc_pool())?;
            let gauges = load_v3_gauges(&cli.data_dir)?;
            println!(
                "Backfill {from} .. {to}: {total_days} total days ({pending_fresh_total} to sync, {} cached) across {} gauges & {} RPCs...",
                total_days.saturating_sub(pending_fresh_total),
                gauges.len(),
                rpc.endpoint_count()
            );
            let _ = io::stdout().flush();

            let incentives = load_or_fetch_v3_incentive_programs(
                &rpc,
                &cli.data_dir,
                &gauges,
                INCENTIVE_CACHE_TTL_SECS,
            )
            .await?;
            println!(
                "Loaded {} on-chain V3 bribe incentive programs.",
                incentives.len()
            );
            let _ = io::stdout().flush();

            let token_ids = if voter_every_days.is_some() {
                discover_40a_saero_token_ids(&rpc).await?
            } else {
                Vec::new()
            };

            let started_at = Instant::now();
            let mut fresh_done = 0usize;
            let mut fresh_secs_sum = 0.0_f64;

            for (idx, cur) in days.into_iter().enumerate() {
                let day_num = idx + 1;
                let was_cached = store.get_market_day(ProtocolEra::V3, cur)?.is_some();
                if !was_cached {
                    println!(
                        "  [{day_num}/{total_days}] Syncing {} (fresh {}/{pending_fresh_total})...",
                        cur.to_iso(),
                        fresh_done + 1
                    );
                    let _ = io::stdout().flush();
                }

                let day_start = Instant::now();
                let snap = sync_v3_market_day(&rpc, &mut store, &gauges, &incentives, cur).await?;
                let day_secs = day_start.elapsed().as_secs_f64();
                let gross_usd: f64 = snap.pools.iter().map(|p| p.gross_revenue_usd()).sum();

                if !was_cached {
                    fresh_done += 1;
                    fresh_secs_sum += day_secs;
                }
                let pct = (day_num as f64 / total_days.max(1) as f64) * 100.0;
                let elapsed_str = format_duration_hms(started_at.elapsed().as_secs());
                let remaining_fresh = pending_fresh_total.saturating_sub(fresh_done);
                let eta_str = if remaining_fresh == 0 {
                    "0s".to_string()
                } else if fresh_done > 0 {
                    let avg = fresh_secs_sum / (fresh_done as f64);
                    format_duration_hms((avg * remaining_fresh as f64).round() as u64)
                } else {
                    "estimating...".to_string()
                };
                let status_tag = if was_cached {
                    "cached".to_string()
                } else {
                    format!("{day_secs:.1}s")
                };

                println!(
                    "  [{day_num}/{total_days} | {pct:5.1}%] {} ({status_tag}) | block={} | pools={} | quotes={} | gross_rev=${gross_usd:.2} | AERO=${:.4} | elapsed={elapsed_str} | ETA ~{eta_str}",
                    snap.day.to_iso(),
                    snap.block_number,
                    snap.pools.len(),
                    snap.token_quote_curves.len(),
                    snap.aero_price_usd
                );
                let _ = io::stdout().flush();

                if let Some(cadence) = voter_every_days
                    && cadence > 0
                    && idx.is_multiple_of(cadence)
                {
                    let vd =
                        sync_40a_v3_voter_day(&rpc, &mut store, &gauges, &token_ids, cur).await?;
                    println!(
                        "    [40a] alloc={:.0} AERO across {} pools",
                        vd.total_allocated_aero,
                        vd.weights.len()
                    );
                    let _ = io::stdout().flush();
                }
            }
            store.rebuild_compacted_index()?;
            println!(
                "Backfill complete: {total_days} finalized V3 days ({fresh_done} newly synced) in {}.",
                format_duration_hms(started_at.elapsed().as_secs())
            );
            let _ = io::stdout().flush();
            Ok(ExitCode::SUCCESS)
        }
        Commands::RebuildIndex => {
            let compacted = store.rebuild_compacted_index()?;
            println!(
                "Rebuilt compacted index: {} market days, {} observed voters.",
                compacted.market_days.len(),
                compacted.voter_days.len()
            );
            Ok(ExitCode::SUCCESS)
        }
        Commands::Hydrate => {
            let stats = store.hydrate_from_compacted()?;
            println!(
                "Hydrated snapshot store from index/compacted_v1.json: {} market days written ({} existing), {} voter days written ({} existing).",
                stats.market_written,
                stats.market_existing,
                stats.voter_written,
                stats.voter_existing
            );
            Ok(ExitCode::SUCCESS)
        }
        Commands::SyncLatest {
            from,
            max_days,
            skip_discover_gauges,
        } => {
            let hydration = store.hydrate_from_compacted()?;
            if hydration.market_written > 0 || hydration.voter_written > 0 {
                println!(
                    "Hydrated {} market days and {} voter days from index/compacted_v1.json.",
                    hydration.market_written, hydration.voter_written
                );
            }

            let existing = store.load_compacted()?;
            let prev_market_days = existing.market_days.len();
            let prev_voter_days = existing.voter_days.len();
            let latest_indexed = existing.market_days.last().map(|d| d.day);

            let explicit_from = from.as_deref().map(UtcDay::parse_iso).transpose()?;
            let now_ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|e| format!("system clock before UNIX epoch: {e}"))?
                .as_secs() as i64;
            let days = compute_catchup_days(latest_indexed, explicit_from, now_ts, max_days)?;

            let rpc = RpcPool::new(resolve_rpc_pool())?;
            let gauges = if skip_discover_gauges {
                load_v3_gauges(&cli.data_dir)?
            } else {
                println!(
                    "Refreshing active V3 gauge registry across {} RPCs...",
                    rpc.endpoint_count()
                );
                let _ = io::stdout().flush();
                let entries = discover_v3_gauges(&rpc, &cli.data_dir, 0.0).await?;
                println!(
                    "Cached {} V3 gauges in {}/registry/v3_gauges.json.",
                    entries.len(),
                    cli.data_dir.display()
                );
                entries
            };

            if days.is_empty() {
                let latest_str = latest_indexed
                    .map(UtcDay::to_iso)
                    .unwrap_or_else(|| "n/a".to_string());
                println!(
                    "Already up to date through {latest_str} ({prev_market_days} market days, {prev_voter_days} voter days)."
                );
                return Ok(ExitCode::SUCCESS);
            }

            let first_day = days[0].to_iso();
            let last_day = days[days.len() - 1].to_iso();
            println!(
                "Catching up {} finalized UTC day(s) ({first_day} .. {last_day}) across {} gauges & {} RPCs...",
                days.len(),
                gauges.len(),
                rpc.endpoint_count()
            );
            let _ = io::stdout().flush();

            let incentives = load_or_fetch_v3_incentive_programs(
                &rpc,
                &cli.data_dir,
                &gauges,
                INCENTIVE_CACHE_TTL_SECS,
            )
            .await?;
            println!(
                "Loaded {} on-chain V3 bribe incentive programs.",
                incentives.len()
            );
            let _ = io::stdout().flush();

            let fallback_40a_ids = discover_40a_saero_token_ids(&rpc).await.unwrap_or_default();
            let started_at = Instant::now();

            for (idx, cur) in days.iter().copied().enumerate() {
                let day_start = Instant::now();
                let snap = sync_v3_market_day(&rpc, &mut store, &gauges, &incentives, cur).await?;
                let gross_usd: f64 = snap.pools.iter().map(|p| p.gross_revenue_usd()).sum();
                println!(
                    "  [{}/{}] {} ({:.1}s) | block={} | pools={} | quotes={} | gross_rev=${gross_usd:.2} | AERO=${:.4}",
                    idx + 1,
                    days.len(),
                    snap.day.to_iso(),
                    day_start.elapsed().as_secs_f64(),
                    snap.block_number,
                    snap.pools.len(),
                    snap.token_quote_curves.len(),
                    snap.aero_price_usd
                );

                match sync_40a_v3_voter_day(&rpc, &mut store, &gauges, &fallback_40a_ids, cur).await
                {
                    Ok(vd) => println!(
                        "    [40acres]   alloc={:.0} AERO across {} pools",
                        vd.total_allocated_aero,
                        vd.weights.len()
                    ),
                    Err(aero_autovoter_indexer::sync::SyncError::MissingData(msg)) => {
                        println!("    [40acres]   skipped ({msg})");
                    }
                    Err(e) => return Err(Box::new(e)),
                }

                match sync_autopilot_v3_voter_day(&rpc, &mut store, &gauges, cur).await {
                    Ok(vd) => println!(
                        "    [autopilot] alloc={:.0} AERO across {} pools",
                        vd.total_allocated_aero,
                        vd.weights.len()
                    ),
                    Err(aero_autovoter_indexer::sync::SyncError::MissingData(msg)) => {
                        println!("    [autopilot] skipped ({msg})");
                    }
                    Err(e) => return Err(Box::new(e)),
                }
                let _ = io::stdout().flush();
            }

            let rebuilt = store.rebuild_compacted_index()?;
            if rebuilt.market_days.len() < prev_market_days
                || rebuilt.voter_days.len() < prev_voter_days
            {
                return Err(format!(
                    "safety abort: rebuilt compacted index shrank (market {} -> {}, voter {} -> {})",
                    prev_market_days,
                    rebuilt.market_days.len(),
                    prev_voter_days,
                    rebuilt.voter_days.len()
                )
                .into());
            }

            println!(
                "Sync-latest complete in {}: {} market days (+{}), {} voter days (+{}).",
                format_duration_hms(started_at.elapsed().as_secs()),
                rebuilt.market_days.len(),
                rebuilt.market_days.len().saturating_sub(prev_market_days),
                rebuilt.voter_days.len(),
                rebuilt.voter_days.len().saturating_sub(prev_voter_days),
            );
            Ok(ExitCode::SUCCESS)
        }
        Commands::Serve { port } => {
            let app = server::build_router(server::AppState {
                data_dir: cli.data_dir,
            });
            let addr = SocketAddr::from(([127, 0, 0, 1], port));
            let listener = tokio::net::TcpListener::bind(addr).await?;
            println!("aero-autovoter API listening on http://{addr}");
            axum::serve(listener, app).await?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Health { output } => {
            let history = store.load_compacted()?;
            let summary = history.health_summary();
            match output.format() {
                OutputFormat::Text => {
                    println!(
                        "status={} | market_days={} | voter_days={} | range={}..{} | voters={}",
                        summary.status,
                        summary.market_days,
                        summary.voter_days,
                        summary.start_date.as_deref().unwrap_or("—"),
                        summary.end_date.as_deref().unwrap_or("—"),
                        summary
                            .observed_voters
                            .iter()
                            .map(|v| format!("{v:?}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                }
                fmt @ (OutputFormat::Json | OutputFormat::Xml) => {
                    println!("{}", format_structured(&summary, "health", fmt)?);
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Pools { output } => {
            let history = store.load_compacted()?;
            let items = history.pool_catalog();
            match output.format() {
                OutputFormat::Text => {
                    println!("Latest finalized pools ({}):", items.len());
                    for p in &items {
                        println!(
                            "  {:24} | votes {:10.2}M | TVL ${:11.0} | {}",
                            p.symbol,
                            p.total_votes_aero / 1e6,
                            p.tvl_usd,
                            p.pool_id.as_str()
                        );
                    }
                }
                fmt @ (OutputFormat::Json | OutputFormat::Xml) => {
                    println!("{}", format_structured(&items, "pools", fmt)?);
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::MiningPools { stake_aero, output } => {
            let history = store.load_compacted()?;
            let voter_map = history.voter_days_by_id();
            let rows = build_mining_rows(
                &history.market_days,
                &voter_map,
                stake_aero.max(1.0),
                &LiquidationModel::default(),
            );
            match output.format() {
                OutputFormat::Text => {
                    println!("Pool mining signals ({} pools):", rows.len());
                    for r in rows.iter().take(20) {
                        println!(
                            "  {:24} | 1d {:6.2}% | 7d med {:6.2}% | sd {:5.2}% | TVL ${:10.0} | 40a {:5.1}%",
                            r.symbol,
                            r.latest_net_apr_pct,
                            r.median_7d_net_apr_pct,
                            r.apr_7d_stdev_pct,
                            r.tvl_usd,
                            r.forty_acres_weight_pct
                        );
                    }
                }
                fmt @ (OutputFormat::Json | OutputFormat::Xml) => {
                    println!("{}", format_structured(&rows, "mining_pools", fmt)?);
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Audit { output } => {
            let history = store.load_compacted()?;
            let report = audit_anomalies(&history);
            match output.format() {
                OutputFormat::Text => {
                    println!(
                        "Audited {} finalized market days: {} findings.",
                        report.days_scanned,
                        report.findings.len()
                    );
                    for finding in &report.findings {
                        println!("  - {}", serde_json::to_string(finding)?);
                    }
                }
                fmt @ (OutputFormat::Json | OutputFormat::Xml) => {
                    println!("{}", format_structured(&report, "audit", fmt)?);
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Verify { fixture, output } => {
            let history = store.load_compacted()?;
            let raw = fs::read_to_string(&fixture)?;
            let parsed: CalibrationFixture = serde_json::from_str(&raw)?;
            let report = verify_calibration(&history, &parsed, &LiquidationModel::default());
            match output.format() {
                OutputFormat::Text => {
                    println!(
                        "Calibration {}: MAE={:.2}% (max <= {:.2}%), MaxWeekDrift={:.2}% (max <= {:.2}%)",
                        if report.passed { "PASSED" } else { "FAILED" },
                        report.mae_pct,
                        parsed.max_mae_pct,
                        report.max_abs_error_pct,
                        parsed.max_week_drift_pct
                    );
                    for w in &report.weeks {
                        match (w.actual_apr_pct, w.abs_error_pct) {
                            (Some(act), Some(err)) => println!(
                                "  {:12} | expected {:6.2}% | actual {:6.2}% | diff {:5.2}% ({}d)",
                                w.label, w.expected_apr_pct, act, err, w.days_matched
                            ),
                            _ => println!(
                                "  {:12} | expected {:6.2}% | NO DATA",
                                w.label, w.expected_apr_pct
                            ),
                        }
                    }
                }
                fmt @ (OutputFormat::Json | OutputFormat::Xml) => {
                    #[derive(Serialize)]
                    struct VerifyCliOutput<'a> {
                        fixture: String,
                        voter: &'a ObservedVoterId,
                        max_mae_pct: f64,
                        max_week_drift_pct: f64,
                        #[serde(flatten)]
                        report: &'a CalibrationReport,
                    }
                    let payload = VerifyCliOutput {
                        fixture: fixture.display().to_string(),
                        voter: &parsed.voter,
                        max_mae_pct: parsed.max_mae_pct,
                        max_week_drift_pct: parsed.max_week_drift_pct,
                        report: &report,
                    };
                    println!("{}", format_structured(&payload, "verification", fmt)?);
                }
            }
            Ok(if report.passed {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        Commands::Backtest {
            initial_aero,
            gross,
            cooldown_hours,
            hold_if_unchanged,
            fixed_term_days,
            era,
            start_day,
            end_day,
            request_json,
            output,
        } => {
            let history = store.load_compacted()?;
            let req = if let Some(src) = request_json {
                let raw = if src == "-" {
                    let mut buf = String::new();
                    std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf)?;
                    buf
                } else {
                    std::fs::read_to_string(&src)?
                };
                serde_json::from_str::<BacktestRequest>(&raw)?
            } else {
                let liquidation = if gross {
                    LiquidationModel::gross()
                } else {
                    LiquidationModel::default()
                };
                let start = start_day
                    .as_deref()
                    .map(UtcDay::parse_iso)
                    .transpose()
                    .map_err(|e| format!("invalid --start-day: {e}"))?;
                let end = end_day
                    .as_deref()
                    .map(UtcDay::parse_iso)
                    .transpose()
                    .map_err(|e| format!("invalid --end-day: {e}"))?;
                let stake_lock = match fixed_term_days {
                    Some(rem) if rem.is_finite() && rem >= 0.0 => {
                        aero_autovoter_core::engine::StakeLockMode::FixedTerm {
                            remaining_days_at_start: rem,
                        }
                    }
                    Some(rem) => {
                        return Err(
                            format!("invalid --fixed-term-days: {rem} (must be >= 0)").into()
                        );
                    }
                    None => aero_autovoter_core::engine::StakeLockMode::Perpetual,
                };
                let cd_hours = cooldown_hours.max(1);
                let lock_days = (cd_hours as usize).div_ceil(24).max(1);
                let parsed_era = match era.to_ascii_lowercase().as_str() {
                    "v3" => BacktestEra::V3,
                    "v2" => BacktestEra::V2,
                    "all" => BacktestEra::All,
                    other => {
                        return Err(
                            format!("invalid --era: {other} (expected v3, v2, or all)").into()
                        );
                    }
                };
                let (auto_top_n, auto_tranches) = recommended_scale_params(initial_aero);
                BacktestRequest {
                    initial_aero,
                    start_day: start,
                    end_day: end,
                    liquidation,
                    stake_lock,
                    era: parsed_era,
                    competitors: vec![
                        CompetitorSpec::Simulated {
                            id: "wingman_v2_pure".to_string(),
                            label: format!("Wingman V2 Pure (Top {auto_top_n}, {auto_tranches}T)"),
                            policy: StrategySpec::DefaultStrategy {
                                top_n: auto_top_n,
                                lookback_days: 7,
                                apr_cap_pct: 40.0,
                                vol_penalty: 0.25,
                                vote_flow_beta: 0.20,
                                vote_flow_7d_inflow_beta: 0.15,
                                calendar_stock_haircut: 0.50,
                                lock_days,
                                min_tvl_usd: 50_000.0,
                                min_votes_aero: 200_000.0,
                                fee_to_tvl_beta: DEFAULT_FEE_TO_TVL_BETA,
                                fee_accel_beta: DEFAULT_FEE_ACCEL_BETA,
                            },
                            tranches: NonZeroUsize::new(auto_tranches).ok_or("invalid tranches")?,
                            cooldown_hours: cd_hours,
                            compounding: CompoundingMode::PayoutUsdc,
                            protocol_fee: Bps::ZERO,
                            hold_if_unchanged,
                        },
                        CompetitorSpec::Simulated {
                            id: "wingman_v2_waterfill".to_string(),
                            label: format!("Wingman WaterFill ({auto_tranches}T)"),
                            policy: StrategySpec::WaterFillPersistent {
                                lookback_days: 7,
                                apr_cap_pct: 40.0,
                                vol_penalty: 0.25,
                                vote_flow_beta: 0.20,
                                vote_flow_7d_inflow_beta: 0.15,
                                calendar_stock_haircut: 0.50,
                                lock_days,
                                min_tvl_usd: 50_000.0,
                                min_votes_aero: 200_000.0,
                                max_weight_per_pool: 0.34,
                                min_weight: 0.015,
                                max_pools: 25,
                                fee_to_tvl_beta: DEFAULT_FEE_TO_TVL_BETA,
                                fee_accel_beta: DEFAULT_FEE_ACCEL_BETA,
                            },
                            tranches: NonZeroUsize::new(auto_tranches).ok_or("invalid tranches")?,
                            cooldown_hours: cd_hours,
                            compounding: CompoundingMode::PayoutUsdc,
                            protocol_fee: Bps::ZERO,
                            hold_if_unchanged,
                        },
                        CompetitorSpec::Observed {
                            id: "forty_acres".to_string(),
                            label: "40acres (Observed On-Chain)".to_string(),
                            voter: ObservedVoterId::FortyAcres,
                            compounding: CompoundingMode::PayoutUsdc,
                            protocol_fee: Bps::ZERO,
                        },
                        CompetitorSpec::Observed {
                            id: "autopilot".to_string(),
                            label: "Autopilot (Observed On-Chain)".to_string(),
                            voter: ObservedVoterId::Autopilot,
                            compounding: CompoundingMode::PayoutUsdc,
                            protocol_fee: Bps::ZERO,
                        },
                    ],
                }
            };
            let is_gross =
                !req.liquidation.apply_amm_slippage && req.liquidation.gas_per_claim_usd <= 0.0;
            let v2_history = if matches!(req.era, BacktestEra::V2 | BacktestEra::All) {
                store.load_compacted_v2()?
            } else {
                aero_autovoter_core::ports::CompactedHistory {
                    schema_version: aero_autovoter_core::market::SCHEMA_VERSION,
                    market_days: Vec::new(),
                    voter_days: Vec::new(),
                }
            };
            let voter_map = history.voter_days_by_id();
            let res = run_backtest_with_eras(
                &v2_history.market_days,
                &history.market_days,
                &voter_map,
                &req,
            )?;
            match output.format() {
                OutputFormat::Text => {
                    let lock_label = match req.stake_lock {
                        aero_autovoter_core::engine::StakeLockMode::Perpetual => {
                            "Perpetual".to_string()
                        }
                        aero_autovoter_core::engine::StakeLockMode::FixedTerm {
                            remaining_days_at_start,
                        } => format!("FixedTerm {remaining_days_at_start:.0}d"),
                    };
                    println!(
                        "Backtest {} .. {} ({}, {}):",
                        res.start_day.to_iso(),
                        res.end_day.to_iso(),
                        if is_gross {
                            "GROSS"
                        } else {
                            "NET of slippage + gas"
                        },
                        lock_label
                    );
                    for c in &res.competitors {
                        println!(
                            "  {:32} | APR {:6.2}% | Rev ${:9.2} | Vol {:5.2}% | {}d",
                            c.label,
                            c.metrics.realized_apr_pct,
                            c.metrics.total_revenue_usd,
                            c.metrics.apr_volatility_pct,
                            c.metrics.days_evaluated
                        );
                    }
                }
                fmt @ (OutputFormat::Json | OutputFormat::Xml) => {
                    #[derive(Serialize)]
                    struct BacktestCliOutput {
                        initial_aero: f64,
                        gross: bool,
                        start_date: String,
                        end_date: String,
                        #[serde(flatten)]
                        result: BacktestResult,
                        pool_symbols: BTreeMap<PoolId, String>,
                    }
                    let mut pool_symbols: BTreeMap<PoolId, String> = BTreeMap::new();
                    for day in &history.market_days {
                        for p in &day.pools {
                            pool_symbols
                                .entry(p.pool_id.clone())
                                .or_insert_with(|| p.symbol.clone());
                        }
                    }
                    let payload = BacktestCliOutput {
                        initial_aero,
                        gross,
                        start_date: res.start_day.to_iso(),
                        end_date: res.end_day.to_iso(),
                        result: res,
                        pool_symbols,
                    };
                    println!("{}", format_structured(&payload, "backtest", fmt)?);
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Recommend {
            nft_id,
            mut nft_ids,
            wallet,
            stake_aero,
            offline,
            top_n,
            lookback_days,
            vote_flow_beta,
            output,
        } => {
            let history = store.load_compacted()?;
            if history.market_days.is_empty() {
                return Err("no finalized market snapshots found; run backfill first".into());
            }

            if let Some(id) = nft_id
                && !nft_ids.contains(&id)
            {
                nft_ids.push(id);
            }

            let mut nft_stakes: Vec<NftStake> = Vec::new();
            let mut current_allocs: BTreeMap<PoolId, f64> = BTreeMap::new();
            let mut live_votes_map: Option<std::collections::HashMap<PoolId, f64>> = None;

            if !offline {
                let gauges = load_v3_gauges(&cli.data_dir)?;
                let rpc = RpcPool::new(resolve_rpc_pool())?;

                if let Ok(lv) = fetch_live_gauge_votes(&rpc, &gauges).await
                    && !lv.is_empty()
                {
                    live_votes_map = Some(lv);
                }

                if let Some(ref addr_str) = wallet {
                    let addr = Address::parse(addr_str)?;
                    let discovered = discover_wallet_saero_nfts(&rpc, &gauges, &addr).await?;
                    for nft in discovered {
                        if nft.voting_power_aero > 0.0 {
                            nft_stakes.push(NftStake {
                                token_id: nft.token_id,
                                voting_power_aero: nft.voting_power_aero,
                            });
                            for (pid, alloc) in nft.current_allocations {
                                *current_allocs.entry(pid).or_insert(0.0) += alloc;
                            }
                        }
                    }
                } else {
                    for tid in &nft_ids {
                        let nft = fetch_live_nft_state(&rpc, &gauges, *tid).await?;
                        if nft.voting_power_aero > 0.0 {
                            nft_stakes.push(NftStake {
                                token_id: nft.token_id,
                                voting_power_aero: nft.voting_power_aero,
                            });
                            for (pid, alloc) in nft.current_allocations {
                                *current_allocs.entry(pid).or_insert(0.0) += alloc;
                            }
                        }
                    }
                }
            } else if !nft_ids.is_empty() {
                let per_nft = stake_aero.unwrap_or(DEFAULT_STAKE_AERO) / (nft_ids.len() as f64);
                for tid in &nft_ids {
                    nft_stakes.push(NftStake {
                        token_id: *tid,
                        voting_power_aero: per_nft,
                    });
                }
            }

            let resolved_stake = if !nft_stakes.is_empty() {
                nft_stakes.iter().map(|n| n.voting_power_aero).sum()
            } else {
                stake_aero.unwrap_or(DEFAULT_STAKE_AERO)
            };

            if resolved_stake <= 0.0 {
                return Err(
                    "resolved voting power is 0 sAERO (pass --stake-aero, --nft-ids, or --wallet)"
                        .into(),
                );
            }

            let latest = history.market_days.last().ok_or("empty market history")?;
            let (auto_top_n, recommended_tranches) = recommended_scale_params(resolved_stake);
            let chosen_top_n = top_n.unwrap_or(auto_top_n);
            let liquidation = LiquidationModel::default();

            let spec = StrategySpec::DefaultStrategy {
                top_n: chosen_top_n,
                lookback_days,
                apr_cap_pct: 40.0,
                vol_penalty: 0.25,
                vote_flow_beta,
                vote_flow_7d_inflow_beta: 0.15,
                calendar_stock_haircut: 0.50,
                lock_days: DEFAULT_LOCK_DAYS,
                min_tvl_usd: 50_000.0,
                min_votes_aero: 200_000.0,
                fee_to_tvl_beta: DEFAULT_FEE_TO_TVL_BETA,
                fee_accel_beta: DEFAULT_FEE_ACCEL_BETA,
            };

            let voter_map = history.voter_days_by_id();
            let observed_40a_apr_pct = if voter_map.contains_key(&ObservedVoterId::FortyAcres)
                && history.market_days.len() >= 2
            {
                let bt_req = BacktestRequest {
                    initial_aero: resolved_stake,
                    start_day: None,
                    end_day: None,
                    liquidation,
                    stake_lock: aero_autovoter_core::engine::StakeLockMode::Perpetual,
                    era: BacktestEra::V3,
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

            // Same core entry point as `POST /api/recommend` for exact CLI ↔ API parity.
            let rec = build_vote_recommendation(
                &history.market_days,
                live_votes_map.as_ref(),
                &spec,
                resolved_stake,
                &current_allocs,
                &liquidation,
                observed_40a_apr_pct,
            )
            .ok_or("unable to build vote recommendation")?;

            let weights: BTreeMap<PoolId, f64> = rec
                .target_pools
                .iter()
                .map(|r| (r.pool_id.clone(), f64::from(r.target_weight_pct) / 100.0))
                .collect();
            let per_nft_allocations = if nft_stakes.len() > 1 {
                assign_weights_across_nfts(&nft_stakes, &weights)
            } else {
                Vec::new()
            };

            let pools_by_id: BTreeMap<&PoolId, _> =
                latest.pools.iter().map(|p| (&p.pool_id, p)).collect();

            match output.format() {
                fmt @ (OutputFormat::Json | OutputFormat::Xml) => {
                    println!("{}", format_structured(&rec, "recommendation", fmt)?);
                }
                OutputFormat::Text => {
                    let source_label = if let Some(ref w) = wallet {
                        format!("wallet {w} ({} NFTs)", nft_stakes.len())
                    } else if nft_stakes.len() > 1 {
                        format!("{} NFTs", nft_stakes.len())
                    } else if let Some(first) = nft_stakes.first() {
                        format!("NFT #{}", first.token_id)
                    } else {
                        "manual stake".to_string()
                    };
                    println!(
                        "Optimal V3 Vote Recommendation ({source_label} | as of {} | live_votes={}):",
                        rec.as_of_day,
                        if rec.used_live_votes {
                            "yes"
                        } else {
                            "no (offline)"
                        }
                    );
                    println!(
                        "  Combined Voting Power: {:.2} sAERO (~${:.0} @ ${:.4}/AERO) | Top-{} | Rec. Tranches: {} (~{}h cooldown; {}/{}d weekend ahead)",
                        rec.stake_aero,
                        rec.stake_usd,
                        rec.aero_price_usd,
                        chosen_top_n,
                        recommended_tranches,
                        DEFAULT_COOLDOWN_HOURS,
                        rec.weekend_days_in_lockup,
                        rec.lock_days
                    );
                    print!(
                        "  Est. Portfolio Net APR: {:.2}% (gross {:.2}%)",
                        rec.est_portfolio_net_apr_pct, rec.est_portfolio_gross_apr_pct
                    );
                    if let (Some(a40), Some(delta)) =
                        (rec.observed_40a_apr_pct, rec.delta_vs_40a_apr_pct)
                    {
                        println!(" | vs 40acres {a40:.2}% ({delta:+.2}%)");
                    } else {
                        println!();
                    }
                    println!(
                        "  {:24} | {:>6} | {:>6} | {:>12} | {:>11} | {:>10} | {}",
                        "Pool",
                        "Target",
                        "Delta",
                        "Votes (AERO)",
                        "Pool Votes",
                        "TVL (USD)",
                        "Gauge"
                    );
                    println!("  {}", "-".repeat(120));
                    for row in &rec.target_pools {
                        let gauge = pools_by_id
                            .get(&row.pool_id)
                            .and_then(|x| x.gauge_id.as_ref())
                            .map(|g| g.as_str())
                            .unwrap_or("—");
                        println!(
                            "  {:24} | {:5}% | {:+5}% | {:12.1} | {:10.2}M | ${:9.0} | {}",
                            row.symbol,
                            row.target_weight_pct,
                            row.delta_weight_pct,
                            rec.stake_aero * (f64::from(row.target_weight_pct) / 100.0),
                            row.total_votes_aero / 1e6,
                            row.tvl_usd,
                            gauge
                        );
                    }
                    if !rec.rejected_spikes.is_empty() {
                        println!("\n  Avoided high-headline traps:");
                        for r in &rec.rejected_spikes {
                            println!(
                                "    - {:24} {:6.1}% ({})",
                                r.symbol, r.latest_net_apr_pct, r.reason
                            );
                        }
                    }
                    if !per_nft_allocations.is_empty() {
                        println!(
                            "\n  Per-NFT Gas-Minimized Vote Assignments (exact global target):"
                        );
                        for a in &per_nft_allocations {
                            let ints = weights_to_integer_pct(&a.weights);
                            let parts: Vec<String> = a
                                .weights
                                .iter()
                                .map(|(pid, &w)| {
                                    let sym = pools_by_id
                                        .get(pid)
                                        .map(|x| x.symbol.as_str())
                                        .unwrap_or(pid.as_str());
                                    let pct = ints.get(pid).copied().unwrap_or(0);
                                    format!("{sym} {pct}% ({:.1} AERO)", a.voting_power_aero * w)
                                })
                                .collect();
                            println!(
                                "    NFT #{:<8} ({:10.1} sAERO) -> {}",
                                a.token_id,
                                a.voting_power_aero,
                                parts.join(" + ")
                            );
                        }
                    }
                    if !current_allocs.is_empty() {
                        println!("\n  Current on-chain combined allocations:");
                        for (pid, alloc) in &current_allocs {
                            let sym = pools_by_id
                                .get(pid)
                                .map(|x| x.symbol.as_str())
                                .unwrap_or(pid.as_str());
                            println!("    - {:24} {:12.1} AERO", sym, alloc);
                        }
                    }
                }
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn compute_catchup_days(
    latest_indexed: Option<UtcDay>,
    explicit_from: Option<UtcDay>,
    now_ts: i64,
    max_days: usize,
) -> Result<Vec<UtcDay>, String> {
    if max_days == 0 {
        return Err("--max-days must be >= 1".to_string());
    }
    let start_day = match (explicit_from, latest_indexed) {
        (Some(from), _) => from,
        (None, Some(latest)) => latest.next_day(),
        (None, None) => {
            return Err(
                "no existing market history found; pass --from YYYY-MM-DD or pull compacted_v1.json first"
                    .to_string(),
            );
        }
    };
    let latest_finalized = UtcDay::from_unix_secs(now_ts - FINALIZATION_BUFFER_SECS).add_days(-1);
    if start_day > latest_finalized {
        return Ok(Vec::new());
    }

    let mut days = Vec::new();
    let mut cur = start_day;
    while cur <= latest_finalized && days.len() < max_days {
        days.push(cur);
        cur = cur.next_day();
    }
    Ok(days)
}

fn format_duration_hms(total_secs: u64) -> String {
    let hours = total_secs / 3_600;
    let mins = (total_secs % 3_600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours}h{mins:02}m{secs:02}s")
    } else if mins > 0 {
        format!("{mins}m{secs:02}s")
    } else {
        format!("{secs}s")
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Cli, Commands, FINALIZATION_BUFFER_SECS, OutputFormat, compute_catchup_days,
        format_duration_hms,
    };
    use aero_autovoter_core::types::UtcDay;
    use clap::Parser;

    #[test]
    fn cli_parses_json_and_xml_flags_and_rejects_both() {
        let parsed = Cli::try_parse_from(["aero-autovoter", "backtest", "--json"]).unwrap();
        let Commands::Backtest { output, .. } = parsed.command else {
            panic!("expected backtest command");
        };
        assert_eq!(output.format(), OutputFormat::Json);

        let parsed = Cli::try_parse_from(["aero-autovoter", "backtest", "--xml"]).unwrap();
        let Commands::Backtest { output, .. } = parsed.command else {
            panic!("expected backtest command");
        };
        assert_eq!(output.format(), OutputFormat::Xml);

        assert!(Cli::try_parse_from(["aero-autovoter", "backtest", "--json", "--xml"]).is_err());
        assert!(Cli::try_parse_from(["aero-autovoter", "recommend", "--json", "--xml"]).is_err());

        let parsed = Cli::try_parse_from(["aero-autovoter", "audit", "--xml"]).unwrap();
        let Commands::Audit { output } = parsed.command else {
            panic!("expected audit command");
        };
        assert_eq!(output.format(), OutputFormat::Xml);
    }

    #[test]
    fn format_duration_hms_formats_seconds_minutes_and_hours() {
        assert_eq!(format_duration_hms(0), "0s");
        assert_eq!(format_duration_hms(45), "45s");
        assert_eq!(format_duration_hms(125), "2m05s");
        assert_eq!(format_duration_hms(3_661), "1h01m01s");
    }

    #[test]
    fn compute_catchup_days_respects_finalization_buffer_and_cap() {
        let dec13 = UtcDay::parse_iso("2026-12-13").unwrap();
        let dec14 = UtcDay::parse_iso("2026-12-14").unwrap();
        let dec15 = UtcDay::parse_iso("2026-12-15").unwrap();
        let dec16 = UtcDay::parse_iso("2026-12-16").unwrap();

        // 00:30 UTC on Dec 16 => Dec 14 and Dec 15 are finalized.
        let dec16_0030 = dec16.start_ts() + 1_800;
        let days = compute_catchup_days(Some(dec13), None, dec16_0030, 14).unwrap();
        assert_eq!(days, vec![dec14, dec15]);

        // 00:05 UTC on Dec 16 (inside 10-min buffer) => only Dec 14 is eligible.
        let dec16_0005 = dec16.start_ts() + (FINALIZATION_BUFFER_SECS / 2);
        let buffered = compute_catchup_days(Some(dec13), None, dec16_0005, 14).unwrap();
        assert_eq!(buffered, vec![dec14]);

        // Cap at max_days = 1 => only Dec 14 returned.
        let capped = compute_catchup_days(Some(dec13), None, dec16_0030, 1).unwrap();
        assert_eq!(capped, vec![dec14]);

        // Already up to date through Dec 15 => empty list.
        let up_to_date = compute_catchup_days(Some(dec15), None, dec16_0030, 14).unwrap();
        assert!(up_to_date.is_empty());

        // Empty store without explicit --from fails loudly.
        assert!(compute_catchup_days(None, None, dec16_0030, 14).is_err());
    }
}
