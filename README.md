<p align="center">
  <img src="assets/wingman-stacked.png" alt="Wingman — sAERO Vote Strategy Engine" width="160" />
</p>

<h1 align="center">Wingman</h1>
<p align="center">
  <strong>Your flightplan to outmaneuver Autopilot</strong><br />
  Open-source <strong>Aerodrome V3 (Slipstream)</strong> <code>sAERO</code> vote strategy backtest engine, on-chain verifier, and live vote planner.
</p>

---

## Highlights

- **Wingman Default Strategy (`DefaultStrategy`):** Scores pools using a spike-capped 7-day median post-dilution Net APR minus a volatility penalty (`0.25 × stdev`) and a 3-day vote-flow crowding fade, then equal-weights the top liquid pools with automatic stack-size scaling (`Top 3 · 1T` for single NFTs → `Top 12 · 3T` for large multi-NFT fleets).
- **Apples-to-Apples On-Chain Settlement:** Every simulated strategy and observed on-chain benchmark (**40acres**, **Aero Autopilot**) settles identically against immutable finalized UTC days using archive `Metaquoter` slippage curves, marginal vote dilution, and claim gas — with strict zero look-ahead bias.
- **Pluggable `VotingStrategy` Trait:** Write custom voting strategies in pure Rust (structs or closures) in [`core/src/policy.rs`](core/src/policy.rs) and evaluate them directly against historical finalized data.
- **Wallet-First UI & CLI:** Paste any Base address (supporting direct wallet `sAERO` NFTs and 40acres escrow portfolios) to view aggregate multi-NFT backtests, drill into individual NFTs, or generate ready-to-vote flightplans from the web UI or CLI.
- **Dual Runtime:** Run natively via `axum` (`cli/`) or deploy globally as a single **Rust WebAssembly Cloudflare Worker** (`worker/`) with **Workers Static Assets** + **Cloudflare KV**.

---

## Workspace Architecture

```
saero-vote-strategy-engine/
├── core/       # aero-autovoter-core — Pure, I/O-free domain model, VotingStrategy trait,
│               #   slippage liquidation, calibration/audit, ABI codecs, backtest engine (wasm32-ready)
├── indexer/    # aero-autovoter-indexer — Base archive RPC pool, on-chain pricing/quotes,
│               #   and append-only immutable snapshot store (data/index/compacted_v1.json)
├── cli/        # aero-autovoter-cli — clap CLI (discover, backfill, verify, backtest, recommend)
│               #   and native axum HTTP server (:8790)
├── worker/     # wingman-worker — Cloudflare Workers WASM runtime (workers-rs 0.9)
│               #   serving /api/* over KV (WINGMAN_DATA) + worker::Fetch
├── frontend/   # Wingman React 19 + TypeScript + Vite 6 + Tailwind v4 SPA (:5174)
└── scripts/    # Zero-secret-in-git Wrangler launcher and KV seeding scripts
```

---

## Quick Start (Local Native)

```bash
# 1. Copy environment template and optionally add an Alchemy / Base RPC key
cp .env.example .env

# 2. Discover V3 gauges and backfill finalized UTC days from Base archive RPC
cargo run -p aero-autovoter-cli -- discover-gauges
cargo run -p aero-autovoter-cli -- backfill --from 2026-10-22 --to 2026-12-13 --voter-every-days 3

# 3. Run multi-competitor backtest (Wingman vs. observed 40acres & Autopilot)
cargo run -p aero-autovoter-cli -- backtest --initial-aero 10000

# 4. Generate a live vote flightplan for a wallet or specific sAERO NFT IDs
cargo run -p aero-autovoter-cli -- recommend --wallet 0xYourAddress
cargo run -p aero-autovoter-cli -- recommend --nft-ids 101,202,303

# 5. Start the local API server + Wingman React dashboard
cargo run -p aero-autovoter-cli -- serve --port 8790
# In another terminal:
npm --prefix frontend install && npm --prefix frontend run dev
```

Open `http://localhost:5174` (or deep-link directly to `/address/<0xAddress>/backtest` or `/address/<0xAddress>/vote`).

---

## Writing a Custom Voting Strategy

Implement `VotingStrategy` (or pass a closure) in `aero-autovoter-core`. Your function receives strictly finalized prior market days (`&[FinalizedMarketDay]`), your `stake_aero`, and the active `LiquidationModel`, and returns target `PoolId -> weight` fractions:

```rust
use aero_autovoter_core::liquidation::LiquidationModel;
use aero_autovoter_core::market::FinalizedMarketDay;
use aero_autovoter_core::policy::{VotingStrategy, normalize_weights};
use aero_autovoter_core::types::PoolId;
use std::collections::BTreeMap;

struct MyCustomStrategy {
    top_n: usize,
}

impl VotingStrategy for MyCustomStrategy {
    fn vote(
        &self,
        history: &[FinalizedMarketDay],
        _stake_aero: f64,
        _liquidation: &LiquidationModel,
    ) -> BTreeMap<PoolId, f64> {
        let Some(latest) = history.last() else {
            return BTreeMap::new();
        };
        let mut ranked: Vec<_> = latest
            .pools
            .iter()
            .filter(|p| p.tvl_usd >= 100_000.0 && p.total_votes_aero > 0.0)
            .collect();
        ranked.sort_by(|a, b| b.tvl_usd.total_cmp(&a.tvl_usd));

        let raw = ranked
            .into_iter()
            .take(self.top_n)
            .map(|p| (p.pool_id.clone(), 1.0))
            .collect();
        normalize_weights(raw)
    }
}
```

