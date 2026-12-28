use aero_autovoter_core::market::{FinalizedMarketDay, ProtocolEra, SCHEMA_VERSION};
use aero_autovoter_core::ports::{CompactedHistory, SnapshotStore, StoreError};
use aero_autovoter_core::types::UtcDay;
use aero_autovoter_core::validate::{ValidationError, validate_market_day, validate_voter_day};
use aero_autovoter_core::voter::{FinalizedVoterDay, ObservedVoterId};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Append-only local filesystem implementation of `SnapshotStore`.
///
/// Layout:
/// - `{root}/market/{era}/{YYYY-MM-DD}.json`
/// - `{root}/voter/{voter_slug}/{era}/{YYYY-MM-DD}.json`
/// - `{root}/index/compacted_v1.json` (atomically rebuilt via temp file + rename)
///
/// Enforces `core::validate` at the write boundary and uses `O_EXCL` (`create_new(true)`)
/// so finalized snapshots are strictly write-once immutable.
#[derive(Debug, Clone)]
pub struct LocalFileSnapshotStore {
    root: PathBuf,
}

/// Summary returned by [`LocalFileSnapshotStore::hydrate_from_compacted`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HydrationStats {
    pub market_written: usize,
    pub market_existing: usize,
    pub voter_written: usize,
    pub voter_existing: usize,
}

