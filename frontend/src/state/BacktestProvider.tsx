import {
  createContext,
  use,
  useCallback,
  useEffect,
  useRef,
  useState,
  type ReactNode,
} from 'react';
import { fetchAudit, fetchHealth, httpAeroProvider } from '../api';
import {
  createDefaultPipeline,
  DEFAULT_EQUAL_WEIGHT_CODE,
  DEFAULT_WATERFILL_CODE,
  loadStoredPipeline,
  saveStoredPipeline,
  type AllocatorPreset,
  type FilterPipelineConfig,
} from '../engine/filters';
import { wasmEngineClient } from '../engine/wasmEngineClient';
import {
  DEFAULT_COOLDOWN_HOURS,
  DEFAULT_LOCK_DAYS,
  DEFAULT_STAKE_AERO,
  DEFAULT_STRATEGY,
  formatCompetitorLabel,
  recommendedScaleParams,
  type AuditReport,
  type BacktestApiResponse,
  type CompetitorSpec,
  type HealthResponse,
  type LiquidationModel,
  type LiveNftState,
} from '../types';

const STORAGE_WALLET_KEY = 'aero_autovoter_wallet_v1';
const ENV_DEFAULT_WALLET =
  (
    import.meta as ImportMeta & { env?: Record<string, string | undefined> }
  ).env?.VITE_DEFAULT_WALLET?.trim() ?? '';

export type AppMode = 'backtest' | 'vote';

export function parseRouteFromPath(pathname: string): {
  address: string | null;
  mode: AppMode;
} {
  const addrMatch = pathname.match(
    /^\/address\/([^/]+)(?:\/(backtest|vote))?\/?$/i,
  );
  if (addrMatch?.[1]) {
    let address: string | null = null;
    try {
      address = decodeURIComponent(addrMatch[1]).trim() || null;
    } catch {
      address = addrMatch[1].trim() || null;
    }
    const mode: AppMode =
      addrMatch[2]?.toLowerCase() === 'vote' ? 'vote' : 'backtest';
    return { address, mode };
  }
  if (/^\/vote\/?$/i.test(pathname)) {
    return { address: null, mode: 'vote' };
  }
  return { address: null, mode: 'backtest' };
}

export function buildRoutePath(address: string, mode: AppMode): string {
  const trimmed = address.trim();
  if (trimmed) {
    return `/address/${encodeURIComponent(trimmed)}/${mode}`;
  }
  return mode === 'vote' ? '/vote' : '/';
}

export function parseAddressFromPath(pathname: string): string | null {
  return parseRouteFromPath(pathname).address;
}

function withDeterministicLabel(spec: CompetitorSpec): CompetitorSpec {
  return { ...spec, label: formatCompetitorLabel(spec) };
}

const DEFAULT_COMPETITORS: CompetitorSpec[] = [
  withDeterministicLabel({
    kind: 'simulated',
    id: 'risk_adj_persistent_3',
    label: '',
    policy: DEFAULT_STRATEGY,
    tranches: 1,
    cooldown_hours: DEFAULT_COOLDOWN_HOURS,
    compounding: 'payout_usdc',
    protocol_fee: 0,
  }),
  withDeterministicLabel({
    kind: 'observed',
    id: 'forty_acres',
    label: '',
    voter: { kind: 'forty_acres' },
    compounding: 'payout_usdc',
    protocol_fee: 0,
  }),
  withDeterministicLabel({
    kind: 'observed',
    id: 'autopilot',
    label: '',
    voter: { kind: 'autopilot' },
    compounding: 'payout_usdc',
    protocol_fee: 0,
  }),
];

const DEFAULT_LIQUIDATION: LiquidationModel = {
  apply_amm_slippage: true,
  gas_per_claim_usd: 0.03,
  use_deepest_token_tvl: true,
};

export type SimulatedCompetitor = Extract<CompetitorSpec, { kind: 'simulated' }>;