Evaluate it against `CompactedHistory` with `aero_autovoter_core::engine::evaluate_strategy`.

---

## Cloudflare Workers Deployment

Wingman deploys as a single **Rust WASM Cloudflare Worker** (`worker/`, serving `/api/*`) paired with **Workers Static Assets** (`frontend/dist`) and **Cloudflare KV (`WINGMAN_DATA`)**. Real Cloudflare resource IDs and API keys are never committed to git.

### Local Cloudflare Runtime (`wrangler dev`)

```bash
# 1. Install root Wrangler dependency & worker-build (once)
npm install
cargo install --locked worker-build@0.9.0

# 2. Seed local Wrangler KV from your local compacted snapshot & V3 gauge registry
npm run seed:cf -- --local

# 3. Build frontend + WASM Worker and start local Workers runtime on :8787
npm run dev:cf
```

### Production Deploy

```bash
# 1. Provision the KV namespace (once) and add its ID to .env as CLOUDFLARE_KV_NAMESPACE_ID
npx wrangler kv namespace create WINGMAN_DATA

# 2. (Optional) Store your Alchemy Base RPC key as a Worker secret
npx wrangler secret put ALCHEMY_API_KEY

# 3. Upload snapshot & gauge registry to production KV, then deploy
npm run seed:cf -- --remote
npm run deploy:cf
```

### GitHub Actions CI, Auto-Deploy & Daily KV Data Sync

- [`.github/workflows/ci-deploy.yml`](.github/workflows/ci-deploy.yml) runs `cargo fmt --check`, `cargo clippy`, `cargo check -p wingman-worker --target wasm32-unknown-unknown`, `cargo check -p wingman-wasm --target wasm32-unknown-unknown`, `cargo test --workspace`, and `npm --prefix frontend run build` on pull requests, and deploys to Cloudflare on pushes to `main`.
- [`.github/workflows/sync-daily-kv.yml`](.github/workflows/sync-daily-kv.yml) runs daily at `00:30 UTC` (and via manual **Run workflow** dispatch) to keep production Cloudflare KV (`WINGMAN_DATA`) current as new UTC days finalize on Base:
  1. Pulls the current `snapshot:compacted_v1` and `registry:v3_gauges` from Cloudflare KV (`npm run pull:cf -- --remote`).
  2. Hydrates per-day immutable blobs from `compacted_v1.json`, refreshes active V3 gauges, and catches up any missing finalized UTC days — including trading fees, bribes, `Metaquoter` slippage curves, and observed **40acres** & **Autopilot** allocations (`cargo run --release -p aero-autovoter-cli -- sync-latest`).
  3. Runs `audit` and uploads the updated snapshot back to Cloudflare KV with monotonic `--min-market-days` / `--min-voter-days` guards (`npm run seed:cf -- --remote`) so history can never be truncated.

Configure the following under **Settings → Secrets and variables → Actions** (or the `production` environment):

| Name | Kind | Required | Purpose |
| --- | --- | --- | --- |
| `CLOUDFLARE_API_TOKEN` | Secret | Yes | Cloudflare API token with Workers Scripts & KV edit permissions |
| `CLOUDFLARE_ACCOUNT_ID` | Secret | Yes | Your Cloudflare Account ID |
| `CLOUDFLARE_KV_NAMESPACE_ID` | Variable (or Secret) | Yes | 32-char ID of your `WINGMAN_DATA` KV namespace |
| `CLOUDFLARE_WORKER_NAME` | Variable | No | Overrides default Worker name (`wingman`) without editing `wrangler.jsonc` |
| `ALCHEMY_API_KEY` | Secret | Recommended | Base archive RPC key for fast, reliable daily KV syncing (falls back to public Base RPCs if unset) |
| `BASE_RPC_URL` | Secret | No | Optional custom Base archive RPC endpoint (takes precedence over `ALCHEMY_API_KEY`) |

---

## API Endpoints

Both the native Axum server (`cli/`) and the Cloudflare Worker (`worker/`) expose the same contract:

- `GET /api/health` — Corpus date range, finalized day counts, and observed benchmark voters
- `GET /api/pools` — Latest finalized pool catalog sorted by total votes
- `GET /api/audit` — Layer 4 anomaly scan (illiquid reward dominance, unpriced tokens, pool drops)
- `POST /api/backtest` — Multi-competitor backtest with identical net-slippage settlement
- `GET /api/mining/pools` — Pool signal metrics (`?stake_aero=...&format=csv` supported)
- `GET /api/wallet/:address/nfts` — Live wallet + 40acres escrow `sAERO` NFT discovery (72h cache, `?refresh=true` with 60s anti-abuse floor)
- `GET /api/nft/:token_id` — Live single-NFT voting power, cooldown, and allocations
- `POST /api/recommend` — Live vote flightplan recommendation (optionally incorporating live gauge votes)

---

## License

MIT
