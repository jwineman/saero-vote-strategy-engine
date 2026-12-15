import {
  DEFAULT_STAKE_AERO,
  type AuditReport,
  type BacktestApiResponse,
  type BacktestRequest,
  type HealthResponse,
  type LiveNftState,
  type PoolMiningRow,
  type RecommendApiRequest,
  type VoteRecommendation,
  type WalletNftsResponse,
} from './types';

async function parseJsonOrThrow<T>(resp: Response): Promise<T> {
  if (!resp.ok) {
    let msg = `HTTP ${resp.status}`;
    try {
      const body = (await resp.json()) as { error?: string };
      if (body.error) msg = body.error;
    } catch {
      // keep status message
    }
    throw new Error(msg);
  }
  return (await resp.json()) as T;
}

/**
 * Single typed data-provider boundary so the UI stays decoupled from whether
 * requests hit the local Axum server (`:8790`) or a future Cloudflare Worker.
 */
export interface AeroDataProvider {
  fetchHealth(): Promise<HealthResponse>;
  fetchAudit(): Promise<AuditReport>;
  runBacktest(req: BacktestRequest): Promise<BacktestApiResponse>;
  fetchWalletNfts(
    walletAddress: string,
    forceRefresh?: boolean,
  ): Promise<WalletNftsResponse>;
  fetchSingleNft(tokenId: number): Promise<LiveNftState>;
  fetchRecommendation(req: RecommendApiRequest): Promise<VoteRecommendation>;
  fetchMiningPools(stakeAero?: number): Promise<PoolMiningRow[]>;
  miningPoolsCsvUrl(stakeAero?: number): string;
}

export const httpAeroProvider: AeroDataProvider = {
  async fetchHealth() {
    const resp = await fetch('/api/health');
    return parseJsonOrThrow<HealthResponse>(resp);
  },
  async fetchAudit() {
    const resp = await fetch('/api/audit');
    return parseJsonOrThrow<AuditReport>(resp);
  },
  async runBacktest(req) {
    const resp = await fetch('/api/backtest', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(req),
    });
    return parseJsonOrThrow<BacktestApiResponse>(resp);
  },
  async fetchWalletNfts(walletAddress, forceRefresh = false) {
    const qs = forceRefresh ? '?refresh=true' : '';
    const resp = await fetch(
      `/api/wallet/${encodeURIComponent(walletAddress.trim())}/nfts${qs}`,
    );
    return parseJsonOrThrow<WalletNftsResponse>(resp);
  },
  async fetchSingleNft(tokenId) {
    const resp = await fetch(`/api/nft/${tokenId}`);
    return parseJsonOrThrow<LiveNftState>(resp);
  },
  async fetchRecommendation(req) {
    const resp = await fetch('/api/recommend', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(req),
    });
    return parseJsonOrThrow<VoteRecommendation>(resp);
  },
  async fetchMiningPools(stakeAero = DEFAULT_STAKE_AERO) {
    const resp = await fetch(`/api/mining/pools?stake_aero=${stakeAero}`);
    return parseJsonOrThrow<PoolMiningRow[]>(resp);
  },
  miningPoolsCsvUrl(stakeAero = DEFAULT_STAKE_AERO) {
    return `/api/mining/pools?stake_aero=${stakeAero}&format=csv`;
  },
};

// Backwards-compatible named exports used by BacktestProvider
export const fetchHealth = () => httpAeroProvider.fetchHealth();
export const fetchAudit = () => httpAeroProvider.fetchAudit();
export const runBacktestApi = (req: BacktestRequest) =>
  httpAeroProvider.runBacktest(req);