impl LocalFileSnapshotStore {
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn era_slug(era: ProtocolEra) -> &'static str {
        match era {
            ProtocolEra::LegacyV2 => "v2",
            ProtocolEra::V3 => "v3",
        }
    }

    fn voter_slug(voter: &ObservedVoterId) -> String {
        match voter {
            ObservedVoterId::FortyAcres => "forty_acres".to_string(),
            ObservedVoterId::Autopilot => "autopilot".to_string(),
            ObservedVoterId::Wallet { address, .. } => format!("wallet_{}", address.as_str()),
        }
    }

    fn market_path(&self, era: ProtocolEra, day: UtcDay) -> PathBuf {
        self.root
            .join("market")
            .join(Self::era_slug(era))
            .join(format!("{}.json", day.to_iso()))
    }

    fn market_interval_path(&self, snap: &FinalizedMarketDay) -> PathBuf {
        if snap.duration_hours < 23.0
            && let Some(start_blk) = snap.start_block
        {
            self.root
                .join("market")
                .join(Self::era_slug(snap.era))
                .join(format!("{}_b{start_blk}.json", snap.day.to_iso()))
        } else {
            self.market_path(snap.era, snap.day)
        }
    }

    fn voter_path(&self, voter: &ObservedVoterId, era: ProtocolEra, day: UtcDay) -> PathBuf {
        self.root
            .join("voter")
            .join(Self::voter_slug(voter))
            .join(Self::era_slug(era))
            .join(format!("{}.json", day.to_iso()))
    }

    fn compacted_path(&self) -> PathBuf {
        self.root.join("index").join("compacted_v1.json")
    }

    fn compacted_v2_path(&self) -> PathBuf {
        self.root.join("index").join("compacted_v2.json")
    }

    fn write_once_json<T: serde::Serialize>(path: &Path, value: &T) -> Result<(), StoreError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| StoreError::Io(e.to_string()))?;
        }
        let payload = serde_json::to_vec_pretty(value)
            .map_err(|e| StoreError::Serialization(e.to_string()))?;
        let mut file = match OpenOptions::new().write(true).create_new(true).open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(StoreError::AlreadyExists(path.display().to_string()));
            }
            Err(e) => return Err(StoreError::Io(e.to_string())),
        };
        file.write_all(&payload)
            .and_then(|()| file.sync_all())
            .map_err(|e| StoreError::Io(e.to_string()))?;
        Ok(())
    }

    /// Validated write-once insertion for a finalized market day.
    pub fn put_validated_market_day(
        &mut self,
        day: &FinalizedMarketDay,
        now_ts: i64,
    ) -> Result<(), WriteError> {
        validate_market_day(day, now_ts)?;
        self.put_market_day(day)?;
        Ok(())
    }

    /// Validated write-once insertion for a finalized voter day.
    pub fn put_validated_voter_day(
        &mut self,
        day: &FinalizedVoterDay,
        now_ts: i64,
    ) -> Result<(), WriteError> {
        let market = self.get_market_day(day.era, day.day)?;
        validate_voter_day(day, market.as_ref(), now_ts)?;
        self.put_voter_day(day)?;
        Ok(())
    }

    /// Scans all immutable per-day **V3** blobs and atomically writes `index/compacted_v1.json`.
    /// Legacy V2 blobs live separately in `index/compacted_v2.json` via [`Self::rebuild_compacted_index_v2`].
    pub fn rebuild_compacted_index(&self) -> Result<CompactedHistory, StoreError> {
        self.rebuild_compacted_for_era(ProtocolEra::V3, &self.compacted_path(), true)
    }

    /// Scans all immutable per-day **Legacy V2** blobs under `market/v2/` and atomically writes
    /// `index/compacted_v2.json` (kept strictly isolated from live V3 recommendations & WASM).
    pub fn rebuild_compacted_index_v2(&self) -> Result<CompactedHistory, StoreError> {
        self.rebuild_compacted_for_era(ProtocolEra::LegacyV2, &self.compacted_v2_path(), false)
    }

    /// Loads `index/compacted_v2.json` if present, otherwise returns an empty `CompactedHistory`.
    pub fn load_compacted_v2(&self) -> Result<CompactedHistory, StoreError> {
        let path = self.compacted_v2_path();
        if !path.exists() {
            return Ok(CompactedHistory {
                schema_version: SCHEMA_VERSION,
                market_days: Vec::new(),
                voter_days: Vec::new(),
            });
        }
        let raw = fs::read(&path).map_err(|e| StoreError::Io(e.to_string()))?;
        serde_json::from_slice(&raw).map_err(|e| StoreError::Serialization(e.to_string()))
    }

    fn rebuild_compacted_for_era(
        &self,
        era: ProtocolEra,
        out_path: &Path,
        include_voters: bool,
    ) -> Result<CompactedHistory, StoreError> {
        let mut market_days = Vec::new();
        let dir = self.root.join("market").join(Self::era_slug(era));
        if dir.exists() {
            for entry in fs::read_dir(&dir).map_err(|e| StoreError::Io(e.to_string()))? {
                let entry = entry.map_err(|e| StoreError::Io(e.to_string()))?;
                let path = entry.path();
                if path.extension().and_then(|s| s.to_str()) != Some("json") {
                    continue;
                }
                let raw = fs::read(&path).map_err(|e| StoreError::Io(e.to_string()))?;
                let parsed: FinalizedMarketDay = serde_json::from_slice(&raw)
                    .map_err(|e| StoreError::Serialization(format!("{}: {e}", path.display())))?;
                market_days.push(parsed);
            }
        }
        market_days.sort_by_key(|d| (d.block_timestamp, d.era));

        let mut voter_days: Vec<FinalizedVoterDay> = Vec::new();
        if include_voters {
            let voter_root = self.root.join("voter");
            if voter_root.exists() {
                for voter_entry in
                    fs::read_dir(&voter_root).map_err(|e| StoreError::Io(e.to_string()))?
                {
                    let voter_entry = voter_entry.map_err(|e| StoreError::Io(e.to_string()))?;
                    if !voter_entry.path().is_dir() {
                        continue;
                    }
                    let era_dir = voter_entry.path().join(Self::era_slug(era));
                    if !era_dir.exists() {
                        continue;
                    }
                    for entry in
                        fs::read_dir(&era_dir).map_err(|e| StoreError::Io(e.to_string()))?
                    {
                        let entry = entry.map_err(|e| StoreError::Io(e.to_string()))?;
                        let path = entry.path();
                        if path.extension().and_then(|s| s.to_str()) != Some("json") {
                            continue;
                        }
                        let raw = fs::read(&path).map_err(|e| StoreError::Io(e.to_string()))?;
                        let parsed: FinalizedVoterDay =
                            serde_json::from_slice(&raw).map_err(|e| {
                                StoreError::Serialization(format!("{}: {e}", path.display()))
                            })?;
                        voter_days.push(parsed);
                    }
                }
            }
            voter_days.sort_by_key(|v| (v.day, v.era));
        }

        let compacted = CompactedHistory {
            schema_version: SCHEMA_VERSION,
            market_days,
            voter_days,
        };

        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent).map_err(|e| StoreError::Io(e.to_string()))?;
        }
        let tmp_path = out_path.with_extension("json.tmp");
        let payload =
            serde_json::to_vec(&compacted).map_err(|e| StoreError::Serialization(e.to_string()))?;
        fs::write(&tmp_path, &payload).map_err(|e| StoreError::Io(e.to_string()))?;
        fs::rename(&tmp_path, out_path).map_err(|e| StoreError::Io(e.to_string()))?;

        Ok(compacted)
    }

    /// Explodes an existing `index/compacted_v1.json` (for example, downloaded from
    /// Cloudflare KV onto a stateless CI runner) into immutable per-day blobs under
    /// `market/` and `voter/` without overwriting any already-present files.
    ///
    /// Calling this before syncing new finalized days guarantees that a subsequent
    /// [`Self::rebuild_compacted_index`] retains all previously archived history.
    pub fn hydrate_from_compacted(&mut self) -> Result<HydrationStats, StoreError> {
        let path = self.compacted_path();
        if !path.exists() {
            return Ok(HydrationStats::default());
        }
        let raw = fs::read(&path).map_err(|e| StoreError::Io(e.to_string()))?;
        let compacted: CompactedHistory =
            serde_json::from_slice(&raw).map_err(|e| StoreError::Serialization(e.to_string()))?;

        let mut stats = HydrationStats::default();
        for market_day in &compacted.market_days {
            match self.put_market_day(market_day) {
                Ok(()) => stats.market_written += 1,
                Err(StoreError::AlreadyExists(_)) => stats.market_existing += 1,
                Err(e) => return Err(e),
            }
        }
        for voter_day in &compacted.voter_days {
            match self.put_voter_day(voter_day) {
                Ok(()) => stats.voter_written += 1,
                Err(StoreError::AlreadyExists(_)) => stats.voter_existing += 1,
                Err(e) => return Err(e),
            }
        }
        Ok(stats)
    }
}

