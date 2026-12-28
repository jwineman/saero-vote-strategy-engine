# Project Agent Rules — sAERO Vote Strategy Engine / Wingman (`saero-vote-strategy-engine`)

## Workspace Architecture
- `core/` (`aero-autovoter-core`): Pure, I/O-free Aerodrome veAERO/sAERO autovoter domain model, hexagonal ports (`ports.rs`), allocation policies (`policy.rs`), voter/market/liquidation logic, validation, and backtest engine (`engine.rs`). Keep all side effects (HTTP, RPC, filesystem, clocks) out of `core/`.
- `indexer/` (`aero-autovoter-indexer`): Base archive RPC (`rpc.rs`), pricing/DeFiLlama (`pricing.rs`), calibration (`calibration.rs`), local append-only data store (`store.rs`), and sync (`sync.rs`).
- `cli/` (`aero-autovoter-cli`): Local `clap` CLI (`main.rs`) and `axum` HTTP server (`server.rs`) for backfills, verification, auditing, and backtesting.
- `frontend/`: React 19 + TypeScript + Vite 6 + Tailwind v4 SPA (`recharts`, `lucide-react`).

## Architectural Invariant: Single Source of Truth & Parity
- Keep all domain logic, scoring, settlement, validation, and projection helpers pure, stateless, and immutable inside `core/` (`aero-autovoter-core`).
- **Feature parity**: `cli/` (`clap` CLI + `axum` API), `worker/` (Cloudflare Worker API), and `wasm-core/` (browser WASM engine) are thin adapters over `core/`. Any new capability or request parameter added to `core/` must be exposed through **both** the API and CLI (and `wasm-core` where applicable) using the same `core/` types and functions so every UX behaves identically.

## Aero Protocol Tokenomics & Mechanics (`app.aero.xyz/docs`)
- **sAERO & Allocation Power**: `sAERO` is the NFT stake replacing legacy `veAERO`/`veVELO` (after the Aerodrome/Velodrome merger). Fixed-term stakes (`6m`–`4y`) decay linearly: `Allocation Power = AERO × (remaining / 4y)`. **Perpetual Stakes** hold `1:1` non-decaying Allocation Power. A single stake can be split across multiple pools on a network.
- **Continuous Predictive Allocation (no weekly epochs)**: There are no weekly epoch flips. sAERO holders (**Token Operators**) continuously allocate power in real time to pools where they expect future revenue, and `AERO` emissions + revenue stream continuously per second (claimable on demand).
- **Allocation Cooldown (`~47h`)**: Modifying a stake's allocations on a network triggers a **~47-hour cooldown** before that stake can re-allocate on that network again. *(Note: current UI/policy defaults still use `cooldown_hours: 72` / `lock_days: 3` — treat `~47h` as the protocol rule.)*
- **Zero-Leak Exchange Revenue**: 100% of a pool's **Exchange Revenue** streams pro-rata to sAERO holders allocated to it, composed of:
  1. **Trading fees** from *AERO-earning* LPs (including **Dynamic Fees** on Slipstream V3, which scale *upward* as spot diverges from recent TWAP during volatility and revert in calm periods).
  2. **MEV Capture / Tax** on Slipstream V3 (priority-fee arbitrage redirected from block builders to the pool).
  3. **Liquidity Payments** (continuous bribe incentives paid directly to allocated sAERO holders).
- **LP Mode Split (Fee-Earning vs. AERO-Earning)**: Each LP chooses *either* **AERO-earning** (receives gauge emissions; trading fees route to sAERO holders) *or* **Fee-earning** (keeps trading fees directly; receives zero AERO emissions) — never both. Pool TVL ≠ AERO-earning TVL.
- **AER Engine & Gauge Caps**: Global inflation is hard-capped at `20%` annualized with just-in-time minting on claim (realized inflation tracks revenue). Each gauge enforces a **per-pool Gauge Cap** set as a dynamic multiple of pool revenue (e.g., ~`1.2×` projected revenue); unclaimed headroom is never minted. *(Note: `PoolDayFacts.gauge_cap_votes` is currently `None` in `indexer/src/sync.rs`.)*
- **Slipstream V3 vs. Basic Pools & Automation**: Slipstream V3 is concentrated liquidity with dynamic fees + MEV capture (higher capital efficiency, active range management). **Autopilot** is Aero's native relay/automated allocator (analogous to external **40acres**).

## Local Iteration & Verification
- Respect workspace lints in `Cargo.toml` (`unused_must_use = "deny"`, `clippy::correctness = "deny"`, `clippy::suspicious = "deny"`).
- **Fast local iteration**: After local edits, run **only the targeted unit tests** for the changed area (e.g., `cargo test -p aero-autovoter-core <test_filter>` or `cargo test -p aero-autovoter-indexer <test_filter>`, and `npm --prefix frontend run build` when touching TypeScript/React), then restart the local server if needed (`cargo run -p aero-autovoter-cli -- serve`). Do **not** run the full test suite or linters on every local edit unless requested or preparing a commit/PR.
