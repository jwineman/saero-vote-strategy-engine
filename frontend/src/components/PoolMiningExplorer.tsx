import {
  ArrowDown,
  ArrowUp,
  ArrowUpDown,
  Download,
  Search,
} from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';
import { httpAeroProvider } from '../api';
import type { PoolMiningRow } from '../types';
import { Sparkline7d } from './Sparkline7d';

interface PoolMiningExplorerProps {
  stakeAero: number;
}

type SortField =
  | 'symbol'
  | 'median_7d_net_apr_pct'
  | 'latest_net_apr_pct'
  | 'apr_7d_stdev_pct'
  | 'trend_7d_delta'
  | 'vote_flow_3d_pct'
  | 'fee_usd'
  | 'bribe_usd'
  | 'forty_acres_weight_pct'
  | 'autopilot_weight_pct'
  | 'tvl_usd'
  | 'total_votes_aero';

type SortDirection = 'asc' | 'desc';

const DEFAULT_SORT_DIR: Record<SortField, SortDirection> = {
  symbol: 'asc',
  median_7d_net_apr_pct: 'desc',
  latest_net_apr_pct: 'desc',
  apr_7d_stdev_pct: 'asc',
  trend_7d_delta: 'desc',
  vote_flow_3d_pct: 'desc',
  fee_usd: 'desc',
  bribe_usd: 'desc',
  forty_acres_weight_pct: 'desc',
  autopilot_weight_pct: 'desc',
  tvl_usd: 'desc',
  total_votes_aero: 'desc',
};

function fmtUsd(n: number): string {
  if (n >= 1_000_000) return `$${(n / 1_000_000).toFixed(2)}M`;
  if (n >= 1_000) return `$${(n / 1_000).toFixed(1)}k`;
  return `$${n.toFixed(0)}`;
}

function getNumericSortValue(row: PoolMiningRow, field: Exclude<SortField, 'symbol'>): number | null {
  switch (field) {
    case 'trend_7d_delta': {
      const series = row.apr_7d_series;
      if (!series || series.length < 2) return null;
      return series[series.length - 1] - series[0];
    }
    case 'vote_flow_3d_pct':
      return row.vote_flow_3d_pct;
    default: {
      const val = row[field];
      return Number.isFinite(val) ? val : null;
    }
  }
}

interface SortButtonProps {
  field: SortField;
  label: string;
  activeField: SortField;
  direction: SortDirection;
  onSort: (field: SortField) => void;
}

function SortButton({
  field,
  label,
  activeField,
  direction,
  onSort,
}: SortButtonProps) {
  const isActive = activeField === field;
  return (
    <button
      type="button"
      onClick={() => onSort(field)}
      className={`group inline-flex items-center gap-1 rounded px-1 py-0.5 transition focus:outline-none focus:ring-1 focus:ring-emerald-500/60 ${
        isActive
          ? 'text-emerald-300'
          : 'text-slate-400 hover:bg-white/5 hover:text-slate-100'
      }`}
    >
      <span>{label}</span>
      {isActive ? (
        direction === 'asc' ? (
          <ArrowUp className="h-3 w-3 shrink-0 text-emerald-400" />
        ) : (
          <ArrowDown className="h-3 w-3 shrink-0 text-emerald-400" />
        )
      ) : (
        <ArrowUpDown className="h-3 w-3 shrink-0 text-slate-600 opacity-0 transition group-hover:opacity-100" />
      )}
    </button>
  );
}

