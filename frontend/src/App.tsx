import {
  AlertTriangle,
  BarChart3,
  RefreshCw,
  Search,
  Vote,
  Wallet,
  X,
} from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';
import { AllocationLog } from './components/AllocationLog';
import { AprComparisonChart } from './components/AprComparisonChart';
import { CompetitorSidebar } from './components/CompetitorSidebar';
import { MetricsTable } from './components/MetricsTable';
import { PoolMiningExplorer } from './components/PoolMiningExplorer';
import { VoteWorkspace } from './components/VoteWorkspace';
import {
  BacktestProvider,
  buildRoutePath,
  parseRouteFromPath,
  useBacktest,
  type AppMode,
} from './state/BacktestProvider';

function formatAeroCompact(n: number): string {
  return n.toLocaleString(undefined, { maximumFractionDigits: 0 });
}

function WalletScopeSummaryBanner() {
  const { state, actions } = useBacktest();
  const {
    walletAddress,
    walletNfts,
    walletAsOfTs,
    walletCached,
    walletError,
    selectedNftId,
  } = state;

  const activeNfts = useMemo(
    () => walletNfts.filter((n) => n.voting_power_aero > 0.01),
    [walletNfts],
  );
  const totalPower = useMemo(
    () => activeNfts.reduce((sum, n) => sum + n.voting_power_aero, 0),
    [activeNfts],
  );
  const selectedNft = useMemo(
    () => activeNfts.find((n) => n.token_id === selectedNftId) ?? null,
    [activeNfts, selectedNftId],
  );

  if (walletError) {
    return (
      <div className="flex items-center gap-2 rounded-xl border border-rose-500/40 bg-rose-950/40 px-4 py-2.5 text-xs text-rose-200">
        <AlertTriangle className="h-4 w-4 shrink-0 text-rose-400" />
        <span>{walletError}</span>
      </div>
    );
  }

  if (activeNfts.length === 0) {
    if (!walletAddress || walletAsOfTs === null) {
      return null;
    }
    return (
      <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-slate-800 bg-slate-900/70 px-4 py-2.5 text-xs text-slate-400">
        <div className="flex items-center gap-2">
          <Wallet className="h-3.5 w-3.5 text-slate-500" />
          <span>
            No active sAERO NFTs found for{' '}
            <span className="font-mono text-slate-300">
              {walletAddress.slice(0, 6)}…{walletAddress.slice(-4)}
            </span>
          </span>
        </div>
        <span className="rounded-full border border-white/10 bg-slate-950 px-2 py-0.5 text-[11px]">
          {walletCached ? 'Cached' : 'Live'} ·{' '}
          {new Date(walletAsOfTs * 1000).toLocaleString()}
        </span>
      </div>
    );
  }

  return (
    <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-slate-800 bg-slate-900/70 px-4 py-2.5 text-xs">
      <div className="flex flex-wrap items-center gap-2">
        <Wallet className="h-3.5 w-3.5 text-emerald-400" />
        {selectedNft ? (
          <>
            <span className="font-medium text-emerald-300">
              Single NFT #{selectedNft.token_id}
            </span>
            <span className="font-mono text-slate-300">
              {formatAeroCompact(selectedNft.voting_power_aero)} sAERO
            </span>
            <button
              type="button"
              onClick={() => actions.selectNft(null)}
              className="rounded-md border border-slate-700 bg-slate-950 px-2 py-0.5 text-[11px] font-medium text-slate-300 transition hover:border-emerald-500/50 hover:text-emerald-300"
            >
              Reset to All {activeNfts.length} NFTs
            </button>
          </>
        ) : (
          <>
            <span className="font-medium text-slate-100">
              Wallet Aggregate ({activeNfts.length} active NFT
              {activeNfts.length === 1 ? '' : 's'})
            </span>
            <span className="font-mono text-emerald-300">
              {formatAeroCompact(totalPower)} sAERO
            </span>
          </>
        )}
        {walletAddress && (
          <span className="font-mono text-[11px] text-slate-500">
            {walletAddress.slice(0, 6)}…{walletAddress.slice(-4)}
          </span>
        )}
      </div>
      {walletAsOfTs !== null && (
        <span className="rounded-full border border-white/10 bg-slate-950 px-2 py-0.5 text-[11px] text-slate-400">
          {walletCached ? 'Cached' : 'Live'} ·{' '}
          {new Date(walletAsOfTs * 1000).toLocaleString()}
        </span>
      )}
    </div>
  );
}

