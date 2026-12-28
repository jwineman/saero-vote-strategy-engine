# Adaptive Block-Bounded Market Intervals

Instead of storing every 2-second Base block (`43,200`/day, hundreds of GB in JSON) or keeping a dead `substep_fees_usd` scalar array that cannot be settled or rebalanced intraday, the backtester models history as immutable, block-bounded intervals (`MarketInterval`, aliased to `FinalizedMarketDay` for full JSON compatibility with existing daily snapshots). Calm periods stay merged at `24h` while high-volatility periods can be emitted as finer `3h` intervals from the `FEE_INTEGRATION_SUBSTEPS = 8` checkpoints the indexer already fetches.

Because interval lengths vary, all rolling lookbacks (`trailing_window_days`, `snapshot_days_ago`) and cooldown checks operate on wall-clock `block_timestamp` rather than array indices, and portfolio metrics (`realized_apr_pct`, `apr_volatility_pct`) are weighted by `duration_hours` so dense `3h` surge slices never overweight calm `24h` days.

## Considered Options

- **Persist `substep_fees_usd` only:** small diff, but lacks per-substep `total_votes_aero`, `tvl_usd`, and timestamps, so intraday rebalancing and settlement remain impossible.
- **Fixed `3h` snapshots everywhere:** `8×` larger snapshot corpus (`~54 MiB` at `67d`), exceeding Cloudflare KV's `25 MiB` value limit and slowing browser WASM startup.
- **Literal per-block storage:** infeasible for JSON/KV/WASM without a separate columnar analytics database.
