import { RefreshCw, ShieldCheck, SlidersHorizontal } from 'lucide-react';
import { useBacktest } from '../state/BacktestProvider';
import { getCompetitorColor } from '../types';

export function CompetitorSidebar() {
  const { state, actions } = useBacktest();
  const { initialAero, competitors, liquidation, health, audit, loading } =
    state;

  const primary = competitors.find((c) => c.kind === 'simulated');
  const policy =
    primary?.policy.kind === 'default_strategy' ? primary.policy : null;

  const updatePolicy = (
    patch: Partial<
      Extract<
        NonNullable<typeof primary>['policy'],
        { kind: 'default_strategy' }
      >
    >,
  ) => {
    actions.updatePrimaryStrategy((cur) => {
      if (cur.policy.kind !== 'default_strategy') return cur;
      return {
        ...cur,
        policy: { ...cur.policy, ...patch },
      };
    });
  };

  return (
    <aside className="flex flex-col gap-5 rounded-xl border border-slate-800 bg-slate-900/70 p-4">
      <div className="flex items-center justify-between">
        <div>
          <h2 className="text-sm font-semibold text-slate-100">
            Flightplan Controls
          </h2>
          <p className="text-xs text-slate-400">
            Wingman vs. 40acres &amp; Autopilot
          </p>
        </div>
        <button
          type="button"
          onClick={actions.refresh}
          disabled={loading}
          className="inline-flex items-center gap-1.5 rounded-lg border border-slate-700 bg-slate-800 px-2.5 py-1.5 text-xs font-medium text-slate-200 hover:bg-slate-700 disabled:opacity-50"
        >
          <RefreshCw className={`h-3.5 w-3.5 ${loading ? 'animate-spin' : ''}`} />
          Reload
        </button>
      </div>

      {/* Initial AERO */}
      <label className="flex flex-col gap-1.5">
        <span className="text-xs font-medium text-slate-300">
          Initial Voting Power (sAERO)
        </span>
        <input
          type="number"
          min={1}
          step="any"
          value={initialAero}
          onChange={(e) => {
            const val = Number(e.target.value);
            if (Number.isFinite(val) && val > 0) actions.setInitialAero(val);
          }}
          className="rounded-lg border border-slate-700 bg-slate-950 px-3 py-2 text-sm text-slate-100 focus:border-emerald-500 focus:outline-none"
        />
      </label>

      {/* Active Benchmarks */}
      <div className="flex flex-col gap-2">
        <div className="text-xs font-semibold uppercase tracking-wide text-slate-400">
          Comparing ({competitors.length})
        </div>
        <ul className="flex flex-col gap-1.5">
          {competitors.map((c, idx) => (
            <li
              key={c.id}
              className="flex items-center gap-2 rounded-lg border border-slate-800 bg-slate-950/70 px-3 py-2"
            >
              <span
                className="h-2.5 w-2.5 shrink-0 rounded-full"
                style={{
                  backgroundColor: getCompetitorColor(c.id, idx),
                }}
              />
              <div className="min-w-0">
                <div className="truncate text-xs font-medium text-slate-100">
                  {c.label}
                </div>
                <div className="truncate text-[11px] text-slate-400">
                  {c.kind === 'observed'
                    ? 'Observed On-Chain Benchmark'
                    : `${c.tranches}T · ${c.cooldown_hours}h · ${c.compounding === 'compound_aero' ? 'Compound AERO' : 'USDC Payout'}`}
                </div>
              </div>
            </li>
          ))}
        </ul>
      </div>

      {/* Human-Readable Strategy Levers & Impact */}
      {primary && policy && (
        <div className="flex flex-col gap-3 rounded-lg border border-slate-800 bg-slate-950/60 p-3">
          <div className="flex items-center justify-between">
            <div className="flex items-center gap-1.5 text-xs font-semibold uppercase tracking-wide text-emerald-400">
              <SlidersHorizontal className="h-3.5 w-3.5" />
              Flightplan Levers &amp; Impact
            </div>
          </div>

          {/* Auto-Scale by stack size */}
          <label className="flex cursor-pointer flex-col gap-1 border-b border-slate-800/80 pb-2.5">
            <div className="flex items-center justify-between text-xs">
              <span className="font-medium text-slate-200">
                Auto-Scale by Stack Size
              </span>
              <input
                type="checkbox"
                checked={state.autoScale}
                onChange={(e) => actions.setAutoScale(e.target.checked)}
                className="h-4 w-4 accent-emerald-500"
              />
            </div>
            <p className="text-[11px] leading-snug text-slate-400">
              Automatically sets{' '}
              <span className="font-mono text-emerald-300">
                Top {policy.top_n} · {primary.tranches}T
              </span>{' '}
              for your active voting power (Top 3·1T for single NFTs, Top 12·3T
              for 800k+ aggregate stacks).
            </p>
          </label>

          {/* Pools per vote */}
          <div className="flex flex-col gap-1.5 border-b border-slate-800/80 pb-2.5">
            <div className="flex items-center justify-between text-xs">
              <span className="font-medium text-slate-200">Pools per Vote</span>
              <span className="font-mono text-[11px] text-emerald-300">
                Top {policy.top_n}
              </span>
            </div>
            <div className="grid grid-cols-6 gap-1">
              {[3, 4, 5, 8, 12, 15].map((n) => (
                <button
                  key={n}
                  type="button"
                  onClick={() => {
                    actions.setAutoScale(false);
                    updatePolicy({ top_n: n });
                  }}
                  className={`rounded py-1 text-[11px] font-medium transition ${
                    policy.top_n === n
                      ? 'bg-emerald-500/20 text-emerald-300 ring-1 ring-emerald-500/40'
                      : 'bg-slate-900 text-slate-400 hover:text-slate-200'
                  }`}
                >
                  {n}
                </button>
              ))}
            </div>
            <p className="text-[11px] leading-snug text-slate-400">
              Small stacks win in Top 3–4 (low claim gas); large 500k–1M+ stacks
              need Top 8–15 to avoid self-diluting mid-cap pools.
            </p>
          </div>

          {/* Spike-capped 7d median */}
          <label className="flex cursor-pointer flex-col gap-1 border-b border-slate-800/80 pb-2.5">
            <div className="flex items-center justify-between text-xs">
              <span className="font-medium text-slate-200">
                7-Day Spike-Capped Median
              </span>
              <input
                type="checkbox"
                checked={policy.lookback_days > 1}
                onChange={(e) =>
                  updatePolicy({
                    lookback_days: e.target.checked ? 7 : 1,
                    apr_cap_pct: e.target.checked ? 60 : 0,
                  })
                }
                className="h-4 w-4 accent-emerald-500"
              />
            </div>
            <p className="text-[11px] leading-snug text-slate-400">
              Caps daily APR at 60% and uses a 7-day median so 1-day volume
              spikes don&apos;t trap votes in a 72h hangover.
            </p>
          </label>

          {/* Volatility penalty */}
          <label className="flex cursor-pointer flex-col gap-1 border-b border-slate-800/80 pb-2.5">
            <div className="flex items-center justify-between text-xs">
              <span className="font-medium text-slate-200">
                Volatility Penalty
              </span>
              <input
                type="checkbox"
                checked={policy.vol_penalty > 0}
                onChange={(e) =>
                  updatePolicy({ vol_penalty: e.target.checked ? 0.25 : 0 })
                }
                className="h-4 w-4 accent-emerald-500"
              />
            </div>
            <p className="text-[11px] leading-snug text-slate-400">
              Subtracts 0.25× standard deviation from each pool&apos;s score,
              cutting daily APR swings roughly in half.
            </p>
          </label>

          {/* Vote-flow crowding fade */}
          <label className="flex cursor-pointer flex-col gap-1 border-b border-slate-800/80 pb-2.5">
            <div className="flex items-center justify-between text-xs">
              <span className="font-medium text-slate-200">
                Crowding Fade (3d Vote Flow)
              </span>
              <input
                type="checkbox"
                checked={policy.vote_flow_beta > 0}
                onChange={(e) =>
                  updatePolicy({ vote_flow_beta: e.target.checked ? 0.2 : 0 })
                }
                className="h-4 w-4 accent-emerald-500"
              />
            </div>
            <p className="text-[11px] leading-snug text-slate-400">
              Fades pools where votes surged over the last 3 days and favors
              pools with shrinking vote denominators (+~1% APR).
            </p>
          </label>

          {/* Liquidity & depth guard */}
          <label className="flex cursor-pointer flex-col gap-1 border-b border-slate-800/80 pb-2.5">
            <div className="flex items-center justify-between text-xs">
              <span className="font-medium text-slate-200">
                Liquidity &amp; Depth Floor
              </span>
              <input
                type="checkbox"
                checked={policy.min_tvl_usd > 0}
                onChange={(e) =>
                  updatePolicy({
                    min_tvl_usd: e.target.checked ? 50_000 : 0,
                    min_votes_aero: e.target.checked ? 200_000 : 0,
                  })
                }
                className="h-4 w-4 accent-emerald-500"
              />
            </div>
            <p className="text-[11px] leading-snug text-slate-400">
              Requires ≥$50k TVL and ≥200k votes so illiquid microcap bribe
              traps and slippage don&apos;t erode payouts.
            </p>
          </label>

          {/* Tranche rotation */}
          <div className="flex flex-col gap-1 border-b border-slate-800/80 pb-2.5">
            <div className="flex items-center justify-between text-xs">
              <span className="font-medium text-slate-200">
                Tranche Rotation
              </span>
              <div className="flex gap-1">
                {[1, 3].map((t) => (
                  <button
                    key={t}
                    type="button"
                    onClick={() => {
                      actions.setAutoScale(false);
                      actions.updatePrimaryStrategy((cur) => ({
                        ...cur,
                        tranches: t,
                      }));
                    }}
                    className={`rounded px-2 py-0.5 text-[11px] font-medium transition ${
                      primary.tranches === t
                        ? 'bg-emerald-500/20 text-emerald-300 ring-1 ring-emerald-500/40'
                        : 'bg-slate-900 text-slate-400 hover:text-slate-200'
                    }`}
                  >
                    {t}T
                  </button>
                ))}
              </div>
            </div>
            <p className="text-[11px] leading-snug text-slate-400">
              1T minimizes claim gas below $50k; 3T staggers daily 1/3 rotations
              for stacks $100k+.
            </p>
          </div>

          {/* Reward mode */}
          <div className="flex flex-col gap-1">
            <div className="flex items-center justify-between text-xs">
              <span className="font-medium text-slate-200">Rewards</span>
              <div className="flex gap-1">
                {(
                  [
                    ['payout_usdc', 'USDC'],
                    ['compound_aero', 'Compound'],
                  ] as const
                ).map(([mode, label]) => (
                  <button
                    key={mode}
                    type="button"
                    onClick={() =>
                      actions.updatePrimaryStrategy((cur) => ({
                        ...cur,
                        compounding: mode,
                      }))
                    }
                    className={`rounded px-2 py-0.5 text-[11px] font-medium transition ${
                      primary.compounding === mode
                        ? 'bg-emerald-500/20 text-emerald-300 ring-1 ring-emerald-500/40'
                        : 'bg-slate-900 text-slate-400 hover:text-slate-200'
                    }`}
                  >
                    {label}
                  </button>
                ))}
              </div>
            </div>
            <p className="text-[11px] leading-snug text-slate-400">
              Take net rewards in USDC or auto-compound back into sAERO voting
              power.
            </p>
          </div>
        </div>
      )}

      {/* Liquidation Model (Gross vs Net live toggle) */}
      <div className="flex flex-col gap-2 rounded-lg border border-slate-800 bg-slate-950/60 p-3">
        <div className="text-xs font-semibold uppercase tracking-wide text-slate-400">
          Liquidation Model (Live)
        </div>
        <label className="flex items-center justify-between text-xs text-slate-200">
          <span>AMM Slippage &amp; Swap Fees</span>
          <input
            type="checkbox"
            checked={liquidation.apply_amm_slippage}
            onChange={(e) =>
              actions.setLiquidation({
                ...liquidation,
                apply_amm_slippage: e.target.checked,
              })
            }
            className="h-4 w-4 accent-emerald-500"
          />
        </label>
        <label className="flex items-center justify-between text-xs text-slate-200">
          <span>Deepest Token TVL Routing</span>
          <input
            type="checkbox"
            checked={liquidation.use_deepest_token_tvl}
            onChange={(e) =>
              actions.setLiquidation({
                ...liquidation,
                use_deepest_token_tvl: e.target.checked,
              })
            }
            className="h-4 w-4 accent-emerald-500"
          />
        </label>
        <label className="flex items-center justify-between text-xs text-slate-200">
          <span>Claim + Swap Gas ($)</span>
          <input
            type="number"
            min={0}
            step={0.01}
            value={liquidation.gas_per_claim_usd}
            onChange={(e) => {
              const val = Number(e.target.value);
              if (Number.isFinite(val) && val >= 0) {
                actions.setLiquidation({
                  ...liquidation,
                  gas_per_claim_usd: val,
                });
              }
            }}
            className="w-20 rounded border border-slate-700 bg-slate-900 px-2 py-1 text-right text-xs text-slate-100"
          />
        </label>
      </div>

      {/* Store & Audit Status */}
      {health && (
        <div className="mt-auto rounded-lg border border-slate-800 bg-slate-950/60 p-3 text-xs text-slate-400">
          <div className="mb-1 flex items-center gap-1.5 font-medium text-emerald-400">
            <ShieldCheck className="h-3.5 w-3.5" />
            Immutable Snapshot Store
          </div>
          <div>
            {health.market_days} finalized days ({health.start_date ?? '—'} ..{' '}
            {health.end_date ?? '—'})
          </div>
          <div>
            {health.voter_days} voter snapshots ·{' '}
            {audit ? `${audit.findings.length} audit findings` : 'auditing...'}
          </div>
        </div>
      )}
    </aside>
  );
}