export interface BacktestContextValue {
  state: {
    initialAero: number;
    competitors: CompetitorSpec[];
    liquidation: LiquidationModel;
    cadence: 'weekly' | 'daily';
    health: HealthResponse | null;
    audit: AuditReport | null;
    result: BacktestApiResponse | null;
    loading: boolean;
    error: string | null;
    // Shared wallet & NFT scope state
    walletAddress: string;
    walletNfts: LiveNftState[];
    walletPoolSymbols: Record<string, string>;
    walletAsOfTs: number | null;
    walletCached: boolean;
    walletLoading: boolean;
    walletError: string | null;
    /** `null` = All NFTs (aggregate wallet voting power); `number` = single NFT */
    selectedNftId: number | null;
    autoScale: boolean;
    filterPipeline: FilterPipelineConfig;
    wasmElapsedMs: number | null;
  };
  actions: {
    setInitialAero: (aero: number) => void;
    setAutoScale: (enabled: boolean) => void;
    setLiquidation: (next: LiquidationModel) => void;
    setCadence: (cadence: 'weekly' | 'daily') => void;
    addCompetitor: (spec: CompetitorSpec) => void;
    removeCompetitor: (id: string) => void;
    updatePrimaryStrategy: (
      updater: (current: SimulatedCompetitor) => SimulatedCompetitor,
    ) => void;
    updateFilterPipeline: (
      updater: (current: FilterPipelineConfig) => FilterPipelineConfig,
    ) => void;
    switchAllocatorPreset: (preset: AllocatorPreset) => void;
    resetFilterPipeline: () => void;
    loadWallet: (address: string, forceRefresh?: boolean) => Promise<void>;
    clearWallet: () => void;
    loadSingleNft: (tokenId: number) => Promise<void>;
    selectNft: (tokenId: number | null) => void;
    refresh: () => void;
  };
}

const BacktestContext = createContext<BacktestContextValue | null>(null);

function totalActiveVotingPower(nfts: LiveNftState[]): number {
  return nfts
    .filter((n) => n.voting_power_aero > 0.01)
    .reduce((sum, n) => sum + n.voting_power_aero, 0);
}

