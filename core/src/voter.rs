use crate::market::ProtocolEra;
use crate::types::{Address, PoolId, UtcDay};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Identifies a real on-chain autovoter or wallet tracked via immutable snapshots.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ObservedVoterId {
    FortyAcres,
    Autopilot,
    Wallet { address: Address, label: String },
}

/// Immutable on-chain voting allocation of a real autovoter at `block_number`.
/// Contains zero derived APR or USD figures — only raw on-chain vote weights.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FinalizedVoterDay {
    pub schema_version: u16,
    pub voter: ObservedVoterId,
    pub day: UtcDay,
    pub era: ProtocolEra,
    pub block_number: u64,
    pub block_timestamp: i64,
    pub total_allocated_aero: f64,
    pub weights: BTreeMap<PoolId, f64>,
}
