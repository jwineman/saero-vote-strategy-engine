# Project Agent Rules — sAERO Vote Strategy Engine / Wingman (`saero-vote-strategy-engine`)

## Workspace Architecture
- `core/` (`aero-autovoter-core`): Pure, I/O-free Aerodrome veAERO/sAERO autovoter domain model, hexagonal ports (`ports.rs`), allocation policies (`policy.rs`), voter/market/liquidation logic, validation, and backtest engine (`engine.rs`). Keep all side effects (HTTP, RPC, filesystem, clocks) out of `core/`.
- `indexer/` (`aero-autovoter-indexer`): Base archive RPC (`rpc.rs`), pricing/DeFiLlama (`pricing.rs`), calibration (`calibration.rs`), local append-only data store (`store.rs`), and sync (`sync.rs`).
- `cli/` (`aero-autovoter-cli`): Local `clap` CLI (`main.rs`) and `axum` HTTP server (`server.rs`) for backfills, verification, auditing, and backtesting.
- `frontend/`: React 19 + TypeScript + Vite 6 + Tailwind v4 SPA (`recharts`, `lucide-react`).

## Local Iteration & Verification
- Respect workspace lints in `Cargo.toml` (`unused_must_use = "deny"`, `clippy::correctness = "deny"`, `clippy::suspicious = "deny"`).
- **Fast local iteration**: After local edits, run **only the targeted unit tests** for the changed area (e.g., `cargo test -p aero-autovoter-core <test_filter>` or `cargo test -p aero-autovoter-indexer <test_filter>`, and `npm --prefix frontend run build` when touching TypeScript/React), then restart the local server if needed (`cargo run -p aero-autovoter-cli -- serve`). Do **not** run the full test suite or linters on every local edit unless requested or preparing a commit/PR.
