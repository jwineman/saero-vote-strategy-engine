//! Pure, I/O-free domain model, write-time validation, and backtest engine
//! for Aerodrome veAERO/sAERO autovoting strategies.
//!
//! Compiles to both native targets and `wasm32-unknown-unknown`.

pub mod abi;
pub mod calibration;
pub mod engine;
pub mod liquidation;
pub mod market;
pub mod policy;
pub mod ports;
pub mod types;
pub mod validate;
pub mod voter;
