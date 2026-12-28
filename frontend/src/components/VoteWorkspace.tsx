import {
  AlertTriangle,
  Calendar,
  Check,
  ChevronDown,
  ChevronUp,
  Clock,
  Copy,
  RefreshCw,
  Search,
  ShieldCheck,
  Wallet,
} from 'lucide-react';
import { useCallback, useEffect, useMemo, useState } from 'react';
import { wasmEngineClient } from '../engine/wasmEngineClient';
import { useBacktest } from '../state/BacktestProvider';
import {
  DEFAULT_STRATEGY,
  recommendedScaleParams,
  type LiveNftState,
  type StrategySpec,
  type VoteRecommendation,
} from '../types';
import { Sparkline7d } from './Sparkline7d';

function formatAero(n: number): string {
  return n.toLocaleString(undefined, { maximumFractionDigits: 0 });
}

function formatUsd(n: number): string {
  if (Math.abs(n) >= 1_000_000) return `$${(n / 1_000_000).toFixed(2)}M`;
  if (Math.abs(n) >= 1_000) return `$${(n / 1_000).toFixed(1)}k`;
  return `$${n.toFixed(0)}`;
}

function formatCooldown(nft: LiveNftState): { label: string; tone: 'emerald' | 'amber' | 'slate' } {
  if (nft.cooldown_unlock_ts == null) {
    return { label: 'Check 40a cooldown', tone: 'slate' };
  }
  const now = Math.floor(Date.now() / 1000);
  if (nft.is_unlocked_now || now >= nft.cooldown_unlock_ts) {
    return { label: 'Unlocked', tone: 'emerald' };
  }
  const rem = nft.cooldown_unlock_ts - now;
  const hrs = Math.floor(rem / 3600);
  const mins = Math.floor((rem % 3600) / 60);
  return { label: `Locked ${hrs}h ${mins}m`, tone: 'amber' };
}

function shortAddr(addr: string): string {
  if (addr.length <= 12) return addr;
  return `${addr.slice(0, 6)}…${addr.slice(-4)}`;
}

