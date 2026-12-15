import { useState } from 'react';
import { useBacktest } from '../state/BacktestProvider';

export function AllocationLog() {
  const { state } = useBacktest();
  const competitors = state.result?.competitors ?? [];
  const poolSymbols = state.result?.pool_symbols ?? {};
  const [selectedId, setSelectedId] = useState<string | null>(null);

  if (competitors.length === 0) return null;

  const active =
    competitors.find((c) => c.id === selectedId) ?? competitors[0];
  const latestDay = active.series[active.series.length - 1];
  if (!latestDay) return null;

  const sortedAllocs = Object.entries(latestDay.allocations)
    .sort(([, a], [, b]) => b - a)
    .slice(0, 12);

  return (
    <section className="rounded-xl border border-slate-800 bg-slate-900/70 p-4">
      <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
        <div>
          <h2 className="text-sm font-semibold text-slate-100">
            Latest Day Allocations ({latestDay.iso_date})
          </h2>
          <p className="text-xs text-slate-400">
            Joined strictly by canonical on-chain PoolId (top 12 pools shown)
          </p>
        </div>
        <div className="flex flex-wrap gap-1.5">
          {competitors.map((c) => (
            <button
              key={c.id}
              type="button"
              onClick={() => setSelectedId(c.id)}
              className={`rounded-md px-2.5 py-1 text-xs transition ${
                active.id === c.id
                  ? 'bg-slate-700 font-medium text-white'
                  : 'bg-slate-950 text-slate-400 hover:text-slate-200'
              }`}
            >
              {c.label}
            </button>
          ))}
        </div>
      </div>

      <div className="grid gap-2 sm:grid-cols-2 lg:grid-cols-3">
        {sortedAllocs.map(([poolId, weight]) => (
          <div
            key={poolId}
            className="flex items-center justify-between rounded-lg border border-slate-800 bg-slate-950/60 px-3 py-2 text-xs"
          >
            <div className="min-w-0 pr-2">
              <div className="truncate font-medium text-slate-200">
                {poolSymbols[poolId] ?? poolId.slice(0, 10)}
              </div>
              <div className="truncate font-mono text-[10px] text-slate-500">
                {poolId}
              </div>
            </div>
            <span className="shrink-0 font-semibold text-emerald-400">
              {(weight * 100).toFixed(1)}%
            </span>
          </div>
        ))}
      </div>
    </section>
  );
}