export function BacktestProvider({ children }: { children: ReactNode }) {
  const [initialAero, setInitialAero] = useState(DEFAULT_STAKE_AERO);
  const [competitors, setCompetitors] =
    useState<CompetitorSpec[]>(DEFAULT_COMPETITORS);
  const [liquidation, setLiquidation] =
    useState<LiquidationModel>(DEFAULT_LIQUIDATION);
  const [cadence, setCadence] = useState<'weekly' | 'daily'>('weekly');
  const [health, setHealth] = useState<HealthResponse | null>(null);
  const [audit, setAudit] = useState<AuditReport | null>(null);
  const [result, setResult] = useState<BacktestApiResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [refreshTick, setRefreshTick] = useState(0);

  // Shared wallet state
  const [walletAddress, setWalletAddress] = useState<string>(() => {
    const fromUrl = parseAddressFromPath(window.location.pathname);
    if (fromUrl) return fromUrl;
    try {
      return localStorage.getItem(STORAGE_WALLET_KEY) || ENV_DEFAULT_WALLET;
    } catch {
      return ENV_DEFAULT_WALLET;
    }
  });
  const [walletNfts, setWalletNfts] = useState<LiveNftState[]>([]);
  const [walletPoolSymbols, setWalletPoolSymbols] = useState<
    Record<string, string>
  >({});
  const [walletAsOfTs, setWalletAsOfTs] = useState<number | null>(null);
  const [walletCached, setWalletCached] = useState(false);
  const [walletLoading, setWalletLoading] = useState(false);
  const [walletError, setWalletError] = useState<string | null>(null);
  const [selectedNftId, setSelectedNftId] = useState<number | null>(null);
  const [autoScale, setAutoScale] = useState<boolean>(true);
  const [filterPipeline, setFilterPipeline] = useState<FilterPipelineConfig>(
    () => loadStoredPipeline(),
  );
  const [wasmElapsedMs, setWasmElapsedMs] = useState<number | null>(null);
  const didBootWalletRef = useRef(false);

  const updateFilterPipeline = useCallback(
    (updater: (current: FilterPipelineConfig) => FilterPipelineConfig) => {
      setFilterPipeline((prev) => {
        const next = updater(prev);
        saveStoredPipeline(next);
        return next;
      });
    },
    [],
  );

  const switchAllocatorPreset = useCallback(
    (preset: AllocatorPreset) => {
      updateFilterPipeline((cur) => ({
        ...cur,
        allocator: {
          preset,
          code:
            preset === 'water_fill'
              ? DEFAULT_WATERFILL_CODE
              : DEFAULT_EQUAL_WEIGHT_CODE,
        },
      }));
      setCompetitors((prev) =>
        prev.map((c) => {
          if (c.kind !== 'simulated') return c;
          const label = preset === 'water_fill' ? 'Wingman WaterFill' : 'Wingman';
          return { ...c, label };
        }),
      );
    },
    [updateFilterPipeline],
  );

  const resetFilterPipeline = useCallback(() => {
    const fresh = createDefaultPipeline();
    saveStoredPipeline(fresh);
    setFilterPipeline(fresh);
    setCompetitors((prev) =>
      prev.map((c) => (c.kind === 'simulated' ? { ...c, label: 'Wingman' } : c)),
    );
  }, []);

  const refresh = useCallback(() => {
    setRefreshTick((t) => t + 1);
  }, []);

  const addCompetitor = useCallback((spec: CompetitorSpec) => {
    setCompetitors((prev) =>
      prev.some((c) => c.id === spec.id) ? prev : [...prev, spec],
    );
  }, []);

  const removeCompetitor = useCallback((id: string) => {
    setCompetitors((prev) =>
      prev.length > 1 ? prev.filter((c) => c.id !== id) : prev,
    );
  }, []);

  const updatePrimaryStrategy = useCallback(
    (updater: (current: SimulatedCompetitor) => SimulatedCompetitor) => {
      setCompetitors((prev) =>
        prev.map((c) =>
          c.kind === 'simulated' ? withDeterministicLabel(updater(c)) : c,
        ),
      );
    },
    [],
  );

  const loadWallet = useCallback(
    async (addr: string, forceRefresh = false) => {
      const trimmed = addr.trim();
      if (!trimmed) return;
      setWalletAddress(trimmed);
      setWalletLoading(true);
      setWalletError(null);
      try {
        localStorage.setItem(STORAGE_WALLET_KEY, trimmed);
      } catch {
        // ignore storage errors
      }
      const currentMode = parseRouteFromPath(window.location.pathname).mode;
      const targetUrl = buildRoutePath(trimmed, currentMode);
      if (window.location.pathname !== targetUrl) {
        window.history.pushState(null, '', targetUrl);
      }
      try {
        const resp = await httpAeroProvider.fetchWalletNfts(
          trimmed,
          forceRefresh,
        );
        setWalletNfts(resp.nfts);
        setWalletPoolSymbols(resp.pool_symbols);
        setWalletAsOfTs(resp.as_of_ts);
        setWalletCached(Boolean(resp.cached));
        // Default to wallet-wide aggregate view (`selectedNftId = null`)
        setSelectedNftId(null);
        const total = totalActiveVotingPower(resp.nfts);
        if (total > 0) {
          setInitialAero(Math.round(total * 10) / 10);
        }
      } catch (err: unknown) {
        setWalletError(err instanceof Error ? err.message : String(err));
        setWalletNfts([]);
        setSelectedNftId(null);
      } finally {
        setWalletLoading(false);
      }
    },
    [],
  );

  const clearWallet = useCallback(() => {
    setWalletAddress('');
    setWalletNfts([]);
    setWalletPoolSymbols({});
    setWalletAsOfTs(null);
    setWalletCached(false);
    setWalletError(null);
    setSelectedNftId(null);
    setInitialAero(DEFAULT_STAKE_AERO);
    try {
      localStorage.removeItem(STORAGE_WALLET_KEY);
    } catch {
      // ignore storage errors
    }
    if (window.location.pathname !== '/') {
      window.history.pushState(null, '', '/');
    }
  }, []);

  const loadSingleNft = useCallback(async (tokenId: number) => {
    if (!Number.isFinite(tokenId) || tokenId <= 0) {
      setWalletError('Enter a valid positive sAERO NFT ID.');
      return;
    }
    setWalletLoading(true);
    setWalletError(null);
    try {
      const nft = await httpAeroProvider.fetchSingleNft(tokenId);
      setWalletNfts([nft]);
      setWalletAsOfTs(Math.floor(Date.now() / 1000));
      setWalletCached(false);
      setSelectedNftId(nft.token_id);
      if (nft.voting_power_aero > 0) {
        setInitialAero(Math.round(nft.voting_power_aero * 10) / 10);
      }
    } catch (err: unknown) {
      setWalletError(err instanceof Error ? err.message : String(err));
      setWalletNfts([]);
      setSelectedNftId(null);
    } finally {
      setWalletLoading(false);
    }
  }, []);

  const selectNft = useCallback(
    (tokenId: number | null) => {
      setSelectedNftId(tokenId);
      if (tokenId === null) {
        const total = totalActiveVotingPower(walletNfts);
        if (total > 0) {
          setInitialAero(Math.round(total * 10) / 10);
        }
      } else {
        const found = walletNfts.find((n) => n.token_id === tokenId);
        if (found && found.voting_power_aero > 0) {
          setInitialAero(Math.round(found.voting_power_aero * 10) / 10);
        }
      }
    },
    [walletNfts],
  );

  // Automatically tune (top_n, tranches) for the active stack size when Auto-Scale is enabled
  useEffect(() => {
    if (!autoScale || initialAero <= 0) return;
    const { top_n, tranches } = recommendedScaleParams(initialAero);
    setCompetitors((prev) => {
      let changed = false;
      const next = prev.map((c) => {
        if (
          c.kind === 'simulated' &&
          c.policy.kind === 'default_strategy' &&
          (c.policy.top_n !== top_n || c.tranches !== tranches)
        ) {
          changed = true;
          return withDeterministicLabel({
            ...c,
            tranches,
            policy: { ...c.policy, top_n },
          });
        }
        if (
          c.kind === 'simulated' &&
          c.policy.kind === 'water_fill_persistent' &&
          c.tranches !== tranches
        ) {
          changed = true;
          return withDeterministicLabel({
            ...c,
            tranches,
          });
        }
        return c;
      });
      return changed ? next : prev;
    });
  }, [autoScale, initialAero]);

  // Auto-load wallet on initial mount if present in URL or localStorage
  useEffect(() => {
    if (didBootWalletRef.current) return;
    didBootWalletRef.current = true;
    if (walletAddress) {
      void loadWallet(walletAddress, false);
    }
  }, [walletAddress, loadWallet]);

  // Sync browser Back/Forward on /address/[ADDRESS]
  useEffect(() => {
    const onPopState = () => {
      const addr = parseAddressFromPath(window.location.pathname);
      if (addr && addr.toLowerCase() !== walletAddress.toLowerCase()) {
        void loadWallet(addr, false);
      }
    };
    window.addEventListener('popstate', onPopState);
    return () => window.removeEventListener('popstate', onPopState);
  }, [walletAddress, loadWallet]);

  useEffect(() => {
    let cancelled = false;
    Promise.all([fetchHealth(), fetchAudit()])
      .then(([h, a]) => {
        if (!cancelled) {
          setHealth(h);
          setAudit(a);
        }
      })
      .catch((err: unknown) => {
        if (!cancelled) {
          setError(err instanceof Error ? err.message : String(err));
        }
      });
    return () => {
      cancelled = true;
    };
  }, [refreshTick]);

  useEffect(() => {
    if (competitors.length === 0 || initialAero <= 0) return;
    let cancelled = false;
    setLoading(true);
    setError(null);

    const primary = competitors.find((c) => c.kind === 'simulated');
    const includeFortyAcres = competitors.some(
      (c) => c.kind === 'observed' && c.voter.kind === 'forty_acres',
    );
    const includeAutopilot = competitors.some(
      (c) => c.kind === 'observed' && c.voter.kind === 'autopilot',
    );
    const topN =
      primary && primary.policy.kind === 'default_strategy'
        ? primary.policy.top_n
        : recommendedScaleParams(initialAero).top_n;
    const lockDays =
      primary &&
      (primary.policy.kind === 'default_strategy' ||
        primary.policy.kind === 'water_fill_persistent')
        ? (primary.policy.lock_days ?? DEFAULT_LOCK_DAYS)
        : DEFAULT_LOCK_DAYS;

    wasmEngineClient
      .runLocalBacktest({
        initialAero,
        startDay: null,
        endDay: null,
        liquidation,
        label:
          filterPipeline.allocator.preset === 'water_fill'
            ? 'Wingman WaterFill'
            : 'Wingman',
        tranches: primary?.tranches ?? 1,
        cooldownHours: primary?.cooldown_hours ?? DEFAULT_COOLDOWN_HOURS,
        compounding: primary?.compounding ?? 'payout_usdc',
        protocolFee: primary?.protocol_fee ?? 0,
        topN,
        lockDays,
        probeMode: filterPipeline.allocator.preset === 'water_fill',
        includeFortyAcres,
        includeAutopilot,
        filters: filterPipeline.filters,
        allocator: filterPipeline.allocator,
      })
      .then(({ response, elapsedMs }) => {
        if (!cancelled) {
          setResult(response);
          setWasmElapsedMs(elapsedMs);
          setLoading(false);
        }
      })
      .catch((err: unknown) => {
        if (!cancelled) {
          setError(err instanceof Error ? err.message : String(err));
          setLoading(false);
        }
      });

    return () => {
      cancelled = true;
    };
  }, [initialAero, competitors, liquidation, filterPipeline, refreshTick]);

  return (
    <BacktestContext
      value={{
        state: {
          initialAero,
          competitors,
          liquidation,
          cadence,
          health,
          audit,
          result,
          loading,
          error,
          walletAddress,
          walletNfts,
          walletPoolSymbols,
          walletAsOfTs,
          walletCached,
          walletLoading,
          walletError,
          selectedNftId,
          autoScale,
          filterPipeline,
          wasmElapsedMs,
        },
        actions: {
          setInitialAero,
          setAutoScale,
          setLiquidation,
          setCadence,
          addCompetitor,
          removeCompetitor,
          updatePrimaryStrategy,
          updateFilterPipeline,
          switchAllocatorPreset,
          resetFilterPipeline,
          loadWallet,
          clearWallet,
          loadSingleNft,
          selectNft,
          refresh,
        },
      }}
    >
      {children}
    </BacktestContext>
  );
}

export function useBacktest(): BacktestContextValue {
  const ctx = use(BacktestContext);
  if (!ctx) {
    throw new Error('useBacktest must be used inside <BacktestProvider>');
  }
  return ctx;
}
