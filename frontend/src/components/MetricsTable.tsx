import { useBacktest } from '../state/BacktestProvider';
import { getCompetitorColor } from '../types';

export function MetricsTable() {
  const { state } = useBacktest();
  const competitors = state.result?.competitors ?? [];

  if (competitors.length === 0) return null;

  // Sort by Realized APR descending while preserving each competitor's palette color.
  const ranked = competitors
    .map((c, idx) => ({
      competitor: c,
      color: getCompetitorColor(c.id, idx),
    }))
    .sort(
      (a, b) =>
        b.competitor.metrics.realized_apr_pct -
        a.competitor.metrics.realized_apr_pct,
    );

  return (
    <section className="overflow-x-auto rounded-xl border border-slate-800 bg-slate-900/70 p-4">
      <h2 className="mb-3 text-sm font-semibold text-slate-100">
        Performance Summary
      </h2>
      <table className="w-full text-left text-xs">
        <thead>
          <tr className="border-b border-slate-800 text-slate-400">
            <th className="pb-2 pr-4 font-medium">Competitor</th>
            <th className="pb-2 px-3 text-right font-medium">Realized APR</th>
            <th className="pb-2 px-3 text-right font-medium">
              Avg Weekly Revenue
            </th>
            <th className="pb-2 px-3 text-right font-medium">APR Volatility</th>
            <th className="pb-2 px-3 text-right font-medium">Final sAERO</th>
            <th className="pb-2 pl-3 text-right font-medium">Days</th>
          </tr>
        </thead>
        <tbody className="divide-y divide-slate-800/70">
          {ranked.map(({ competitor: c, color }) => (
            <tr key={c.id} className="hover:bg-slate-800/40">
              <td className="py-2.5 pr-4 font-medium text-slate-100">
                <span className="inline-flex items-center gap-2">
                  <span
                    className="h-2.5 w-2.5 rounded-full"
                    style={{ backgroundColor: color }}
                  />
                  {c.label}
                </span>
              </td>
              <td className="py-2.5 px-3 text-right font-semibold text-emerald-400">
                {c.metrics.realized_apr_pct.toFixed(2)}%
              </td>
              <td className="py-2.5 px-3 text-right font-mono text-slate-200 tabular-nums">
                $
                {(
                  (c.metrics.total_revenue_usd /
                    Math.max(1, c.metrics.days_evaluated)) *
                  7
                ).toLocaleString(undefined, {
                  minimumFractionDigits: 2,
                  maximumFractionDigits: 2,
                })}
              </td>
              <td className="py-2.5 px-3 text-right text-slate-300">
                {c.metrics.apr_volatility_pct.toFixed(2)}%
              </td>
              <td className="py-2.5 px-3 text-right text-slate-300">
                {c.metrics.final_aero_balance.toLocaleString(undefined, {
                  maximumFractionDigits: 1,
                })}
              </td>
              <td className="py-2.5 pl-3 text-right text-slate-400">
                {c.metrics.days_evaluated}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </section>
  );
}