function WalletNftExplorer() {
  const { state, actions } = useBacktest();
  const { walletNfts, selectedNftId } = state;
  const [query, setQuery] = useState('');
  const [sortBy, setSortBy] = useState<'power' | 'id' | 'unlocked'>('power');

  const activeNfts = useMemo(
    () => walletNfts.filter((n) => n.voting_power_aero > 0.01),
    [walletNfts],
  );
  const totalPower = useMemo(
    () => activeNfts.reduce((sum, n) => sum + n.voting_power_aero, 0),
    [activeNfts],
  );

  const filteredNfts = useMemo(() => {
    const q = query.trim().toLowerCase();
    const list = activeNfts.filter((n) => {
      if (!q) return true;
      const custody = n.custody === 'forty_acres' ? '40acres 40a' : 'wallet';
      return (
        String(n.token_id).includes(q) ||
        `#${n.token_id}`.includes(q) ||
        custody.includes(q)
      );
    });
    return [...list].sort((a, b) => {
      if (sortBy === 'id') return a.token_id - b.token_id;
      if (sortBy === 'unlocked') {
        const ua = a.is_unlocked_now ? 1 : 0;
        const ub = b.is_unlocked_now ? 1 : 0;
        if (ub !== ua) return ub - ua;
      }
      return b.voting_power_aero - a.voting_power_aero;
    });
  }, [activeNfts, query, sortBy]);

  if (activeNfts.length === 0) {
    return null;
  }

  return (
    <section className="rounded-xl border border-slate-800 bg-slate-900/70 p-4">
      <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2">
          <Wallet className="h-4 w-4 text-emerald-400" />
          <div>
            <h2 className="text-sm font-semibold text-slate-100">
              Wallet sAERO NFTs ({activeNfts.length})
            </h2>
            <p className="text-xs text-slate-400">
              Click any NFT to isolate its backtest, or stay on All NFTs for
              aggregate performance
            </p>
          </div>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            onClick={() => actions.selectNft(null)}
            className={`inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition ${
              selectedNftId === null
                ? 'border-emerald-500/50 bg-emerald-500/15 text-emerald-300'
                : 'border-slate-700 bg-slate-950 text-slate-300 hover:border-slate-600 hover:text-white'
            }`}
          >
            All NFTs ({formatAeroCompact(totalPower)})
          </button>

          <div className="relative">
            <Search className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-slate-500" />
            <input
              type="text"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder="Filter #ID or 40a…"
              className="w-36 rounded-lg border border-slate-700 bg-slate-950 py-1.5 pl-8 pr-2.5 text-xs text-slate-100 placeholder-slate-500 focus:border-emerald-500/60 focus:outline-none"
            />
          </div>

          <select
            value={sortBy}
            onChange={(e) =>
              setSortBy(e.target.value as 'power' | 'id' | 'unlocked')
            }
            aria-label="Sort NFTs"
            className="rounded-lg border border-slate-700 bg-slate-950 px-2.5 py-1.5 text-xs text-slate-200 focus:border-emerald-500/60 focus:outline-none"
          >
            <option value="power">Sort: Voting Power ↓</option>
            <option value="unlocked">Sort: Unlocked First</option>
            <option value="id">Sort: Token ID ↑</option>
          </select>
        </div>
      </div>

      <div className="max-h-64 overflow-y-auto rounded-lg border border-slate-800/90 bg-slate-950/60">
        <table className="w-full text-left text-xs">
          <thead className="sticky top-0 z-10 border-b border-slate-800 bg-slate-950 text-[11px] text-slate-400">
            <tr>
              <th className="px-3 py-2 font-medium">NFT ID</th>
              <th className="px-3 py-2 text-right font-medium">Voting Power</th>
              <th className="px-3 py-2 text-right font-medium">Share</th>
              <th className="px-3 py-2 font-medium">Custody</th>
              <th className="px-3 py-2 text-right font-medium">Status</th>
            </tr>
          </thead>
          <tbody className="divide-y divide-slate-800/60">
            {filteredNfts.map((nft) => {
              const isSelected = selectedNftId === nft.token_id;
              const sharePct =
                totalPower > 0 ? (nft.voting_power_aero / totalPower) * 100 : 0;
              return (
                <tr
                  key={nft.token_id}
                  onClick={() => actions.selectNft(nft.token_id)}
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
                    {formatAeroCompact(nft.voting_power_aero)} sAERO
                  </td>
                  <td className="px-3 py-2 text-right font-mono text-slate-400 tabular-nums">
                    {sharePct.toFixed(1)}%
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
                    {nft.is_unlocked_now ? (
                      <span className="text-[11px] font-medium text-emerald-400">
                        Unlocked
                      </span>
                    ) : (
                      <span className="text-[11px] text-slate-400">Locked</span>
                    )}
                  </td>
                </tr>
              );
            })}
            {filteredNfts.length === 0 && (
              <tr>
                <td
                  colSpan={5}
                  className="px-3 py-6 text-center text-xs text-slate-500"
                >
                  No NFTs match &ldquo;{query}&rdquo;
                </td>
              </tr>
            )}
          </tbody>
        </table>
      </div>
    </section>
  );
}