export function PoolMiningExplorer({ stakeAero }: PoolMiningExplorerProps) {
  const [rows, setRows] = useState<PoolMiningRow[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const [query, setQuery] = useState('');
  const [minTvl, setMinTvl] = useState(50_000);
  const [minVotes, setMinVotes] = useState(100_000);
  const [sortBy, setSortBy] = useState<SortField>('median_7d_net_apr_pct');
  const [sortDir, setSortDir] = useState<SortDirection>('desc');

  const handleSort = (field: SortField) => {
    if (sortBy === field) {
      setSortDir((prev) => (prev === 'desc' ? 'asc' : 'desc'));
    } else {
      setSortBy(field);
      setSortDir(DEFAULT_SORT_DIR[field]);
    }
  };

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
    const dirMult = sortDir === 'asc' ? 1 : -1;

    return rows
      .filter((r) => r.tvl_usd >= minTvl && r.total_votes_aero >= minVotes)
      .filter(
        (r) =>
          !q ||
          r.symbol.toLowerCase().includes(q) ||
          r.pool_id.toLowerCase().includes(q),
      )
      .sort((a, b) => {
        if (sortBy === 'symbol') {
          return a.symbol.localeCompare(b.symbol) * dirMult;
        }
        const av = getNumericSortValue(a, sortBy);
        const bv = getNumericSortValue(b, sortBy);
        // Keep missing/null values at the bottom regardless of asc/desc.
        if (av === null && bv === null) return a.symbol.localeCompare(b.symbol);
        if (av === null) return 1;
        if (bv === null) return -1;
        if (av !== bv) return (av - bv) * dirMult;
        return b.median_7d_net_apr_pct - a.median_7d_net_apr_pct;
      });
  }, [rows, query, minTvl, minVotes, sortBy, sortDir]);

  const ariaSortFor = (fields: SortField[]): 'ascending' | 'descending' | 'none' => {
    if (!fields.includes(sortBy)) return 'none';
    return sortDir === 'asc' ? 'ascending' : 'descending';
  };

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
            gauges. Click any column header to sort.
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
        <div className="flex items-center justify-between gap-1 rounded-lg border border-white/10 bg-[#0B0D10] px-3 py-1.5 text-xs text-slate-400">
          <span>Sort</span>
          <div className="flex items-center gap-1">
            <select
              value={sortBy}
              onChange={(e) => {
                const next = e.target.value as SortField;
                setSortBy(next);
                setSortDir(DEFAULT_SORT_DIR[next]);
              }}
              className="bg-transparent text-slate-100 focus:outline-none"
            >
              <option value="median_7d_net_apr_pct">7d Med Net APR</option>
              <option value="latest_net_apr_pct">1d Net APR</option>
              <option value="apr_7d_stdev_pct">7d APR Volatility (SD)</option>
              <option value="trend_7d_delta">7d Trend Change</option>
              <option value="vote_flow_3d_pct">3d Vote Flow</option>
              <option value="fee_usd">24h Fees</option>
              <option value="bribe_usd">24h Bribes</option>
              <option value="forty_acres_weight_pct">40acres Weight</option>
              <option value="autopilot_weight_pct">Autopilot Weight</option>
              <option value="tvl_usd">TVL</option>
              <option value="total_votes_aero">Total Votes</option>
              <option value="symbol">Pool Name</option>
            </select>
            <button
              type="button"
              onClick={() => setSortDir((d) => (d === 'desc' ? 'asc' : 'desc'))}
              title={`Toggle sort direction (currently ${sortDir === 'desc' ? 'descending' : 'ascending'})`}
              className="rounded p-0.5 text-emerald-400 transition hover:bg-white/10"
            >
              {sortDir === 'asc' ? (
                <ArrowUp className="h-3.5 w-3.5" />
              ) : (
                <ArrowDown className="h-3.5 w-3.5" />
              )}
            </button>
          </div>
        </div>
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
              <th
                aria-sort={ariaSortFor(['symbol'])}
                className="px-3 py-2.5 font-medium"
              >
                <SortButton
                  field="symbol"
                  label="Pool"
                  activeField={sortBy}
                  direction={sortDir}
                  onSort={handleSort}
                />
              </th>
              <th
                aria-sort={ariaSortFor(['median_7d_net_apr_pct'])}
                className="px-3 py-2.5 text-right font-medium"
              >
                <SortButton
                  field="median_7d_net_apr_pct"
                  label="7d Med Net APR"
                  activeField={sortBy}
                  direction={sortDir}
                  onSort={handleSort}
                />
              </th>
              <th
                aria-sort={ariaSortFor(['latest_net_apr_pct', 'apr_7d_stdev_pct'])}
                className="px-3 py-2.5 text-right font-medium"
              >
                <div className="inline-flex items-center gap-0.5">
                  <SortButton
                    field="latest_net_apr_pct"
                    label="1d Net"
                    activeField={sortBy}
                    direction={sortDir}
                    onSort={handleSort}
                  />
                  <span className="text-slate-600">/</span>
                  <SortButton
                    field="apr_7d_stdev_pct"
                    label="SD"
                    activeField={sortBy}
                    direction={sortDir}
                    onSort={handleSort}
                  />
                </div>
              </th>
              <th
                aria-sort={ariaSortFor(['trend_7d_delta'])}
                className="px-3 py-2.5 text-center font-medium"
              >
                <SortButton
                  field="trend_7d_delta"
                  label="7d Trend"
                  activeField={sortBy}
                  direction={sortDir}
                  onSort={handleSort}
                />
              </th>
              <th
                aria-sort={ariaSortFor(['vote_flow_3d_pct'])}
                className="px-3 py-2.5 text-right font-medium"
              >
                <SortButton
                  field="vote_flow_3d_pct"
                  label="3d Flow"
                  activeField={sortBy}
                  direction={sortDir}
                  onSort={handleSort}
                />
              </th>
              <th
                aria-sort={ariaSortFor(['fee_usd', 'bribe_usd'])}
                className="px-3 py-2.5 text-right font-medium"
              >
                <div className="inline-flex items-center gap-0.5">
                  <SortButton
                    field="fee_usd"
                    label="Fees"
                    activeField={sortBy}
                    direction={sortDir}
                    onSort={handleSort}
                  />
                  <span className="text-slate-600">/</span>
                  <SortButton
                    field="bribe_usd"
                    label="Bribes"
                    activeField={sortBy}
                    direction={sortDir}
                    onSort={handleSort}
                  />
                </div>
              </th>
              <th
                aria-sort={ariaSortFor([
                  'forty_acres_weight_pct',
                  'autopilot_weight_pct',
                ])}
                className="px-3 py-2.5 text-right font-medium"
              >
                <div className="inline-flex items-center gap-0.5">
                  <SortButton
                    field="forty_acres_weight_pct"
                    label="40a"
                    activeField={sortBy}
                    direction={sortDir}
                    onSort={handleSort}
                  />
                  <span className="text-slate-600">/</span>
                  <SortButton
                    field="autopilot_weight_pct"
                    label="Auto %"
                    activeField={sortBy}
                    direction={sortDir}
                    onSort={handleSort}
                  />
                </div>
              </th>
              <th
                aria-sort={ariaSortFor(['tvl_usd', 'total_votes_aero'])}
                className="px-3 py-2.5 text-right font-medium"
              >
                <div className="inline-flex items-center gap-0.5">
                  <SortButton
                    field="tvl_usd"
                    label="TVL"
                    activeField={sortBy}
                    direction={sortDir}
                    onSort={handleSort}
                  />
                  <span className="text-slate-600">/</span>
                  <SortButton
                    field="total_votes_aero"
                    label="Votes"
                    activeField={sortBy}
                    direction={sortDir}
                    onSort={handleSort}
                  />
                </div>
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
