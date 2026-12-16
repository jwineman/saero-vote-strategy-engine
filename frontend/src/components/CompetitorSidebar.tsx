import { RefreshCw, ShieldCheck, SlidersHorizontal } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { useBacktest } from '../state/BacktestProvider';
import { getCompetitorColor } from '../types';
import { FilterPipelineEditor } from './FilterPipelineEditor';

function formatCommaNumber(raw: string): string {
  // Strip everything except digits and at most one decimal point.
  const cleaned = raw.replace(/[^0-9.]/g, '');
  if (!cleaned) return '';
  const dotIdx = cleaned.indexOf('.');
  const intRaw = dotIdx === -1 ? cleaned : cleaned.slice(0, dotIdx);
  const fracRaw =
    dotIdx === -1 ? null : cleaned.slice(dotIdx + 1).replace(/\./g, '');
  const intNormalized = intRaw.replace(/^0+(?=\d)/, '');
  const intFormatted = intNormalized.replace(/\B(?=(\d{3})+(?!\d))/g, ',');
  if (fracRaw === null) return intFormatted;
  return `${intFormatted || '0'}.${fracRaw}`;
}

function formatAeroValue(value: number): string {
  if (!Number.isFinite(value) || value <= 0) return '';
  return value.toLocaleString('en-US', { maximumFractionDigits: 4 });
}

function countNumericChars(str: string, upto: number): number {
  let count = 0;
  for (let i = 0; i < Math.min(upto, str.length); i++) {
    if ((str[i] >= '0' && str[i] <= '9') || str[i] === '.') count++;
  }
  return count;
}

function caretForNumericIndex(formatted: string, targetCount: number): number {
  if (targetCount <= 0) return 0;
  let seen = 0;
  for (let i = 0; i < formatted.length; i++) {
    if (
      (formatted[i] >= '0' && formatted[i] <= '9') ||
      formatted[i] === '.'
    ) {
      seen++;
      if (seen >= targetCount) return i + 1;
    }
  }
  return formatted.length;
}

export function CompetitorSidebar() {
  const { state, actions } = useBacktest();
  const {
    initialAero,
    competitors,
    liquidation,
    health,
    audit,
    loading,
    filterPipeline,
    wasmElapsedMs,
  } = state;

  const [aeroText, setAeroText] = useState(() => formatAeroValue(initialAero));
  const aeroInputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    const parsedCurrent = Number(aeroText.replace(/,/g, ''));
    if (parsedCurrent !== initialAero) {
      setAeroText(formatAeroValue(initialAero));
    }
    // Only sync when external initialAero state changes (e.g., wallet/NFT load).
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [initialAero]);

  const primary = competitors.find((c) => c.kind === 'simulated');
  const topN =
    primary && primary.policy.kind === 'default_strategy'
      ? primary.policy.top_n
      : 3;

  const updateTopN = (nextTopN: number) => {
    actions.updatePrimaryStrategy((cur) => {
      if (cur.policy.kind !== 'default_strategy') return cur;
      return {
        ...cur,
        policy: { ...cur.policy, top_n: nextTopN },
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
          ref={aeroInputRef}
          type="text"
          inputMode="decimal"
          value={aeroText}
          onChange={(e) => {
            const raw = e.target.value;
            const caret = e.target.selectionStart ?? raw.length;
            const numCharsBeforeCaret = countNumericChars(raw, caret);
            const formatted = formatCommaNumber(raw);
            setAeroText(formatted);

            const parsed = Number(formatted.replace(/,/g, ''));
            if (Number.isFinite(parsed) && parsed > 0) {
              actions.setInitialAero(parsed);
            }

            window.requestAnimationFrame(() => {
              const el = aeroInputRef.current;
              if (!el || document.activeElement !== el) return;
              const nextCaret = caretForNumericIndex(
                formatted,
                numCharsBeforeCaret,
              );
              el.setSelectionRange(nextCaret, nextCaret);
            });
          }}
          onBlur={() => {
            setAeroText(formatAeroValue(initialAero));
          }}
          className="rounded-lg border border-slate-700 bg-slate-950 px-3 py-2 text-sm tabular-nums text-slate-100 focus:border-emerald-500 focus:outline-none"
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

      {/* Editable JS Flightplan Filters (Local WASM) */}
      {primary && (
        <div className="flex flex-col gap-3 rounded-lg border border-slate-800 bg-slate-950/60 p-3">
          <div className="flex items-center justify-between">
            <div className="flex items-center gap-1.5 text-xs font-semibold uppercase tracking-wide text-emerald-400">
              <SlidersHorizontal className="h-3.5 w-3.5" />
              Flightplan Filters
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
                {filterPipeline.allocator.preset === 'equal_weight'
                  ? `Top ${topN} · ${primary.tranches}T`
                  : `WaterFill · ${primary.tranches}T`}
              </span>{' '}
              for your active voting power (Top 1·1T under 6k, Top 2·1T under
              15k, up to Top 12·3T at 800k+).
            </p>
          </label>

          {/* Pools per vote (Equal-Weight mode only) */}
          {filterPipeline.allocator.preset === 'equal_weight' && (
            <div className="flex flex-col gap-1.5 border-b border-slate-800/80 pb-2.5">
              <div className="flex items-center justify-between text-xs">
                <span className="font-medium text-slate-200">
                  Pools per Vote
                </span>
                <span className="font-mono text-[11px] text-emerald-300">
                  Top {topN}
                </span>
              </div>
              <div className="grid grid-cols-7 gap-1">
                {[1, 2, 3, 4, 6, 8, 12].map((n) => (
                  <button
                    key={n}
                    type="button"
                    onClick={() => {
                      actions.setAutoScale(false);
                      updateTopN(n);
                    }}
                    className={`rounded py-1 text-[11px] font-medium transition ${
                      topN === n
                        ? 'bg-emerald-500/20 text-emerald-300 ring-1 ring-emerald-500/40'
                        : 'bg-slate-900 text-slate-400 hover:text-slate-200'
                    }`}
                  >
                    {n}
                  </button>
                ))}
              </div>
              <p className="text-[11px] leading-snug text-slate-400">
                Tiny stacks (&lt;15k) save 1–4% gas in Top 1–2; mid stacks win
                in Top 3–4; 500k–1M+ fleets need Top 8–12 or WaterFill.
              </p>
            </div>
          )}

          {/* Editable JS Filter Pipeline */}
          <FilterPipelineEditor
            pipeline={filterPipeline}
            elapsedMs={wasmElapsedMs}
            loading={loading}
            error={state.error}
            onChange={actions.updateFilterPipeline}
            onResetAll={actions.resetFilterPipeline}
            onSwitchPreset={actions.switchAllocatorPreset}
          />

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