function DashboardShell() {
  const { state, actions } = useBacktest();
  const [mode, setMode] = useState<AppMode>(
    () => parseRouteFromPath(window.location.pathname).mode,
  );
  const [walletDraft, setWalletDraft] = useState(state.walletAddress);

  useEffect(() => {
    setWalletDraft(state.walletAddress);
  }, [state.walletAddress]);

  useEffect(() => {
    const onPopState = () => {
      setMode(parseRouteFromPath(window.location.pathname).mode);
    };
    window.addEventListener('popstate', onPopState);
    return () => window.removeEventListener('popstate', onPopState);
  }, []);

  const navigateMode = (next: AppMode) => {
    setMode(next);
    const targetUrl = buildRoutePath(state.walletAddress, next);
    if (window.location.pathname !== targetUrl) {
      window.history.pushState(null, '', targetUrl);
    }
  };

  const freshnessLabel = state.health?.end_date
    ? `Finalized through ${state.health.end_date} · ${state.health.market_days}d`
    : 'Local Immutable Store';

  return (
    <div className="min-h-screen bg-[#0B0D10] text-slate-100">
      <header className="sticky top-0 z-20 border-b border-white/10 bg-[#0B0D10]/95 py-3 backdrop-blur">
        <div className="mx-auto flex max-w-7xl flex-wrap items-center justify-between gap-3 px-6">
          <div className="flex items-center gap-3">
            <div className="h-24 w-24 shrink-0 overflow-hidden rounded-xl border border-slate-700/70 bg-slate-900 shadow-sm">
              <img
                src="/wingman-stacked.png"
                alt="Wingman"
                className="h-full w-full scale-115 object-cover"
              />
            </div>
            <div className="hidden max-w-[260px] sm:block">
              <p className="text-xs font-medium leading-snug text-slate-100">
                Your flightplan to outmaneuver Autopilot
              </p>
              <p className="mt-1 font-mono text-[10px] tracking-wide text-slate-400">
                sAERO vote strategy backtest engine
              </p>
            </div>
          </div>

          {/* Global Wallet Address Bar (works across both Backtest & Vote tabs) */}
          <form
            onSubmit={(e) => {
              e.preventDefault();
              if (!walletDraft.trim()) {
                actions.clearWallet();
              } else {
                void actions.loadWallet(walletDraft, false);
              }
            }}
            className="flex min-w-[260px] flex-1 max-w-md items-center gap-1.5"
          >
            <div className="relative flex-1">
              <Wallet className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-slate-500" />
              <input
                type="text"
                value={walletDraft}
                onChange={(e) => setWalletDraft(e.target.value)}
                placeholder="0x... Base wallet address"
                className="w-full rounded-lg border border-white/10 bg-[#12151B] py-1.5 pl-8 pr-7 font-mono text-xs text-slate-100 placeholder-slate-500 focus:border-emerald-500/60 focus:outline-none"
              />
              {(walletDraft || state.walletAddress) && (
                <button
                  type="button"
                  onClick={() => {
                    setWalletDraft('');
                    actions.clearWallet();
                  }}
                  title="Clear wallet and reset backtester to 10,000 sAERO"
                  aria-label="Clear wallet address"
                  className="absolute right-1.5 top-1/2 -translate-y-1/2 rounded p-0.5 text-slate-500 transition hover:bg-slate-800 hover:text-slate-200"
                >
                  <X className="h-3.5 w-3.5" />
                </button>
              )}
            </div>
            <button
              type="submit"
              disabled={state.walletLoading || !walletDraft.trim()}
              title="Load wallet NFTs (uses 72h cache)"
              className="inline-flex items-center gap-1 rounded-lg border border-white/15 bg-slate-800 px-2.5 py-1.5 text-xs font-medium text-white transition hover:bg-slate-700 disabled:opacity-40"
            >
              <Search className="h-3.5 w-3.5" />
              Load
            </button>
            <button
              type="button"
              disabled={state.walletLoading || !walletDraft.trim()}
              onClick={() => void actions.loadWallet(walletDraft, true)}
              title="Force live Base RPC rescan (bypasses 72h cache)"
              aria-label="Force refresh wallet NFTs from Base RPC"
              className="inline-flex items-center justify-center rounded-lg border border-white/15 bg-[#12151B] p-1.5 text-slate-300 transition hover:border-emerald-500/50 hover:text-emerald-300 disabled:opacity-40"
            >
              <RefreshCw
                className={`h-3.5 w-3.5 ${state.walletLoading ? 'animate-spin' : ''}`}
              />
            </button>
          </form>

          {/* Dual-Mode Switcher */}
          <div className="flex items-center gap-3">
            <nav
              aria-label="Workspace mode"
              className="flex items-center gap-1 rounded-lg border border-white/10 bg-[#12151B] p-1 text-xs"
            >
              <button
                type="button"
                onClick={() => navigateMode('vote')}
                className={`inline-flex items-center gap-1.5 rounded-md px-3 py-1.5 font-medium transition ${
                  mode === 'vote'
                    ? 'bg-emerald-500/15 text-emerald-300'
                    : 'text-slate-400 hover:text-white'
                }`}
              >
                <Vote className="h-3.5 w-3.5" />
                Vote
              </button>
              <button
                type="button"
                onClick={() => navigateMode('backtest')}
                className={`inline-flex items-center gap-1.5 rounded-md px-3 py-1.5 font-medium transition ${
                  mode === 'backtest'
                    ? 'bg-emerald-500/15 text-emerald-300'
                    : 'text-slate-400 hover:text-white'
                }`}
              >
                <BarChart3 className="h-3.5 w-3.5" />
                Backtest
              </button>
            </nav>

            <span className="hidden rounded-full border border-white/10 bg-[#12151B] px-3 py-1 font-mono text-[11px] text-slate-300 tabular-nums xl:inline-flex">
              {freshnessLabel}
            </span>
          </div>
        </div>
      </header>

      {mode === 'vote' ? (
        <main className="mx-auto max-w-7xl p-6">
          <VoteWorkspace />
        </main>
      ) : (
        <main className="mx-auto grid max-w-7xl gap-6 p-6 lg:grid-cols-[300px_1fr]">
          <CompetitorSidebar />
          <div className="flex min-w-0 flex-col gap-6">
            <WalletScopeSummaryBanner />
            {state.error && (
              <div className="flex items-center gap-2 rounded-xl border border-rose-500/40 bg-rose-950/50 px-4 py-3 text-xs text-rose-200">
                <AlertTriangle className="h-4 w-4 shrink-0 text-rose-400" />
                <span>{state.error}</span>
              </div>
            )}
            <MetricsTable />
            <AprComparisonChart />
            <WalletNftExplorer />
            <PoolMiningExplorer stakeAero={state.initialAero} />
            <AllocationLog />
          </div>
        </main>
      )}
    </div>
  );
}

export default function App() {
  return (
    <BacktestProvider>
      <DashboardShell />
    </BacktestProvider>
  );
}