#[derive(Debug)]
pub enum WriteError {
    Validation(ValidationError),
    Store(StoreError),
}

impl std::fmt::Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Validation(e) => write!(f, "validation failed: {e}"),
            Self::Store(e) => write!(f, "store failed: {e}"),
        }
    }
}

impl std::error::Error for WriteError {}

impl From<ValidationError> for WriteError {
    fn from(value: ValidationError) -> Self {
        Self::Validation(value)
    }
}

impl From<StoreError> for WriteError {
    fn from(value: StoreError) -> Self {
        Self::Store(value)
    }
}

impl SnapshotStore for LocalFileSnapshotStore {
    fn get_market_day(
        &self,
        era: ProtocolEra,
        day: UtcDay,
    ) -> Result<Option<FinalizedMarketDay>, StoreError> {
        let path = self.market_path(era, day);
        if !path.exists() {
            return Ok(None);
        }
        let raw = fs::read(&path).map_err(|e| StoreError::Io(e.to_string()))?;
        let parsed =
            serde_json::from_slice(&raw).map_err(|e| StoreError::Serialization(e.to_string()))?;
        Ok(Some(parsed))
    }

    fn put_market_day(&mut self, day: &FinalizedMarketDay) -> Result<(), StoreError> {
        let path = self.market_interval_path(day);
        Self::write_once_json(&path, day)
    }

    fn get_voter_day(
        &self,
        voter: &ObservedVoterId,
        era: ProtocolEra,
        day: UtcDay,
    ) -> Result<Option<FinalizedVoterDay>, StoreError> {
        let path = self.voter_path(voter, era, day);
        if !path.exists() {
            return Ok(None);
        }
        let raw = fs::read(&path).map_err(|e| StoreError::Io(e.to_string()))?;
        let parsed =
            serde_json::from_slice(&raw).map_err(|e| StoreError::Serialization(e.to_string()))?;
        Ok(Some(parsed))
    }

