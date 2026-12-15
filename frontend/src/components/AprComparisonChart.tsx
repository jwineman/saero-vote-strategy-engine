import { useState } from 'react';
import {
  CartesianGrid,
  Legend,
  Line,
  LineChart,
  ResponsiveContainer,
  Tooltip,
  XAxis,
  YAxis,
} from 'recharts';
import { useBacktest } from '../state/BacktestProvider';
import { getCompetitorColor, type CompetitorResult } from '../types';

interface ChartRow {
  date: string;
  [competitorId: string]: string | number;
}

function buildChartRows(
  competitors: CompetitorResult[],
  cadence: 'weekly' | 'daily',
): ChartRow[] {
  const base = competitors[0]?.series ?? [];
  if (base.length === 0) return [];

  if (cadence === 'daily') {
    return base.map((pt, idx) => {
      const row: ChartRow = { date: pt.iso_date };
      for (const comp of competitors) {
        const val = comp.series[idx]?.annualized_apr_pct ?? 0;
        row[comp.id] = Number(val.toFixed(2));
      }
      return row;
    });
  }

  // Group into 7-day weekly buckets derived purely during render
  const buckets: ChartRow[] = [];
  for (let start = 0; start < base.length; start += 7) {
    const end = Math.min(base.length, start + 7);
    const label = base[end - 1].iso_date;
    const row: ChartRow = { date: label };
    for (const comp of competitors) {
      const slice = comp.series.slice(start, end);
      const avg =
        slice.reduce((acc, d) => acc + d.annualized_apr_pct, 0) /
        Math.max(1, slice.length);
      row[comp.id] = Number(avg.toFixed(2));
    }
    buckets.push(row);
  }
  return buckets;
}

export function AprComparisonChart() {
  const { state, actions } = useBacktest();
  const { result, cadence } = state;
  const [lockYAxis, setLockYAxis] = useState(true);

  const competitors = result?.competitors ?? [];
  const data = buildChartRows(competitors, cadence);
  const fixedYMax = cadence === 'weekly' ? 70 : 100;

  return (
    <section className="rounded-xl border border-slate-800 bg-slate-900/70 p-4">
      <div className="mb-4 flex flex-wrap items-center justify-between gap-2">
        <div>
          <h2 className="text-sm font-semibold text-slate-100">
            Realized APR Comparison (%)
          </h2>
          <p className="text-xs text-slate-400">
            All competitors settled identically against immutable finalized days
          </p>
        </div>
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() => setLockYAxis((v) => !v)}
            title="Keep Y-axis fixed when toggling strategy levers"
            className={`rounded-lg border px-2.5 py-1 text-xs font-medium transition ${
              lockYAxis
                ? 'border-emerald-500/40 bg-emerald-500/15 text-emerald-300'
                : 'border-slate-700 bg-slate-950 text-slate-400 hover:text-slate-200'
            }`}
          >
            {lockYAxis ? `Y: 0–${fixedYMax}%` : 'Y: Auto'}
          </button>
          <div className="inline-flex rounded-lg border border-slate-700 bg-slate-950 p-0.5 text-xs">
            {(['weekly', 'daily'] as const).map((mode) => (
              <button
                key={mode}
                type="button"
                onClick={() => actions.setCadence(mode)}
                className={`rounded-md px-2.5 py-1 capitalize transition ${
                  cadence === mode
                    ? 'bg-emerald-600 text-white'
                    : 'text-slate-400 hover:text-slate-200'
                }`}
              >
                {mode}
              </button>
            ))}
          </div>
        </div>
      </div>

      {data.length === 0 ? (
        <div className="flex h-72 items-center justify-center text-sm text-slate-400">
          No finalized days loaded yet.
        </div>
      ) : (
        <div className="h-80 w-full">
          <ResponsiveContainer width="100%" height="100%">
            <LineChart
              data={data}
              margin={{ top: 8, right: 16, left: 0, bottom: 8 }}
            >
              <CartesianGrid strokeDasharray="3 3" stroke="#1e293b" />
              <XAxis
                dataKey="date"
                tick={{ fill: '#94a3b8', fontSize: 11 }}
                tickLine={false}
              />
              <YAxis
                domain={lockYAxis ? [0, fixedYMax] : ['auto', 'auto']}
                allowDataOverflow={lockYAxis}
                tick={{ fill: '#94a3b8', fontSize: 11 }}
                tickLine={false}
                tickFormatter={(v: number) => `${v}%`}
              />
              <Tooltip
                contentStyle={{
                  backgroundColor: '#0f172a',
                  borderColor: '#334155',
                  borderRadius: '0.5rem',
                  fontSize: '12px',
                }}
                formatter={(val: number, name: string) => [
                  `${val.toFixed(2)}%`,
                  name,
                ]}
              />
              <Legend wrapperStyle={{ fontSize: '12px' }} />
              {competitors.map((c, idx) => (
                <Line
                  key={c.id}
                  type="monotone"
                  dataKey={c.id}
                  name={c.label}
                  stroke={getCompetitorColor(c.id, idx)}
                  strokeWidth={2}
                  dot={data.length <= 20}
                  activeDot={{ r: 5 }}
                />
              ))}
            </LineChart>
          </ResponsiveContainer>
        </div>
      )}
    </section>
  );
}
