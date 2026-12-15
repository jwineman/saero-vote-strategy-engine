import { Download, Search } from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';
import { httpAeroProvider } from '../api';
import type { PoolMiningRow } from '../types';
import { Sparkline7d } from './Sparkline7d';

interface PoolMiningExplorerProps {
  stakeAero: number;
}

type SortField =
  | 'median_7d_net_apr_pct'
  | 'latest_net_apr_pct'
  | 'tvl_usd'
  | 'total_votes_aero'
  | 'vote_flow_3d_pct'
  | 'forty_acres_weight_pct';

function fmtUsd(n: number): string {
  if (n >= 1_000_000) return `$${(n / 1_000_000).toFixed(2)}M`;
  if (n >= 1_000) return `$${(n / 1_000).toFixed(1)}k`;
  return `$${n.toFixed(0)}`;
}

export function PoolMiningExplorer({ stakeAero }: PoolMiningExplorerProps) {
  const [rows, setRows] = useState<PoolMiningRow[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const [query, setQuery] = useState('');
  const [minTvl, setMinTvl] = useState(50_000);
  const [minVotes, setMinVotes] = useState(100_000);
  const [sortBy, setSortBy] = useState<SortField>('median_7d_net_apr_pct');

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError(null);
    httpAeroProvider
      .fetchMiningPools(stakeAero)
      .then((data) => {
        if (!cancelled) setRows(data);
      })
      .catch((err: unknown) => {
        if (!cancelled) {
          setError(err instanceof Error ? err.message : String(err));
        }
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [stakeAero]);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    return rows
      .filter((r) => r.tvl_usd >= minTvl && r.total_votes_aero >= minVotes)
      .filter(
        (r) =>
          !q ||
          r.symbol.toLowerCase().includes(q) ||
          r.pool_id.toLowerCase().includes(q),
      )
      .sort((a, b) => {
        const av = a[sortBy] ?? -9999;
        const bv = b[sortBy] ?? -9999;
        return Number(bv) - Number(av);
      });
  }, [rows, query, minTvl, minVotes, sortBy]);

  return (
    <section className="rounded-xl border border-white/10 bg-[#12151B] p-5">
      <div className="mb-4 flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 className="text-sm font-semibold text-white">
            On-Chain Pool Signal &amp; Data Mining Explorer
          </h2>
          <p className="mt-0.5 text-xs text-slate-400">
            Inspect 7-day Net APR persistence, 3-day vote-flow crowding, fee vs.
            bribe mix, and 40acres/Autopilot weights across all indexed V3
            gauges.
          </p>
        </div>
        <a
          href={httpAeroProvider.miningPoolsCsvUrl(stakeAero)}
          download="aero_v3_pool_mining.csv"
          className="inline-flex items-center gap-1.5 rounded-lg border border-white/15 bg-[#0B0D10] px-3 py-1.5 text-xs font-medium text-slate-200 transition hover:border-emerald-500/50 hover:text-emerald-300"
        >
          <Download className="h-3.5 w-3.5" />
          Export CSV
        </a>
      </div>

      {/* Filters */}
      <div className="mb-4 grid grid-cols-1 gap-2.5 sm:grid-cols-4">
        <div className="relative">
          <Search className="pointer-events-none absolute top-2.5 left-2.5 h-3.5 w-3.5 text-slate-500" />
          <input
            type="text"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Filter symbol or 0x..."
            className="w-full rounded-lg border border-white/10 bg-[#0B0D10] py-1.5 pr-3 pl-8 text-xs text-slate-100 placeholder-slate-500 focus:border-emerald-500/60 focus:outline-none"
          />
        </div>
        <label className="flex items-center justify-between rounded-lg border border-white/10 bg-[#0B0D10] px-3 py-1.5 text-xs text-slate-400">
          <span>Min TVL</span>
          <select
            value={minTvl}
            onChange={(e) => setMinTvl(Number(e.target.value))}
            className="bg-transparent font-mono text-slate-100 focus:outline-none"
          >
            <option value={0}>$0</option>
            <option value={50_000}>$50k</option>
            <option value={250_000}>$250k</option>
            <option value={1_000_000}>$1M</option>
          </select>
        </label>
        <label className="flex items-center justify-between rounded-lg border border-white/10 bg-[#0B0D10] px-3 py-1.5 text-xs text-slate-400">
          <span>Min Votes</span>
          <select
            value={minVotes}
            onChange={(e) => setMinVotes(Number(e.target.value))}
            className="bg-transparent font-mono text-slate-100 focus:outline-none"
          >
            <option value={0}>0</option>
            <option value={100_000}>100k</option>
            <option value={250_000}>250k</option>
            <option value={1_000_000}>1M</option>
          </select>
        </label>
        <label className="flex items-center justify-between rounded-lg border border-white/10 bg-[#0B0D10] px-3 py-1.5 text-xs text-slate-400">
          <span>Sort</span>
          <select
            value={sortBy}
            onChange={(e) => setSortBy(e.target.value as SortField)}
            className="bg-transparent text-slate-100 focus:outline-none"
          >
            <option value="median_7d_net_apr_pct">7d Med Net APR</option>
            <option value="latest_net_apr_pct">1d Net APR</option>
            <option value="vote_flow_3d_pct">3d Vote Flow</option>
            <option value="total_votes_aero">Total Votes</option>
            <option value="tvl_usd">TVL</option>
            <option value="forty_acres_weight_pct">40acres Weight</option>
          </select>
        </label>
      </div>

      {error && (
        <div className="mb-3 rounded-lg border border-rose-500/40 bg-rose-950/40 px-3 py-2 text-xs text-rose-200">
          {error}
        </div>
      )}

      <div className="overflow-x-auto rounded-lg border border-white/10">
        <table className="w-full text-left text-xs">
          <thead className="border-b border-white/10 bg-[#0B0D10] text-[11px] text-slate-400">
            <tr>
              <th className="px-3 py-2.5 font-medium">Pool</th>
              <th className="px-3 py-2.5 text-right font-medium">
                7d Med Net APR
              </th>
              <th className="px-3 py-2.5 text-right font-medium">
                1d Net / SD
              </th>
              <th className="px-3 py-2.5 text-center font-medium">7d Trend</th>
              <th className="px-3 py-2.5 text-right font-medium">3d Flow</th>
              <th className="px-3 py-2.5 text-right font-medium">
                Fees / Bribes
              </th>
              <th className="px-3 py-2.5 text-right font-medium">
                40a / Auto %
              </th>
              <th className="px-3 py-2.5 text-right font-medium">
                TVL / Votes
              </th>
            </tr>
          </thead>
          <tbody className="divide-y divide-white/5">
            {loading ? (
              <tr>
                <td
                  colSpan={8}
                  className="px-3 py-8 text-center text-slate-400"
                >
                  Loading indexed V3 pools…
                </td>
              </tr>
            ) : (
              filtered.slice(0, 60).map((r) => (
                <tr key={r.pool_id} className="hover:bg-white/[0.02]">
                  <td className="px-3 py-2.5">
                    <div className="font-medium text-white">{r.symbol}</div>
                    <div className="font-mono text-[10px] text-slate-500">
                      {r.pool_id.slice(0, 10)}…
                    </div>
                  </td>
                  <td className="px-3 py-2.5 text-right font-semibold text-emerald-400 tabular-nums">
                    {r.median_7d_net_apr_pct.toFixed(2)}%
                  </td>
                  <td className="px-3 py-2.5 text-right tabular-nums">
                    <div className="text-slate-200">
                      {r.latest_net_apr_pct.toFixed(1)}%
                    </div>
                    <div className="text-[10px] text-slate-500">
                      σ {r.apr_7d_stdev_pct.toFixed(1)}%
                    </div>
                  </td>
                  <td className="px-3 py-2.5 text-center">
                    <Sparkline7d values={r.apr_7d_series} />
                  </td>
                  <td className="px-3 py-2.5 text-right tabular-nums">
                    {r.vote_flow_3d_pct == null ? (
                      <span className="text-slate-500">—</span>
                    ) : (
                      <span
                        className={
                          r.vote_flow_3d_pct > 25
                            ? 'text-amber-300'
                            : r.vote_flow_3d_pct < -10
                              ? 'text-emerald-300'
                              : 'text-slate-400'
                        }
                      >
                        {r.vote_flow_3d_pct >= 0 ? '+' : ''}
                        {r.vote_flow_3d_pct.toFixed(1)}%
                      </span>
                    )}
                  </td>
                  <td className="px-3 py-2.5 text-right tabular-nums">
                    <div className="text-slate-200">{fmtUsd(r.fee_usd)}</div>
                    <div className="text-[10px] text-slate-500">
                      bribe {fmtUsd(r.bribe_usd)}
                    </div>
                  </td>
                  <td className="px-3 py-2.5 text-right tabular-nums">
                    <span className="text-blue-300">
                      {r.forty_acres_weight_pct.toFixed(1)}%
                    </span>
                    <span className="text-slate-600"> / </span>
                    <span className="text-slate-300">
                      {r.autopilot_weight_pct.toFixed(1)}%
                    </span>
                  </td>
                  <td className="px-3 py-2.5 text-right tabular-nums">
                    <div className="text-slate-200">{fmtUsd(r.tvl_usd)}</div>
                    <div className="text-[10px] text-slate-500">
                      {(r.total_votes_aero / 1e6).toFixed(2)}M
                    </div>
                  </td>
                </tr>
              ))
            )}
          </tbody>
        </table>
      </div>
      <div className="mt-2 text-right text-[11px] text-slate-500 tabular-nums">
        Showing {Math.min(filtered.length, 60)} of {filtered.length} matching
        pools ({rows.length} total indexed)
      </div>
    </section>
  );
}
