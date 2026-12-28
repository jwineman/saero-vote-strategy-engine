# Legacy Aerodrome V2 Counterfactual Backfill

Legacy Aerodrome V2 (`veAERO`, pre-`2026-10-21`) used weekly epochs (`Thursday 00:00 UTC` rollover), separate `FeesVotingReward` / `BribeVotingReward` contracts, no **Fee-Earning LP** split, and no Slipstream dynamic fees or MEV capture. To expand historical regime coverage (bull, bear, chop, multi-day volatility bursts) without contaminating live V3 recommendations or mixing weekly-epoch artifacts into V3 APR tuning, we keep V2 strictly isolated in `market/v2/` and `index/compacted_v2.json` and replay V3's continuous `~47h` **Allocation Cooldown** mechanics over V2 history as a counterfactual stress-test.

- **Both fees and bribes included, with epoch amortization:** On Base V2, both `FeesVotingReward.tokenRewardsPerEpoch` (`TradingFee`) and `BribeVotingReward.tokenRewardsPerEpoch` (`BribeIncentive`) are notified in lump sums around the Thursday `00:00 UTC` rollover. Both are read at epoch end and amortized evenly (`1/7` per day) across the **Legacy V2 Epoch** (retaining separate `RewardSource` tags) to avoid artificial rollover spikes.
- **Epoch-final votes:** Each day in a **Legacy V2 Epoch** records the epoch's finalized `weights(pool)` as `total_votes_aero` so Thursday `00:00 UTC` rollover resets do not trigger false `-99%` vote-flow crowding signals.
- **No legacy observed voter benchmarks:** `40acres` / `Autopilot` operated under weekly-epoch rules in V2 and are excluded from `v2` legs so strategies are compared apples-to-apples against each other and synthetic `58h`/`168h` baselines.
- **Sequential leg stitching (`era = "all"`):** Because V2 (`CLFactory` `0x5e7B…809A`, `PoolFactory` `0x420D…40Da`) and V3 (`0x9cb2…a76`) use distinct pool contract addresses, stitched backtests run V2 and V3 sequentially — carrying forward `aero_balance` and `usdc_claimed_cumulative` while resetting open pool weights and rolling lookbacks cleanly at the migration boundary.

## Considered Options

- **Mix V2 into `compacted_v1.json`:** Risks cross-era lookback bleed across `2026-10-20 → 2026-10-21` and bloats the Cloudflare KV / browser WASM payload.
- **Exclude V2 bribes:** Discards real voter revenue; amortizing across the 7-day epoch retains 100% of bribe dollars without weekly sniping spikes.
- **Build a full historical V2 weekly-epoch simulator:** Out of scope — we are optimizing V3 `sAERO` continuous strategies, not retro-trading legacy `veAERO`.