export function VoteWorkspace() {
  const { state: backtestState, actions: backtestActions } = useBacktest();
  const activeStrategy: StrategySpec = useMemo(() => {
    const sim = backtestState.competitors.find((c) => c.kind === 'simulated');
    return sim ? sim.policy : DEFAULT_STRATEGY;
  }, [backtestState.competitors]);

  const [nftIdInput, setNftIdInput] = useState('');
  const [nftQuery, setNftQuery] = useState('');
  const [nftSort, setNftSort] = useState<'power' | 'unlocked' | 'id'>('power');
  const [hideZeroPower, setHideZeroPower] = useState(true);
  const [lockDays, setLockDays] = useState<2 | 3 | 4>(2);
  const activeTopN =
    activeStrategy.kind === 'water_fill_persistent'
      ? 3
      : activeStrategy.top_n;
  const [topN, setTopN] = useState<number>(activeTopN);

  useEffect(() => {
    setTopN(activeTopN);
  }, [activeTopN]);

  const nfts = backtestState.walletNfts;
  const poolSymbols = backtestState.walletPoolSymbols;
  const walletAsOfTs = backtestState.walletAsOfTs;
  const walletCached = backtestState.walletCached;
  const loadingNfts = backtestState.walletLoading;
  const nftError = backtestState.walletError;

  const [recommendation, setRecommendation] =
    useState<VoteRecommendation | null>(null);
  const [recElapsedMs, setRecElapsedMs] = useState<number | null>(null);
  const [loadingRec, setLoadingRec] = useState(false);
  const [recError, setRecError] = useState<string | null>(null);
  const { filterPipeline, liquidation } = backtestState;
  const enabledFilterCount = useMemo(
    () => filterPipeline.filters.filter((f) => f.enabled).length,
    [filterPipeline.filters],
  );

  const [checkedPools, setCheckedPools] = useState<Record<string, boolean>>({});
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [showRejected, setShowRejected] = useState(false);

  const visibleNfts = useMemo(() => {
    const q = nftQuery.trim().toLowerCase();
    const filtered = nfts.filter((n) => {
      if (hideZeroPower && n.voting_power_aero <= 0.01) return false;
      if (!q) return true;
      const custody = n.custody === 'forty_acres' ? '40acres 40a' : 'wallet';
      return (
        String(n.token_id).includes(q) ||
        `#${n.token_id}`.includes(q) ||
        custody.includes(q)
      );
    });
    return [...filtered].sort((a, b) => {
      if (nftSort === 'id') return a.token_id - b.token_id;
      if (nftSort === 'unlocked') {
        const ua = a.is_unlocked_now ? 1 : 0;
        const ub = b.is_unlocked_now ? 1 : 0;
        if (ub !== ua) return ub - ua;
      }
      return b.voting_power_aero - a.voting_power_aero;
    });
  }, [nfts, hideZeroPower, nftQuery, nftSort]);

  // If wallet is in "All NFTs" aggregate mode (`selectedNftId === null`), show
  // the first active NFT's vote ticket on the Vote tab until the user picks one.
  const selectedTokenId = useMemo(() => {
    if (backtestState.selectedNftId !== null) {
      return backtestState.selectedNftId;
    }
    const firstActive =
      nfts.find((n) => n.voting_power_aero > 0.01) ?? nfts[0] ?? null;
    return firstActive ? firstActive.token_id : null;
  }, [backtestState.selectedNftId, nfts]);

  const setSelectedTokenId = useCallback(
    (tid: number | null) => {
      backtestActions.selectNft(tid);
    },
    [backtestActions],
  );

  const selectedNft = useMemo(
    () => nfts.find((n) => n.token_id === selectedTokenId) ?? null,
    [nfts, selectedTokenId],
  );

  const loadSingleNft = useCallback(
    async (rawId: string) => {
      const tid = Number.parseInt(rawId.trim(), 10);
      setRecommendation(null);
      await backtestActions.loadSingleNft(tid);
    },
    [backtestActions],
  );

  useEffect(() => {
    if (!selectedNft) return;
    let cancelled = false;
    setLoadingRec(true);
    setRecError(null);
    setCheckedPools({});

    wasmEngineClient
      .runLocalRecommendation({
        stakeAero: selectedNft.voting_power_aero,
        currentAllocations: selectedNft.current_allocations,
        liquidation,
        topN,
        lockDays,
        probeMode: filterPipeline.allocator.preset === 'water_fill',
        useLiveVotes: true,
        filters: filterPipeline.filters,
        allocator: filterPipeline.allocator,
      })
      .then(({ recommendation: rec, elapsedMs }) => {
        if (!cancelled) {
          setRecommendation(rec);
          setRecElapsedMs(elapsedMs);
        }
      })
      .catch((err: unknown) => {
        if (!cancelled) {
          setRecError(err instanceof Error ? err.message : String(err));
        }
      })
      .finally(() => {
        if (!cancelled) setLoadingRec(false);
      });

    return () => {
      cancelled = true;
    };
  }, [selectedNft, topN, lockDays, filterPipeline, liquidation]);

  const copyText = useCallback((key: string, text: string) => {
    void navigator.clipboard.writeText(text);
    setCopiedKey(key);
    window.setTimeout(() => {
      setCopiedKey((prev) => (prev === key ? null : prev));
    }, 1600);
  }, []);

  const copyFullTicket = useCallback(() => {
    if (!recommendation || !selectedNft) return;
    const lines = [
      `sAERO NFT #${selectedNft.token_id} (${formatAero(selectedNft.voting_power_aero)} AERO) — Optimal Manual Vote (${recommendation.as_of_day})`,
      `Est. Net APR: ${recommendation.est_portfolio_net_apr_pct.toFixed(2)}%${
        recommendation.delta_vs_40a_apr_pct != null
          ? ` (${recommendation.delta_vs_40a_apr_pct >= 0 ? '+' : ''}${recommendation.delta_vs_40a_apr_pct.toFixed(2)}% vs 40acres Relayer)`
          : ''
      }`,
      '',
      ...recommendation.target_pools.map(
        (p) =>
          `${String(p.target_weight_pct).padStart(3, ' ')}%  ${p.symbol} (${p.fee_tier_bps / 100}%)  ${p.pool_id}`,
      ),
    ];
    copyText('full-ticket', lines.join('\n'));
  }, [recommendation, selectedNft, copyText]);

  const sumPct = useMemo(
    () =>
      recommendation?.target_pools.reduce(
        (acc, p) => acc + p.target_weight_pct,
        0,
      ) ?? 0,
    [recommendation],
  );

  const completedCount = useMemo(
    () =>
      recommendation?.target_pools.filter((p) => checkedPools[p.pool_id])
        .length ?? 0,
    [recommendation, checkedPools],
  );

  return (
    <div className="mx-auto flex max-w-5xl flex-col gap-5">
      {/* Compact top bar: active wallet context + Direct NFT ID lookup */}
      <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-white/10 bg-[#12151B] px-4 py-3">
        <div className="flex flex-wrap items-center gap-2 text-xs">
          <Wallet className="h-4 w-4 text-emerald-400" />
          <span className="font-medium text-white">
            {selectedNft
              ? `NFT #${selectedNft.token_id} (${formatAero(selectedNft.voting_power_aero)} sAERO)`
              : 'Enter a wallet in the header or look up an NFT ID'}
          </span>
          <span className="rounded-full border border-emerald-500/30 bg-emerald-500/10 px-2 py-0.5 text-[11px] font-medium text-emerald-300">
            Read-Only
          </span>
          {walletAsOfTs !== null && (
            <span className="rounded-full border border-white/10 bg-[#0B0D10] px-2 py-0.5 text-[11px] text-slate-400">
              {walletCached ? 'Cached' : 'Live'} ·{' '}
              {new Date(walletAsOfTs * 1000).toLocaleString()}
            </span>
          )}
        </div>

        <form
          onSubmit={(e) => {
            e.preventDefault();
            void loadSingleNft(nftIdInput);
          }}
          className="flex items-center gap-1.5"
        >
          <input
            type="text"
            value={nftIdInput}
            onChange={(e) => setNftIdInput(e.target.value)}
            placeholder="Direct NFT #ID…"
            className="w-36 rounded-lg border border-white/10 bg-[#0B0D10] px-2.5 py-1.5 font-mono text-xs text-slate-100 placeholder-slate-500 focus:border-emerald-500/60 focus:outline-none"
          />
          <button
            type="submit"
            disabled={loadingNfts || !nftIdInput.trim()}
            className="inline-flex items-center gap-1 rounded-lg border border-white/15 bg-slate-800 px-2.5 py-1.5 text-xs font-medium text-white transition hover:bg-slate-700 disabled:opacity-40"
          >
            {loadingNfts ? (
              <RefreshCw className="h-3.5 w-3.5 animate-spin" />
            ) : (
              <Search className="h-3.5 w-3.5" />
            )}
            Lookup
          </button>
        </form>
      </div>

      {nftError && (
        <div className="flex items-center gap-2 rounded-xl border border-rose-500/40 bg-rose-950/40 px-4 py-2.5 text-xs text-rose-200">
          <AlertTriangle className="h-4 w-4 shrink-0 text-rose-400" />
          <span>{nftError}</span>
        </div>
      )}

      {/* Selected NFT Optimal Vote Ticket (above the fold) */}
      {selectedNft && (
        <section className="rounded-xl border border-white/10 bg-[#12151B] p-5">
          <div className="flex flex-wrap items-start justify-between gap-4 border-b border-white/10 pb-4">
            <div>
              <div className="flex flex-wrap items-center gap-2">
                <h2 className="text-base font-semibold text-white">
                  Wingman Flightplan ·{' '}
                  <span className="font-mono text-emerald-300">
                    NFT #{selectedNft.token_id}
                  </span>
                </h2>
                {recommendation?.used_live_votes && (
                  <span className="inline-flex items-center gap-1 rounded-full border border-emerald-500/30 bg-emerald-500/10 px-2 py-0.5 text-[11px] text-emerald-300">
                    <ShieldCheck className="h-3 w-3" />
                    Live Base Votes
                  </span>
                )}
                <span className="inline-flex items-center gap-1 rounded-full border border-white/10 bg-[#0B0D10] px-2 py-0.5 font-mono text-[10px] text-slate-300">
                  Local WASM · {enabledFilterCount} Filters
                  {recElapsedMs !== null ? ` · ${recElapsedMs}ms` : ''}
                </span>
              </div>
              <p className="mt-1 text-xs text-slate-400">
                Stack:{' '}
                <strong className="text-slate-200 tabular-nums">
                  {formatAero(selectedNft.voting_power_aero)} AERO
                </strong>
                {recommendation
                  ? ` (~${formatUsd(recommendation.stake_usd)} @ $${recommendation.aero_price_usd.toFixed(3)}) · Snapshot ${recommendation.as_of_day}`
                  : ''}
              </p>
            </div>

            <div className="flex flex-wrap items-center gap-3">
              {filterPipeline.allocator.preset !== 'water_fill' && (
                <div className="flex items-center gap-1 text-xs text-slate-400">
                  <span className="mr-0.5">Pools:</span>
                  {[1, 2, 3, 4, 6, 8, 12].map((n) => (
                    <button
                      key={n}
                      type="button"
                      onClick={() => setTopN(n)}
                      className={`rounded border px-2 py-1 font-mono text-xs transition ${
                        topN === n
                          ? 'border-emerald-500/60 bg-emerald-500/15 text-emerald-300'
                          : 'border-white/10 bg-[#0B0D10] text-slate-400 hover:text-white'
                      }`}
                    >
                      {n}
                    </button>
                  ))}
                </div>
              )}
              <div className="flex items-center gap-1 text-xs text-slate-400">
                <span className="mr-0.5">Hold:</span>
                {([2, 3, 4] as const).map((d) => (
                  <button
                    key={d}
                    type="button"
                    onClick={() => setLockDays(d)}
                    title={
                      d === 2
                        ? '~47h Allocation Cooldown (2 UTC days on daily grid)'
                        : d === 3
                          ? '72h hold (e.g., Fri–Sun weekend leg)'
                          : '96h hold (e.g., Mon–Thu Wall-Street weekday leg)'
                    }
                    className={`rounded border px-2 py-1 font-mono text-xs transition ${
                      lockDays === d
                        ? 'border-emerald-500/60 bg-emerald-500/15 text-emerald-300'
                        : 'border-white/10 bg-[#0B0D10] text-slate-400 hover:text-white'
                    }`}
                  >
                    {d === 2 ? '47h' : d === 3 ? '72h' : '96h'}
                  </button>
                ))}
              </div>
              <button
                type="button"
                data-cta="primary"
                onClick={copyFullTicket}
                disabled={!recommendation}
                className="inline-flex items-center gap-2 rounded-lg bg-emerald-500 px-3.5 py-2 text-xs font-semibold text-slate-950 transition hover:bg-emerald-400 disabled:opacity-50"
              >
                {copiedKey === 'full-ticket' ? (
                  <>
                    <Check className="h-3.5 w-3.5" />
                    Copied Ticket
                  </>
                ) : (
                  <>
                    <Copy className="h-3.5 w-3.5" />
                    Copy Vote Ticket
                  </>
                )}
              </button>
            </div>
          </div>

          {recError && (
            <div className="mt-4 flex items-center gap-2 rounded-lg border border-rose-500/40 bg-rose-950/40 px-3 py-2 text-xs text-rose-200">
              <AlertTriangle className="h-4 w-4 shrink-0 text-rose-400" />
              <span>{recError}</span>
            </div>
          )}

          {loadingRec && (
            <div className="py-10 text-center text-xs text-slate-400">
              Querying live Base gauge votes and computing post-dilution Net APR…
            </div>
          )}

          {!loadingRec && recommendation && (
            <div className="mt-4 flex flex-col gap-5">
              {/* Savings-First KPI Strip */}
              <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
                <div className="rounded-lg border border-white/10 bg-[#0B0D10] p-3.5">
                  <div className="text-[11px] text-slate-400">
                    Expected Net APR (7d Med, Post-Gas &amp; Slippage)
                  </div>
                  <div className="mt-1 text-xl font-semibold text-emerald-400 tabular-nums">
                    {recommendation.est_portfolio_net_apr_pct.toFixed(2)}%
                  </div>
                  <div className="mt-0.5 text-[11px] text-slate-500 tabular-nums">
                    Gross headline:{' '}
                    {recommendation.est_portfolio_gross_apr_pct.toFixed(2)}%
                  </div>
                </div>

                <div className="rounded-lg border border-white/10 bg-[#0B0D10] p-3.5">
                  <div className="text-[11px] text-slate-400">
                    Edge vs. 40acres Relayer
                  </div>
                  <div
                    className={`mt-1 text-xl font-semibold tabular-nums ${
                      (recommendation.delta_vs_40a_apr_pct ?? 0) >= 0
                        ? 'text-emerald-400'
                        : 'text-amber-400'
                    }`}
                  >
                    {recommendation.delta_vs_40a_apr_pct != null
                      ? `${recommendation.delta_vs_40a_apr_pct >= 0 ? '+' : ''}${recommendation.delta_vs_40a_apr_pct.toFixed(2)}%`
                      : '—'}
                  </div>
                  <div className="mt-0.5 text-[11px] text-slate-500 tabular-nums">
                    {recommendation.delta_vs_40a_usd_yr != null
                      ? `${recommendation.delta_vs_40a_usd_yr >= 0 ? '+' : ''}${formatUsd(recommendation.delta_vs_40a_usd_yr)}/yr on this NFT`
                      : 'No 40acres baseline'}
                  </div>
                </div>

                <div className="rounded-lg border border-white/10 bg-[#0B0D10] p-3.5">
                  <div className="text-[11px] text-slate-400">
                    Manual Entry Progress
                  </div>
                  <div className="mt-1 text-xl font-semibold text-white tabular-nums">
                    {completedCount} / {recommendation.target_pools.length}{' '}
                    <span className="text-xs font-normal text-slate-400">
                      pools entered
                    </span>
                  </div>
                  <div className="mt-0.5 text-[11px] text-slate-500 tabular-nums">
                    Weight sum check:{' '}
                    <span
                      className={
                        sumPct === 100 ? 'text-emerald-400' : 'text-rose-400'
                      }
                    >
                      {sumPct}%
                    </span>
                  </div>
                </div>
              </div>

              {/* Wall-Street Sync & Lockup Calendar Cue */}
              {recommendation.lock_days != null &&
                recommendation.weekend_days_in_lockup != null && (
                  <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-sky-500/20 bg-sky-950/20 px-3.5 py-2.5 text-xs text-slate-300">
                    <div className="flex items-center gap-2">
                      <Calendar className="h-4 w-4 shrink-0 text-sky-400" />
                      <span>
                        <strong className="text-sky-200">
                          Wall-Street Calendar ({recommendation.lock_days}d hold):
                        </strong>{' '}
                        {recommendation.weekend_days_in_lockup === 0 ? (
                          <>
                            0 weekend days ahead — tokenized equities (*c) scored
                            at full Mon–Fri strength.
                          </>
                        ) : (
                          <>
                            {recommendation.weekend_days_in_lockup} of{' '}
                            {recommendation.lock_days} days fall on Sat/Sun —
                            trimming tokenized equities into 24/7 crypto pools.
                          </>
                        )}
                      </span>
                    </div>
                    <span className="text-[11px] text-slate-400">
                      Tip: Mon 00:00 UTC (96h) + Fri 00:00 UTC (72h) aligns 1T
                      NFTs with US market hours · Rec. for this NFT: Top{' '}
                      {recommendedScaleParams(selectedNft.voting_power_aero).top_n}
                    </span>
                  </div>
                )}

              {/* Target Pools Table */}
              <div className="overflow-x-auto rounded-lg border border-white/10">
                <table className="w-full text-left text-xs">
                  <thead className="border-b border-white/10 bg-[#0B0D10] text-[11px] text-slate-400">
                    <tr>
                      <th className="px-3 py-2.5 font-medium">Done</th>
                      <th className="px-3 py-2.5 font-medium">
                        Pool (Click to Copy Address)
                      </th>
                      <th className="px-3 py-2.5 text-right font-medium">
                        Current → Target %
                      </th>
                      <th className="px-3 py-2.5 text-right font-medium">
                        7d Med Net APR
                      </th>
                      <th className="px-3 py-2.5 text-center font-medium">
                        7d Trend
                      </th>
                      <th className="px-3 py-2.5 text-right font-medium">
                        3d Vote Flow
                      </th>
                      <th className="px-3 py-2.5 text-right font-medium">
                        TVL / Votes
                      </th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-white/5">
                    {recommendation.target_pools.map((p) => {
                      const done = Boolean(checkedPools[p.pool_id]);
                      const vf = p.vote_flow_3d_pct;
                      return (
                        <tr
                          key={p.pool_id}
                          className={`transition ${
                            done
                              ? 'bg-emerald-950/20 opacity-60'
                              : 'hover:bg-white/[0.02]'
                          }`}
                        >
                          <td className="px-3 py-3">
                            <input
                              type="checkbox"
                              checked={done}
                              onChange={(e) =>
                                setCheckedPools((prev) => ({
                                  ...prev,
                                  [p.pool_id]: e.target.checked,
                                }))
                              }
                              className="h-4 w-4 cursor-pointer rounded border-slate-600 bg-slate-900 accent-emerald-500"
                              aria-label={`Mark ${p.symbol} entered`}
                            />
                          </td>
                          <td className="px-3 py-3">
                            <div className="font-medium text-white">
                              {p.symbol}
                            </div>
                            <button
                              type="button"
                              onClick={() => copyText(p.pool_id, p.pool_id)}
                              className="mt-0.5 inline-flex items-center gap-1 font-mono text-[11px] text-slate-400 hover:text-emerald-300"
                            >
                              {shortAddr(p.pool_id)}
                              {copiedKey === p.pool_id ? (
                                <Check className="h-3 w-3 text-emerald-400" />
                              ) : (
                                <Copy className="h-3 w-3" />
                              )}
                            </button>
                          </td>
                          <td className="px-3 py-3 text-right tabular-nums">
                            <div className="flex items-center justify-end gap-1.5">
                              <span className="text-slate-500">
                                {p.current_weight_pct}% →
                              </span>
                              <span className="rounded bg-emerald-500/15 px-2 py-0.5 font-mono text-sm font-bold text-emerald-300">
                                {p.target_weight_pct}%
                              </span>
                            </div>
                            {p.delta_weight_pct !== 0 && (
                              <div
                                className={`mt-0.5 text-[10px] ${
                                  p.delta_weight_pct > 0
                                    ? 'text-emerald-400'
                                    : 'text-amber-400'
                                }`}
                              >
                                {p.delta_weight_pct > 0 ? '+' : ''}
                                {p.delta_weight_pct}%
                              </div>
                            )}
                          </td>
                          <td className="px-3 py-3 text-right tabular-nums">
                            <div className="font-semibold text-white">
                              {p.median_7d_net_apr_pct.toFixed(2)}%
                            </div>
                            <div className="text-[10px] text-slate-500">
                              1d: {p.est_net_apr_pct.toFixed(1)}%
                            </div>
                          </td>
                          <td className="px-3 py-3 text-center">
                            <Sparkline7d values={p.apr_7d_series} />
                          </td>
                          <td className="px-3 py-3 text-right tabular-nums">
                            {vf == null ? (
                              <span className="text-slate-500">—</span>
                            ) : (
                              <span
                                className={`rounded px-1.5 py-0.5 text-[11px] font-medium ${
                                  vf > 25
                                    ? 'bg-amber-500/15 text-amber-300'
                                    : vf < -10
                                      ? 'bg-emerald-500/15 text-emerald-300'
                                      : 'bg-slate-800 text-slate-300'
                                }`}
                              >
                                {vf >= 0 ? '+' : ''}
                                {vf.toFixed(1)}%
                              </span>
                            )}
                          </td>
                          <td className="px-3 py-3 text-right tabular-nums">
                            <div className="text-slate-200">
                              {formatUsd(p.tvl_usd)}
                            </div>
                            <div className="text-[10px] text-slate-500">
                              {(p.total_votes_aero / 1e6).toFixed(2)}M votes
                            </div>
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>

              {/* Pools Dropping to 0% */}
              {recommendation.exit_pools.length > 0 && (
                <div className="rounded-lg border border-white/10 bg-[#0B0D10] p-3.5">
                  <div className="mb-2 text-[11px] font-medium text-slate-400">
                    Rotate Out (Current Allocations → 0%)
                  </div>
                  <div className="flex flex-wrap gap-2">
                    {recommendation.exit_pools.map((p) => (
                      <span
                        key={p.pool_id}
                        className="inline-flex items-center gap-1.5 rounded-md border border-white/10 bg-[#12151B] px-2.5 py-1 text-xs text-slate-300 tabular-nums"
                      >
                        <span>{poolSymbols[p.pool_id] || p.symbol}</span>
                        <span className="text-rose-400">
                          {p.current_weight_pct}% → 0%
                        </span>
                      </span>
                    ))}
                  </div>
                </div>
              )}

              {/* Progressive Disclosure: Rejected Spikes & Crowding Traps */}
              {recommendation.rejected_spikes.length > 0 && (
                <div className="rounded-lg border border-white/10 bg-[#0B0D10]">
                  <button
                    type="button"
                    onClick={() => setShowRejected((v) => !v)}
                    className="flex w-full items-center justify-between px-4 py-2.5 text-left text-xs font-medium text-slate-300 hover:text-white"
                  >
                    <span>
                      Avoided Traps ({recommendation.rejected_spikes.length}{' '}
                      higher-headline-APR pools filtered out)
                    </span>
                    {showRejected ? (
                      <ChevronUp className="h-4 w-4 text-slate-400" />
                    ) : (
                      <ChevronDown className="h-4 w-4 text-slate-400" />
                    )}
                  </button>
                  {showRejected && (
                    <div className="border-t border-white/10 px-4 py-3">
                      <div className="space-y-2 text-xs">
                        {recommendation.rejected_spikes.map((r) => (
                          <div
                            key={r.pool_id}
                            className="flex flex-wrap items-center justify-between gap-2 text-slate-400"
                          >
                            <span className="font-medium text-slate-200">
                              {r.symbol}
                            </span>
                            <span className="tabular-nums text-amber-300">
                              1d Net: {r.latest_net_apr_pct.toFixed(1)}%
                            </span>
                            <span className="rounded bg-rose-500/10 px-2 py-0.5 text-[11px] text-rose-300">
                              {r.reason}
                            </span>
                          </div>
                        ))}
                      </div>
                    </div>
                  )}
                </div>
              )}
            </div>
          )}
        </section>
      )}

      {/* Compact searchable/sortable Wallet NFTs Table (below Vote Ticket) */}
      {nfts.length > 0 && (
        <section className="rounded-xl border border-white/10 bg-[#12151B] p-4">
          <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
            <div className="flex items-center gap-2">
              <Wallet className="h-4 w-4 text-emerald-400" />
              <div>
                <h2 className="text-sm font-semibold text-white">
                  Wallet sAERO NFTs ({visibleNfts.length} of {nfts.length})
                </h2>
                <p className="text-xs text-slate-400">
                  Click any row to switch the Vote Ticket above
                </p>
              </div>
            </div>

            <div className="flex flex-wrap items-center gap-2">
              <div className="relative">
                <Search className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-slate-500" />
                <input
                  type="text"
                  value={nftQuery}
                  onChange={(e) => setNftQuery(e.target.value)}
                  placeholder="Filter #ID or 40a…"
                  className="w-36 rounded-lg border border-white/10 bg-[#0B0D10] py-1.5 pl-8 pr-2.5 text-xs text-slate-100 placeholder-slate-500 focus:border-emerald-500/60 focus:outline-none"
                />
              </div>

              <select
                value={nftSort}
                onChange={(e) =>
                  setNftSort(e.target.value as 'power' | 'unlocked' | 'id')
                }
                aria-label="Sort NFTs"
                className="rounded-lg border border-white/10 bg-[#0B0D10] px-2.5 py-1.5 text-xs text-slate-200 focus:border-emerald-500/60 focus:outline-none"
              >
                <option value="power">Sort: Voting Power ↓</option>
                <option value="unlocked">Sort: Unlocked First</option>
                <option value="id">Sort: Token ID ↑</option>
              </select>

              <label className="inline-flex cursor-pointer items-center gap-1.5 text-xs text-slate-400">
                <input
                  type="checkbox"
                  checked={hideZeroPower}
                  onChange={(e) => setHideZeroPower(e.target.checked)}
                  className="rounded border-slate-600 bg-slate-900 accent-emerald-500"
                />
                Hide 0-power
              </label>
            </div>
          </div>

          <div className="max-h-64 overflow-y-auto rounded-lg border border-white/10 bg-[#0B0D10]">
            <table className="w-full text-left text-xs">
              <thead className="sticky top-0 z-10 border-b border-white/10 bg-[#0B0D10] text-[11px] text-slate-400">
                <tr>
                  <th className="px-3 py-2 font-medium">NFT ID</th>
                  <th className="px-3 py-2 text-right font-medium">
                    Voting Power
                  </th>
                  <th className="px-3 py-2 text-right font-medium">
                    Active Pools
                  </th>
                  <th className="px-3 py-2 font-medium">Custody</th>
                  <th className="px-3 py-2 text-right font-medium">Cooldown</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-white/5">
                {visibleNfts.map((nft) => {
                  const isSelected = nft.token_id === selectedTokenId;
                  const cd = formatCooldown(nft);
                  const allocCount = Object.keys(
                    nft.current_allocations,
                  ).length;
                  return (
                    <tr
                      key={nft.token_id}
                      onClick={() => setSelectedTokenId(nft.token_id)}
                      className={`cursor-pointer transition ${
                        isSelected
                          ? 'bg-emerald-500/15 text-emerald-200'
                          : 'text-slate-200 hover:bg-slate-800/50'
                      }`}
                    >
                      <td className="px-3 py-2 font-mono font-medium">
                        #{nft.token_id}
                      </td>
                      <td className="px-3 py-2 text-right font-mono tabular-nums">
                        {formatAero(nft.voting_power_aero)} sAERO
                      </td>
                      <td className="px-3 py-2 text-right font-mono text-slate-400 tabular-nums">
                        {allocCount}
                      </td>
                      <td className="px-3 py-2">
                        {nft.custody === 'forty_acres' ? (
                          <span className="rounded bg-amber-500/15 px-1.5 py-0.5 text-[10px] font-medium text-amber-300">
                            40acres
                          </span>
                        ) : (
                          <span className="rounded bg-slate-800 px-1.5 py-0.5 text-[10px] text-slate-300">
                            Wallet
                          </span>
                        )}
                      </td>
                      <td className="px-3 py-2 text-right">
                        <span className="inline-flex items-center gap-1 text-[11px]">
                          <Clock
                            className={`h-3 w-3 ${
                              cd.tone === 'emerald'
                                ? 'text-emerald-400'
                                : cd.tone === 'amber'
                                  ? 'text-amber-400'
                                  : 'text-slate-500'
                            }`}
                          />
                          <span
                            className={
                              cd.tone === 'emerald'
                                ? 'text-emerald-300'
                                : cd.tone === 'amber'
                                  ? 'text-amber-300'
                                  : 'text-slate-400'
                            }
                          >
                            {cd.label}
                          </span>
                        </span>
                      </td>
                    </tr>
                  );
                })}
                {visibleNfts.length === 0 && (
                  <tr>
                    <td
                      colSpan={5}
                      className="px-3 py-6 text-center text-xs text-slate-500"
                    >
                      No NFTs match &ldquo;{nftQuery}&rdquo;
                    </td>
                  </tr>
                )}
              </tbody>
            </table>
          </div>
        </section>
      )}
    </div>
  );
}
