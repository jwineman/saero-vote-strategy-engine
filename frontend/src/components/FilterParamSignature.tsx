import { useEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';

export type SignatureParamKey = 'pool' | 'score' | 'ctx' | 'scored';

interface ParamFieldDoc {
  name: string;
  type: string;
  desc: string;
}

interface ParamDocSpec {
  title: string;
  typeExpr: string;
  summary: string;
  tokenClass: string;
  badgeClass: string;
  fields: ParamFieldDoc[];
  footer?: string;
}

const PARAM_DOCS: Record<SignatureParamKey, ParamDocSpec> = {
  pool: {
    title: 'pool',
    typeExpr: 'FilterPool',
    summary:
      'Strictly prior (history[0..t-1]) on-chain pool facts and post-dilution Metaquoter metrics.',
    tokenClass:
      'text-sky-300 decoration-sky-400/70 hover:bg-sky-500/15 hover:text-sky-200',
    badgeClass: 'border-sky-500/30 bg-sky-500/10 text-sky-300',
    fields: [
      { name: 'poolId', type: 'string', desc: 'Lowercase 0x… pool contract address' },
      { name: 'symbol', type: 'string', desc: 'Pair display symbol (e.g. "USDC / NVDAc (CL)")' },
      { name: 'kind', type: "'slipstream_v3' | 'volatile_v2' | 'stable_v2'", desc: 'Aerodrome AMM pool type' },
      { name: 'feeTierBps', type: 'number', desc: 'Swap fee tier in basis points (5 = 0.05%)' },
      { name: 'tvlUsd', type: 'number', desc: 'Archive reserve TVL (USD) at UTC day close' },
      { name: 'totalVotesAero', type: 'number', desc: 'Total sAERO votes on the gauge' },
      { name: 'isCapped', type: 'boolean', desc: 'true when gauge reached its LP AERO emission cap (voters still earn Exchange Revenue)' },
      { name: 'isTokenizedStock', type: 'boolean', desc: 'true for *c tokenized US-equity pairs' },
      { name: 'feeUsd', type: 'number', desc: 'Finalized 24h trading + MEV fees (USD)' },
      { name: 'bribeUsd', type: 'number', desc: 'Finalized 24h prorated bribe incentives (USD)' },
      { name: 'latestNetAprPct', type: 'number', desc: 'Latest day post-dilution Net APR (%)' },
      { name: 'aprs7d', type: 'number[]', desc: 'Trailing 7 finalized days of Net APR (%)' },
      { name: 'weekdayAprs10d', type: 'number[]', desc: 'Mon–Fri Net APRs (%) over last 10 calendar days' },
      { name: 'voteRatio3d', type: 'number | null', desc: 'votes[t-1] / votes[t-4] (>1 = 3d inflow)' },
      { name: 'voteRatio7d', type: 'number | null', desc: 'votes[t-1] / votes[t-8] (>1 = 7d inflow)' },
      { name: 'feeToTvl1d', type: 'number', desc: 'feeUsd / tvlUsd (daily capital turnover & dynamic-fee velocity)' },
      { name: 'feeAccel1d7d', type: 'number | null', desc: 'feeUsd / median_7d_feeUsd (>1 = fee acceleration)' },
      { name: 'fortyAcresShare', type: 'number', desc: '40acres share of pool votes (0..1)' },
      { name: 'autopilotShare', type: 'number', desc: 'Aero Autopilot share of pool votes (0..1)' },
    ],
  },
  score: {
    title: 'score',
    typeExpr: 'number',
    summary:
      'Running numeric score piped sequentially through every enabled Score filter for this pool.',
    tokenClass:
      'text-amber-300 decoration-amber-400/70 hover:bg-amber-500/15 hover:text-amber-200',
    badgeClass: 'border-amber-500/30 bg-amber-500/10 text-amber-300',
    fields: [
      {
        name: 'initial value',
        type: 'pool.latestNetAprPct',
        desc: 'Seeded with the latest finalized Net APR (%) before the first Score filter',
      },
      {
        name: 'return value',
        type: 'number',
        desc: 'Must return a number; passed as `score` into the next enabled Score filter',
      },
      {
        name: 'post-filter rule',
        type: 'score > 0 && isFinite',
        desc: 'Pools with score <= 0 or NaN/Infinity are dropped; survivors sort descending',
      },
    ],
  },
  ctx: {
    title: 'ctx',
    typeExpr: 'FilterContext',
    summary:
      'Rebalance-day lockup context, stack sizing parameters, and pure math/allocation helpers.',
    tokenClass:
      'text-emerald-300 decoration-emerald-400/70 hover:bg-emerald-500/15 hover:text-emerald-200',
    badgeClass: 'border-emerald-500/30 bg-emerald-500/10 text-emerald-300',
    fields: [
      { name: 'asOfDay', type: 'string', desc: 'Latest finalized UTC date ("YYYY-MM-DD")' },
      { name: 'aeroPriceUsd', type: 'number', desc: 'On-chain AERO spot price (USD)' },
      { name: 'stakeAero', type: 'number', desc: 'Active voting power for this tranche (sAERO)' },
      { name: 'stakeUsd', type: 'number', desc: 'stakeAero * aeroPriceUsd' },
      { name: 'topN', type: 'number', desc: 'Target pool count from Pools per Vote' },
      { name: 'lockDays', type: 'number', desc: 'Forward lockup horizon in days (default 3)' },
      { name: 'weekdaysAhead', type: 'number', desc: 'Mon–Fri days in upcoming lockup window' },
      { name: 'weekendDaysAhead', type: 'number', desc: 'Sat–Sun days in upcoming lockup window' },
      { name: 'isEnabled(id)', type: 'boolean', desc: 'Check if another filter ID is active' },
      { name: 'median(xs)', type: 'number', desc: 'Median of finite numbers' },
      { name: 'mean(xs)', type: 'number', desc: 'Arithmetic mean of finite numbers' },
      { name: 'stdev(xs)', type: 'number', desc: 'Sample standard deviation (n - 1)' },
      { name: 'clamp(x, lo, hi)', type: 'number', desc: 'Clamp x into [lo, hi]' },
      { name: 'equalWeightTopN(scored, n)', type: 'Record<string, number>', desc: 'Equal 1/n weights on top n pools' },
      { name: 'waterFill(scored, opts?)', type: 'Record<string, number>', desc: 'Concave KKT vote-depth allocator ({ maxWeight?, minWeight?, maxPools? })' },
    ],
  },
  scored: {
    title: 'scored',
    typeExpr: 'ScoredPool[]',
    summary:
      'Pools that passed every enabled Gate and finished with a finite score > 0, sorted highest score first.',
    tokenClass:
      'text-violet-300 decoration-violet-400/70 hover:bg-violet-500/15 hover:text-violet-200',
    badgeClass: 'border-violet-500/30 bg-violet-500/10 text-violet-300',
    fields: [
      { name: 'scored[i].pool', type: 'FilterPool', desc: 'Full pool snapshot & trailing metrics object' },
      { name: 'scored[i].score', type: 'number', desc: 'Final positive score after all Score filters' },
      { name: 'return value', type: 'Record<poolId, number>', desc: 'Target weights; Rust WASM auto-normalizes them to sum to 1.0' },
    ],
  },
};

interface FilterParamSignatureProps {
  fnName: 'filter' | 'allocate';
  params: SignatureParamKey[];
}

export function FilterParamSignature({
  fnName,
  params,
}: FilterParamSignatureProps) {
  const [activeKey, setActiveKey] = useState<SignatureParamKey | null>(null);
  const [pinnedKey, setPinnedKey] = useState<SignatureParamKey | null>(null);
  const [pos, setPos] = useState<{ top: number; left: number; placeAbove: boolean } | null>(null);
  const closeTimerRef = useRef<number | null>(null);
  const anchorRefs = useRef<Partial<Record<SignatureParamKey, HTMLButtonElement | null>>>({});
  const tooltipRef = useRef<HTMLDivElement | null>(null);

  const visibleKey = pinnedKey ?? activeKey;

  const clearCloseTimer = () => {
    if (closeTimerRef.current !== null) {
      window.clearTimeout(closeTimerRef.current);
      closeTimerRef.current = null;
    }
  };

  const updatePosition = (key: SignatureParamKey) => {
    const el = anchorRefs.current[key];
    if (!el) return;
    const rect = el.getBoundingClientRect();
    const tooltipWidth = 420;
    const margin = 12;
    const left = Math.min(
      Math.max(margin, rect.left),
      Math.max(margin, window.innerWidth - tooltipWidth - margin),
    );
    const spaceBelow = window.innerHeight - rect.bottom;
    const placeAbove = spaceBelow < 320 && rect.top > spaceBelow;
    const top = placeAbove ? rect.top - 8 : rect.bottom + 8;
    setPos({ top, left, placeAbove });
  };

  const openHover = (key: SignatureParamKey) => {
    clearCloseTimer();
    if (pinnedKey && pinnedKey !== key) {
      setPinnedKey(null);
    }
    setActiveKey(key);
    updatePosition(key);
  };

  const scheduleClose = () => {
    clearCloseTimer();
    closeTimerRef.current = window.setTimeout(() => {
      setActiveKey(null);
    }, 140);
  };

  const togglePin = (key: SignatureParamKey) => {
    clearCloseTimer();
    if (pinnedKey === key) {
      setPinnedKey(null);
      setActiveKey(null);
      return;
    }
    setPinnedKey(key);
    setActiveKey(key);
    updatePosition(key);
  };

  useEffect(() => {
    if (!visibleKey) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        setPinnedKey(null);
        setActiveKey(null);
      }
    };
    const onPointerDown = (e: MouseEvent) => {
      const target = e.target as Node | null;
      if (!target) return;
      if (tooltipRef.current?.contains(target)) return;
      const clickedAnchor = Object.values(anchorRefs.current).some((btn) =>
        btn?.contains(target),
      );
      if (!clickedAnchor) {
        setPinnedKey(null);
        setActiveKey(null);
      }
    };
    const onReposition = () => updatePosition(visibleKey);

    window.addEventListener('keydown', onKeyDown);
    window.addEventListener('mousedown', onPointerDown);
    window.addEventListener('scroll', onReposition, true);
    window.addEventListener('resize', onReposition);
    return () => {
      window.removeEventListener('keydown', onKeyDown);
      window.removeEventListener('mousedown', onPointerDown);
      window.removeEventListener('scroll', onReposition, true);
      window.removeEventListener('resize', onReposition);
    };
  }, [visibleKey]);

  useEffect(() => clearCloseTimer, []);

  const spec = visibleKey ? PARAM_DOCS[visibleKey] : null;

  return (
    <div className="flex flex-wrap items-center justify-between gap-1 font-mono text-[10px] text-slate-400">
      <div className="flex flex-wrap items-center">
        <span>function {fnName}(</span>
        {params.map((key, idx) => {
          const doc = PARAM_DOCS[key];
          const isOpen = visibleKey === key;
          return (
            <span key={key} className="inline-flex items-center">
              <button
                ref={(el) => {
                  anchorRefs.current[key] = el;
                }}
                type="button"
                aria-expanded={isOpen}
                aria-label={`Inspect ${doc.title} (${doc.typeExpr}) data structure`}
                onMouseEnter={() => openHover(key)}
                onMouseLeave={scheduleClose}
                onFocus={() => openHover(key)}
                onBlur={scheduleClose}
                onClick={() => togglePin(key)}
                className={`cursor-help rounded px-0.5 underline decoration-dotted underline-offset-2 transition focus:outline-none focus:ring-1 focus:ring-slate-500 ${doc.tokenClass} ${
                  isOpen ? 'bg-slate-800/80' : ''
                }`}
              >
                {key}
              </button>
              {idx < params.length - 1 && <span className="mr-1">,</span>}
            </span>
          );
        })}
        <span>) {'{'}</span>
      </div>
      <span className="text-[9px] text-slate-500">hover/click params</span>

      {spec &&
        pos &&
        createPortal(
          <div
            ref={tooltipRef}
            role="tooltip"
            onMouseEnter={clearCloseTimer}
            onMouseLeave={scheduleClose}
            style={{
              position: 'fixed',
              top: pos.top,
              left: pos.left,
              transform: pos.placeAbove ? 'translateY(-100%)' : undefined,
              zIndex: 60,
            }}
            className="w-[min(420px,calc(100vw-24px))] rounded-xl border border-slate-700/90 bg-[#0B0F17]/95 p-3 shadow-2xl shadow-black/70 backdrop-blur-md"
          >
            <div className="flex items-center justify-between gap-2 border-b border-slate-800 pb-2">
              <div className="flex items-center gap-2 font-mono text-xs">
                <span className="font-semibold text-slate-100">{spec.title}</span>
                <span
                  className={`rounded border px-1.5 py-0.5 text-[10px] ${spec.badgeClass}`}
                >
                  {spec.typeExpr}
                </span>
              </div>
              {pinnedKey === visibleKey && (
                <button
                  type="button"
                  onClick={() => {
                    setPinnedKey(null);
                    setActiveKey(null);
                  }}
                  className="rounded px-1.5 py-0.5 font-mono text-[10px] text-slate-400 hover:bg-slate-800 hover:text-slate-200"
                >
                  esc
                </button>
              )}
            </div>

            <p className="mt-1.5 text-[11px] leading-snug text-slate-300">
              {spec.summary}
            </p>

            <div className="mt-2 max-h-64 overflow-y-auto pr-1">
              <div className="divide-y divide-slate-800/70 rounded-lg border border-slate-800/80 bg-slate-950/80">
                {spec.fields.map((field) => (
                  <div
                    key={field.name}
                    className="flex flex-col gap-0.5 px-2.5 py-1.5"
                  >
                    <div className="flex flex-wrap items-baseline gap-1.5 font-mono text-[10px]">
                      <span className="font-semibold text-slate-100">
                        {field.name}
                      </span>
                      <span className="text-sky-300/90">{field.type}</span>
                    </div>
                    <span className="text-[10px] leading-snug text-slate-400">
                      {field.desc}
                    </span>
                  </div>
                ))}
              </div>
            </div>
          </div>,
          document.body,
        )}
    </div>
  );
}