    fn put_voter_day(&mut self, day: &FinalizedVoterDay) -> Result<(), StoreError> {
        let path = self.voter_path(&day.voter, day.era, day.day);
        Self::write_once_json(&path, day)
    }

    fn load_compacted(&self) -> Result<CompactedHistory, StoreError> {
        let path = self.compacted_path();
        if !path.exists() {
            return self.rebuild_compacted_index();
        }
        let raw = fs::read(&path).map_err(|e| StoreError::Io(e.to_string()))?;
        serde_json::from_slice(&raw).map_err(|e| StoreError::Serialization(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aero_autovoter_core::market::{PoolDayFacts, PoolKind, RewardSource, TokenReward};
    use aero_autovoter_core::types::{Bps, PoolId, TokenId};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_store_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("aero-autovoter-test-{name}-{nanos}"))
    }

    fn sample_market(iso: &str) -> FinalizedMarketDay {
        let day = UtcDay::parse_iso(iso).unwrap();
        let pool_id = PoolId::parse("0x1111111111111111111111111111111111111111").unwrap();
        let usdc = TokenId::parse("0x833589fcd6edb6e08f4c7c32d4f71b54bda02913").unwrap();
        let weth = TokenId::parse("0x4200000000000000000000000000000000000006").unwrap();
        FinalizedMarketDay {
            schema_version: SCHEMA_VERSION,
            day,
            era: ProtocolEra::V3,
            start_block: None,
            start_timestamp: None,
            block_number: 55_000_000,
            block_timestamp: day.end_ts() - 30,
            duration_hours: 24.0,
            aero_price_usd: 0.50,
            token_quote_curves: std::collections::BTreeMap::new(),
            pools: vec![PoolDayFacts {
                pool_id,
                gauge_id: None,
                symbol: "WETH / USDC (CL)".to_string(),
                token0: weth,
                token1: usdc.clone(),
                kind: PoolKind::SlipstreamV3,
                fee_tier: Bps::new(5).unwrap(),
                tvl_usd: 10_000_000.0,
                total_votes_aero: 1_000_000.0,
                aero_earning_share: None,
                gauge_cap_votes: None,
                rewards: vec![TokenReward {
                    token: usdc,
                    symbol: "USDC".to_string(),
                    amount: 5_000.0,
                    spot_price_usd: 1.0,
                    source: RewardSource::TradingFee,
                }],
            }],
        }
    }

    #[test]
    fn enforces_write_once_immutability_and_rebuilds_compacted_index() {
        let dir = temp_store_dir("immut");
        let mut store = LocalFileSnapshotStore::new(&dir);
        let day = sample_market("2026-12-13");
        let now = day.day.end_ts() + 600;

        store.put_validated_market_day(&day, now).unwrap();

        // Second write to the same immutable day must fail with AlreadyExists
        let err = store.put_validated_market_day(&day, now).unwrap_err();
        assert!(matches!(
            err,
            WriteError::Store(StoreError::AlreadyExists(_))
        ));

        // Also verify voter day round-trip + JSON compaction
        let voter = FinalizedVoterDay {
            schema_version: SCHEMA_VERSION,
            voter: ObservedVoterId::FortyAcres,
            day: day.day,
            era: ProtocolEra::V3,
            block_number: day.block_number,
            block_timestamp: day.block_timestamp,
            total_allocated_aero: 100_000.0,
            weights: std::collections::BTreeMap::from([(day.pools[0].pool_id.clone(), 1.0)]),
        };
        store.put_validated_voter_day(&voter, now).unwrap();

        // Compacted index rebuilds cleanly and round-trips
        let compacted = store.rebuild_compacted_index().unwrap();
        assert_eq!(compacted.market_days.len(), 1);
        assert_eq!(compacted.voter_days.len(), 1);
        assert_eq!(compacted.market_days[0], day);
        assert_eq!(store.load_compacted().unwrap(), compacted);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn blocks_unfinalized_day_from_ever_being_written_to_disk() {
        let dir = temp_store_dir("unfinalized");
        let mut store = LocalFileSnapshotStore::new(&dir);
        let day = sample_market("2026-12-14");
        let mid_day = day.day.start_ts() + 3600;

        let err = store.put_validated_market_day(&day, mid_day).unwrap_err();
        assert!(matches!(
            err,
            WriteError::Validation(ValidationError::NotFinalized { .. })
        ));
        assert!(
            store
                .get_market_day(ProtocolEra::V3, day.day)
                .unwrap()
                .is_none()
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hydrates_per_day_blobs_from_compacted_index_without_losing_history() {
        let dir = temp_store_dir("hydrate");
        let mut store = LocalFileSnapshotStore::new(&dir);
        let day1 = sample_market("2026-12-13");
        let day2 = sample_market("2026-12-14");
        let now = day2.day.end_ts() + 600;

        let voter1 = FinalizedVoterDay {
            schema_version: SCHEMA_VERSION,
            voter: ObservedVoterId::FortyAcres,
            day: day1.day,
            era: ProtocolEra::V3,
            block_number: day1.block_number,
            block_timestamp: day1.block_timestamp,
            total_allocated_aero: 100_000.0,
            weights: std::collections::BTreeMap::from([(day1.pools[0].pool_id.clone(), 1.0)]),
        };
        store.put_validated_market_day(&day1, now).unwrap();
        store.put_validated_voter_day(&voter1, now).unwrap();
        store.rebuild_compacted_index().unwrap();

        // Simulate a stateless CI runner that only has `index/compacted_v1.json`.
        fs::remove_dir_all(dir.join("market")).unwrap();
        fs::remove_dir_all(dir.join("voter")).unwrap();

        let first = store.hydrate_from_compacted().unwrap();
        assert_eq!(
            first,
            HydrationStats {
                market_written: 1,
                market_existing: 0,
                voter_written: 1,
                voter_existing: 0,
            }
        );

        // Append a brand-new day and rebuild; day 1 must remain intact alongside day 2.
        store.put_validated_market_day(&day2, now).unwrap();
        let rebuilt = store.rebuild_compacted_index().unwrap();
        assert_eq!(rebuilt.market_days.len(), 2);
        assert_eq!(rebuilt.market_days[0], day1);
        assert_eq!(rebuilt.market_days[1], day2);
        assert_eq!(rebuilt.voter_days.len(), 1);
        assert_eq!(rebuilt.voter_days[0], voter1);

        // Re-running hydration is strictly idempotent.
        let second = store.hydrate_from_compacted().unwrap();
        assert_eq!(
            second,
            HydrationStats {
                market_written: 0,
                market_existing: 2,
                voter_written: 0,
                voter_existing: 1,
            }
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stores_multiple_3h_intervals_for_same_day_in_chronological_order() {
        let dir = temp_store_dir("adaptive");
        let mut store = LocalFileSnapshotStore::new(&dir);
        let base_ts = UtcDay::parse_iso("2026-12-03").unwrap().start_ts();
        for k in [1_u64, 0_u64] {
            let mut s = sample_market("2026-12-03");
            s.duration_hours = 3.0;
            s.start_block = Some(70_000_000 + k * 5_400);
            s.block_number = 70_000_000 + (k + 1) * 5_400;
            s.start_timestamp = Some(base_ts + (k as i64) * 3 * 3_600);
            s.block_timestamp = base_ts + ((k + 1) as i64) * 3 * 3_600;
            store
                .put_validated_market_day(&s, base_ts + 24 * 3_600)
                .unwrap();
        }
        let idx = store.rebuild_compacted_index().unwrap();
        assert_eq!(idx.market_days.len(), 2);
        assert!(idx.market_days[0].block_timestamp < idx.market_days[1].block_timestamp);
        let _ = fs::remove_dir_all(&dir);
    }
}
