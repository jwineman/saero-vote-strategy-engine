use crate::market::{FinalizedMarketDay, ProtocolEra};
use crate::types::{PoolId, UtcDay};
use crate::voter::{FinalizedVoterDay, ObservedVoterId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Canonical corpus health summary shared identically by Axum, Cloudflare Worker, and CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub market_days: usize,
    pub voter_days: usize,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    pub observed_voters: Vec<ObservedVoterId>,
}

/// Canonical latest-day pool catalog row shared identically by Axum, Cloudflare Worker, and CLI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PoolCatalogItem {
    pub pool_id: PoolId,
    pub symbol: String,
    pub tvl_usd: f64,
    pub total_votes_aero: f64,
}

/// Compacted immutable history bundle for 1-read backtest loading (local FS or R2/KV).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CompactedHistory {
    pub schema_version: u16,
    pub market_days: Vec<FinalizedMarketDay>,
    pub voter_days: Vec<FinalizedVoterDay>,
}

impl CompactedHistory {
    /// Groups flat `voter_days` by `ObservedVoterId` (sorted chronologically) for `run_backtest`.
    #[must_use]
    pub fn voter_days_by_id(&self) -> BTreeMap<ObservedVoterId, Vec<FinalizedVoterDay>> {
        let mut grouped: BTreeMap<ObservedVoterId, Vec<FinalizedVoterDay>> = BTreeMap::new();
        for v in &self.voter_days {
            grouped.entry(v.voter.clone()).or_default().push(v.clone());
        }
        for list in grouped.values_mut() {
            list.sort_by_key(|v| v.day);
        }
        grouped
    }

    /// Computes corpus health metadata purely from finalized snapshots.
    #[must_use]
    pub fn health_summary(&self) -> HealthResponse {
        let voter_map = self.voter_days_by_id();
        HealthResponse {
            status: "ok".to_string(),
            market_days: self.market_days.len(),
            voter_days: self.voter_days.len(),
            start_date: self.market_days.first().map(|d| d.day.to_iso()),
            end_date: self.market_days.last().map(|d| d.day.to_iso()),
            observed_voters: voter_map.keys().cloned().collect(),
        }
    }

    /// Builds the latest finalized pool catalog sorted descending by `total_votes_aero`.
    #[must_use]
    pub fn pool_catalog(&self) -> Vec<PoolCatalogItem> {
        let mut items: Vec<PoolCatalogItem> = self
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
        items
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    AlreadyExists(String),
    Io(String),
    Serialization(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyExists(key) => write!(f, "immutable snapshot already exists: {key}"),
            Self::Io(msg) => write!(f, "store I/O error: {msg}"),
            Self::Serialization(msg) => write!(f, "store serialization error: {msg}"),
        }
    }
}

impl std::error::Error for StoreError {}

/// Hexagonal storage port for append-only immutable snapshots.
/// Implementations exist for local filesystem (`cli`/`indexer`), Cloudflare R2/KV (`worker`),
/// and `InMemorySnapshotStore` (unit tests).
pub trait SnapshotStore {
    fn get_market_day(
        &self,
        era: ProtocolEra,
        day: UtcDay,
    ) -> Result<Option<FinalizedMarketDay>, StoreError>;

    fn put_market_day(&mut self, day: &FinalizedMarketDay) -> Result<(), StoreError>;

    fn get_voter_day(
        &self,
        voter: &ObservedVoterId,
        era: ProtocolEra,
        day: UtcDay,
    ) -> Result<Option<FinalizedVoterDay>, StoreError>;

    fn put_voter_day(&mut self, day: &FinalizedVoterDay) -> Result<(), StoreError>;

    fn load_compacted(&self) -> Result<CompactedHistory, StoreError>;
}

/// Pure in-memory `SnapshotStore` double for fast, deterministic unit tests.
#[derive(Debug, Default)]
pub struct InMemorySnapshotStore {
    market: BTreeMap<(ProtocolEra, UtcDay), FinalizedMarketDay>,
    voter: BTreeMap<(ObservedVoterId, ProtocolEra, UtcDay), FinalizedVoterDay>,
}

impl SnapshotStore for InMemorySnapshotStore {
    fn get_market_day(
        &self,
        era: ProtocolEra,
        day: UtcDay,
    ) -> Result<Option<FinalizedMarketDay>, StoreError> {
        Ok(self.market.get(&(era, day)).cloned())
    }

    fn put_market_day(&mut self, day: &FinalizedMarketDay) -> Result<(), StoreError> {
        let key = (day.era, day.day);
        if self.market.contains_key(&key) {
            return Err(StoreError::AlreadyExists(format!(
                "market/{:?}/{}",
                day.era,
                day.day.to_iso()
            )));
        }
        self.market.insert(key, day.clone());
        Ok(())
    }

    fn get_voter_day(
        &self,
        voter: &ObservedVoterId,
        era: ProtocolEra,
        day: UtcDay,
    ) -> Result<Option<FinalizedVoterDay>, StoreError> {
        Ok(self.voter.get(&(voter.clone(), era, day)).cloned())
    }

    fn put_voter_day(&mut self, day: &FinalizedVoterDay) -> Result<(), StoreError> {
        let key = (day.voter.clone(), day.era, day.day);
        if self.voter.contains_key(&key) {
            return Err(StoreError::AlreadyExists(format!(
                "voter/{:?}/{:?}/{}",
                day.voter,
                day.era,
                day.day.to_iso()
            )));
        }
        self.voter.insert(key, day.clone());
        Ok(())
    }

    fn load_compacted(&self) -> Result<CompactedHistory, StoreError> {
        let mut market_days: Vec<FinalizedMarketDay> = self.market.values().cloned().collect();
        market_days.sort_by_key(|d| d.day);

        let mut voter_days: Vec<FinalizedVoterDay> = self.voter.values().cloned().collect();
        voter_days.sort_by_key(|v| (v.day, v.era));

        Ok(CompactedHistory {
            schema_version: crate::market::SCHEMA_VERSION,
            market_days,
            voter_days,
        })
    }
}
