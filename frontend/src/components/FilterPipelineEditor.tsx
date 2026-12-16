import {
  Check,
  Code2,
  Copy,
  Download,
  HelpCircle,
  Play,
  Plus,
  RotateCcw,
  Trash2,
  Upload,
} from 'lucide-react';
import { useState } from 'react';
import {
  CUSTOM_FILTER_TEMPLATES,
  DEFAULT_EQUAL_WEIGHT_CODE,
  DEFAULT_FILTERS,
  DEFAULT_WATERFILL_CODE,
  isAllocatorModified,
  isFilterModified,
  parseImportedPipeline,
  type AllocatorPreset,
  type FilterPipelineConfig,
  type FilterStageKind,
  type StrategyFilter,
} from '../engine/filters';
import { FilterParamSignature } from './FilterParamSignature';

interface FilterPipelineEditorProps {
  pipeline: FilterPipelineConfig;
  elapsedMs: number | null;
  loading: boolean;
  error: string | null;
  onChange: (
    updater: (current: FilterPipelineConfig) => FilterPipelineConfig,
  ) => void;
  onResetAll: () => void;
  onSwitchPreset: (preset: AllocatorPreset) => void;
}

const API_CHEATSHEET = `pool: { poolId, symbol, kind, feeTierBps, tvlUsd, totalVotesAero,
        isCapped, isTokenizedStock, feeUsd, bribeUsd, latestNetAprPct,
        aprs7d, weekdayAprs10d, voteRatio3d, voteRatio7d,
        fortyAcresShare, autopilotShare }
ctx:  { asOfDay, aeroPriceUsd, stakeAero, stakeUsd, topN, lockDays,
        weekdaysAhead, weekendDaysAhead, isEnabled(id),
        median(xs), mean(xs), stdev(xs), clamp(x, lo, hi),
        equalWeightTopN(scored, n), waterFill(scored, opts) }`;

export function FilterPipelineEditor({
  pipeline,
  elapsedMs,
  loading,
  error,
  onChange,
  onResetAll,
  onSwitchPreset,
}: FilterPipelineEditorProps) {
  const [expandedId, setExpandedId] = useState<string | null>(null);
  const [draftCode, setDraftCode] = useState<Record<string, string>>({});
  const [appliedId, setAppliedId] = useState<string | null>(null);
  const [showAddMenu, setShowAddMenu] = useState(false);
  const [showDocs, setShowDocs] = useState(false);
  const [showImport, setShowImport] = useState(false);
  const [importText, setImportText] = useState('');
  const [importError, setImportError] = useState<string | null>(null);
  const [copiedJson, setCopiedJson] = useState(false);

  const flashApplied = (id: string) => {
    setAppliedId(id);
    window.setTimeout(() => {
      setAppliedId((prev) => (prev === id ? null : prev));
    }, 1500);
  };

  const toggleExpand = (id: string, currentCode: string) => {
    if (expandedId === id) {
      setExpandedId(null);
      return;
    }
    setDraftCode((prev) => ({ ...prev, [id]: currentCode }));
    setExpandedId(id);
  };

  const applyFilterCode = (id: string) => {
    onChange((cur) => ({
      ...cur,
      filters: cur.filters.map((f) => {
        if (f.id !== id) return f;
        const nextCode = draftCode[id] ?? f.code;
        return { ...f, code: nextCode, enabled: true };
      }),
    }));
    flashApplied(id);
  };

  const applyAllocatorCode = () => {
    onChange((cur) => ({
      ...cur,
      allocator: {
        ...cur.allocator,
        code: draftCode['__allocator__'] ?? cur.allocator.code,
      },
    }));
    flashApplied('__allocator__');
  };

  const resetSingleFilter = (id: string) => {
    const def = DEFAULT_FILTERS.find((d) => d.id === id);
    if (!def) return;
    setDraftCode((prev) => ({ ...prev, [id]: def.code }));
    onChange((cur) => ({
      ...cur,
      filters: cur.filters.map((f) =>
        f.id === id ? { ...f, code: def.code, enabled: def.enabled } : f,
      ),
    }));
  };

  const resetAllocator = () => {
    const def =
      pipeline.allocator.preset === 'water_fill'
        ? DEFAULT_WATERFILL_CODE
        : DEFAULT_EQUAL_WEIGHT_CODE;
    setDraftCode((prev) => ({ ...prev, __allocator__: def }));
    onChange((cur) => ({
      ...cur,
      allocator: { ...cur.allocator, code: def },
    }));
  };

  const addCustomFilter = (
    kind: FilterStageKind,
    name: string,
    description: string,
    code: string,
  ) => {
    const id = `custom_${Date.now()}`;
    const newFilter: StrategyFilter = {
      id,
      name,
      description,
      kind,
      enabled: true,
      builtIn: false,
      code,
    };
    onChange((cur) => ({
      ...cur,
      filters: [...cur.filters, newFilter],
    }));
    setDraftCode((prev) => ({ ...prev, [id]: code }));
    setExpandedId(id);
    setShowAddMenu(false);
  };

  const deleteFilter = (id: string) => {
    if (expandedId === id) setExpandedId(null);
    onChange((cur) => ({
      ...cur,
      filters: cur.filters.filter((f) => f.id !== id),
    }));
  };

  const copyPipelineJson = () => {
    void navigator.clipboard.writeText(JSON.stringify(pipeline, null, 2));
    setCopiedJson(true);
    window.setTimeout(() => setCopiedJson(false), 1600);
  };

  const handleImport = () => {
    try {
      const imported = parseImportedPipeline(importText);
      onChange(() => imported);
      setImportError(null);
      setShowImport(false);
      setImportText('');
      setExpandedId(null);
    } catch (err) {
      setImportError(err instanceof Error ? err.message : String(err));
    }
  };

  const allocDirty = isAllocatorModified(pipeline.allocator);
  const allocDraft =
    draftCode['__allocator__'] ?? pipeline.allocator.code;

  return (
    <div className="flex flex-col gap-2.5">
      {/* Engine pill & quick actions */}
      <div className="flex items-center justify-between gap-2">
        <span className="inline-flex items-center gap-1 rounded-full border border-emerald-500/30 bg-emerald-500/10 px-2 py-0.5 font-mono text-[10px] text-emerald-300">
          {loading
            ? 'Running WASM…'
            : `Local WASM${elapsedMs !== null ? ` · ${elapsedMs}ms` : ''}`}
        </span>
        <div className="flex items-center gap-1">
          <button
            type="button"
            onClick={() => setShowDocs((v) => !v)}
            title="Show pool & ctx JS API reference"
            className={`rounded p-1 transition ${
              showDocs
                ? 'bg-sky-500/20 text-sky-300'
                : 'text-slate-400 hover:bg-slate-800 hover:text-slate-200'
            }`}
          >
            <HelpCircle className="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            onClick={copyPipelineJson}
            title="Copy Filters JSON"
            className="rounded p-1 text-slate-400 transition hover:bg-slate-800 hover:text-slate-200"
          >
            {copiedJson ? (
              <Check className="h-3.5 w-3.5 text-emerald-400" />
            ) : (
              <Copy className="h-3.5 w-3.5" />
            )}
          </button>
          <button
            type="button"
            onClick={() => {
              setShowImport((v) => !v);
              setImportError(null);
            }}
            title="Import Filters JSON"
            className={`rounded p-1 transition ${
              showImport
                ? 'bg-emerald-500/20 text-emerald-300'
                : 'text-slate-400 hover:bg-slate-800 hover:text-slate-200'
            }`}
          >
            <Upload className="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            onClick={() => {
              setExpandedId(null);
              setDraftCode({});
              onResetAll();
            }}
            title="Reset all Filters to Wingman V2 defaults"
            className="rounded p-1 text-slate-400 transition hover:bg-slate-800 hover:text-amber-300"
          >
            <RotateCcw className="h-3.5 w-3.5" />
          </button>
        </div>
      </div>

      {/* Inline filter execution error banner (visible right where the user edits) */}
      {error && (
        <div className="rounded-lg border border-rose-500/40 bg-rose-950/40 px-2.5 py-2 font-mono text-[10px] leading-snug text-rose-200">
          {error}
        </div>
      )}

      {/* Collapsible JS API Reference */}
      {showDocs && (
        <pre className="overflow-x-auto rounded-lg border border-sky-500/25 bg-sky-950/20 p-2 font-mono text-[10px] leading-relaxed text-sky-200">
          {API_CHEATSHEET}
        </pre>
      )}

      {/* Collapsible JSON Importer */}
      {showImport && (
        <div className="flex flex-col gap-1.5 rounded-lg border border-slate-700 bg-slate-900 p-2">
          <div className="flex items-center justify-between text-[11px] font-medium text-slate-200">
            <span className="inline-flex items-center gap-1">
              <Download className="h-3 w-3 text-emerald-400" />
              Import Filter Pipeline JSON
            </span>
          </div>
          <textarea
            rows={4}
            value={importText}
            onChange={(e) => setImportText(e.target.value)}
            placeholder='Paste exported {"version": 1, "filters": [...], "allocator": {...}}'
            className="w-full rounded border border-slate-700 bg-slate-950 p-1.5 font-mono text-[10px] text-slate-200 focus:border-emerald-500 focus:outline-none"
          />
          {importError && (
            <div className="text-[10px] text-rose-300">{importError}</div>
          )}
          <div className="flex justify-end gap-1.5">
            <button
              type="button"
              onClick={() => setShowImport(false)}
              className="rounded border border-slate-700 px-2 py-1 text-[10px] text-slate-400 hover:text-slate-200"
            >
              Cancel
            </button>
            <button
              type="button"
              onClick={handleImport}
              className="rounded bg-emerald-500 px-2 py-1 text-[10px] font-semibold text-slate-950 hover:bg-emerald-400"
            >
              Import
            </button>
          </div>
        </div>
      )}

      {/* Allocation Engine + editable allocator JS */}
      <div className="flex flex-col gap-1.5 border-b border-slate-800/80 pb-2.5">
        <div className="flex items-center justify-between text-xs">
          <span className="font-medium text-slate-200">
            Allocation Filter
            {allocDirty && (
              <span className="ml-1.5 inline-block h-1.5 w-1.5 rounded-full bg-amber-400 align-middle" />
            )}
          </span>
          <button
            type="button"
            onClick={() => toggleExpand('__allocator__', pipeline.allocator.code)}
            className={`inline-flex items-center gap-1 rounded px-1.5 py-0.5 font-mono text-[10px] transition ${
              expandedId === '__allocator__'
                ? 'bg-emerald-500/20 text-emerald-300 ring-1 ring-emerald-500/40'
                : 'bg-slate-900 text-slate-400 hover:text-slate-200'
            }`}
          >
            <Code2 className="h-3 w-3" />
            JS
          </button>
        </div>
        <div className="grid grid-cols-2 gap-1">
          <button
            type="button"
            onClick={() => {
              onSwitchPreset('equal_weight');
              setDraftCode((prev) => ({
                ...prev,
                __allocator__: DEFAULT_EQUAL_WEIGHT_CODE,
              }));
            }}
            className={`rounded py-1 text-[11px] font-medium transition ${
              pipeline.allocator.preset === 'equal_weight'
                ? 'bg-emerald-500/20 text-emerald-300 ring-1 ring-emerald-500/40'
                : 'bg-slate-900 text-slate-400 hover:text-slate-200'
            }`}
          >
            Equal-Weight
          </button>
          <button
            type="button"
            onClick={() => {
              onSwitchPreset('water_fill');
              setDraftCode((prev) => ({
                ...prev,
                __allocator__: DEFAULT_WATERFILL_CODE,
              }));
            }}
            className={`rounded py-1 text-[11px] font-medium transition ${
              pipeline.allocator.preset === 'water_fill'
                ? 'bg-emerald-500/20 text-emerald-300 ring-1 ring-emerald-500/40'
                : 'bg-slate-900 text-slate-400 hover:text-slate-200'
            }`}
          >
            WaterFill (250k+)
          </button>
        </div>

        {expandedId === '__allocator__' && (
          <div className="mt-1 flex flex-col gap-1.5 rounded-lg border border-slate-700/80 bg-slate-950 p-2">
            <FilterParamSignature fnName="allocate" params={['scored', 'ctx']} />
            <textarea
              rows={5}
              spellCheck={false}
              value={allocDraft}
              onChange={(e) =>
                setDraftCode((prev) => ({
                  ...prev,
                  __allocator__: e.target.value,
                }))
              }
              onKeyDown={(e) => {
                if ((e.metaKey || e.ctrlKey) && e.key === 'Enter') {
                  e.preventDefault();
                  applyAllocatorCode();
                }
              }}
              className="w-full rounded border border-slate-800 bg-[#07090C] p-1.5 font-mono text-[11px] leading-relaxed text-emerald-200 focus:border-emerald-500 focus:outline-none"
            />
            <div className="flex items-center justify-between">
              <span className="font-mono text-[10px] text-slate-500">{'}'}</span>
              <div className="flex items-center gap-1.5">
                <button
                  type="button"
                  onClick={resetAllocator}
                  className="rounded border border-slate-700 px-2 py-0.5 text-[10px] text-slate-400 hover:text-slate-200"
                >
                  Reset
                </button>
                <button
                  type="button"
                  onClick={applyAllocatorCode}
                  className="inline-flex items-center gap-1 rounded bg-emerald-500 px-2 py-0.5 text-[10px] font-semibold text-slate-950 hover:bg-emerald-400"
                >
                  {appliedId === '__allocator__' ? (
                    <>
                      <Check className="h-2.5 w-2.5" />
                      Applied
                    </>
                  ) : (
                    <>
                      <Play className="h-2.5 w-2.5" />
                      Run
                    </>
                  )}
                </button>
              </div>
            </div>
          </div>
        )}
      </div>

      {/* Filter list */}
      <div className="flex flex-col gap-2">
        {pipeline.filters.map((filter) => {
          const isOpen = expandedId === filter.id;
          const modified = isFilterModified(filter);
          const draft = draftCode[filter.id] ?? filter.code;
          const hasUnsaved = isOpen && draft !== filter.code;

          return (
            <div
              key={filter.id}
              className="flex flex-col gap-1 border-b border-slate-800/80 pb-2"
            >
              <div className="flex items-start justify-between gap-2">
                <label className="flex min-w-0 flex-1 cursor-pointer items-start gap-2">
                  <input
                    type="checkbox"
                    checked={filter.enabled}
                    onChange={(e) =>
                      onChange((cur) => ({
                        ...cur,
                        filters: cur.filters.map((f) =>
                          f.id === filter.id
                            ? { ...f, enabled: e.target.checked }
                            : f,
                        ),
                      }))
                    }
                    className="mt-0.5 h-3.5 w-3.5 shrink-0 accent-emerald-500"
                  />
                  <div className="min-w-0">
                    <div className="flex flex-wrap items-center gap-1.5 text-xs font-medium text-slate-200">
                      <span className={filter.enabled ? '' : 'text-slate-500'}>
                        {filter.name}
                      </span>
                      <span
                        className={`rounded px-1 py-0.2 font-mono text-[9px] uppercase ${
                          filter.kind === 'gate'
                            ? 'bg-sky-500/15 text-sky-300'
                            : 'bg-emerald-500/15 text-emerald-300'
                        }`}
                      >
                        {filter.kind}
                      </span>
                      {modified && (
                        <span
                          title="Edited from default"
                          className="h-1.5 w-1.5 rounded-full bg-amber-400"
                        />
                      )}
                    </div>
                    <p className="mt-0.5 text-[11px] leading-snug text-slate-400">
                      {filter.description}
                    </p>
                  </div>
                </label>

                <button
                  type="button"
                  onClick={() => toggleExpand(filter.id, filter.code)}
                  title="Edit filter JavaScript"
                  className={`shrink-0 inline-flex items-center gap-1 rounded px-1.5 py-0.5 font-mono text-[10px] transition ${
                    isOpen
                      ? 'bg-emerald-500/20 text-emerald-300 ring-1 ring-emerald-500/40'
                      : 'bg-slate-900 text-slate-400 hover:text-slate-200'
                  }`}
                >
                  <Code2 className="h-3 w-3" />
                  JS
                </button>
              </div>

              {isOpen && (
                <div className="mt-1 flex flex-col gap-1.5 rounded-lg border border-slate-700/80 bg-slate-950 p-2">
                  {!filter.builtIn && (
                    <div className="flex items-center gap-1.5">
                      <input
                        type="text"
                        value={filter.name}
                        onChange={(e) =>
                          onChange((cur) => ({
                            ...cur,
                            filters: cur.filters.map((f) =>
                              f.id === filter.id
                                ? { ...f, name: e.target.value }
                                : f,
                            ),
                          }))
                        }
                        className="min-w-0 flex-1 rounded border border-slate-800 bg-slate-900 px-2 py-0.5 text-[11px] text-slate-100 focus:border-emerald-500 focus:outline-none"
                        placeholder="Filter name"
                      />
                      <select
                        value={filter.kind}
                        onChange={(e) =>
                          onChange((cur) => ({
                            ...cur,
                            filters: cur.filters.map((f) =>
                              f.id === filter.id
                                ? {
                                    ...f,
                                    kind: e.target.value as FilterStageKind,
                                  }
                                : f,
                            ),
                          }))
                        }
                        className="rounded border border-slate-800 bg-slate-900 px-1.5 py-0.5 font-mono text-[10px] text-slate-200 focus:border-emerald-500 focus:outline-none"
                      >
                        <option value="gate">gate</option>
                        <option value="score">score</option>
                      </select>
                    </div>
                  )}

                  <FilterParamSignature
                    fnName="filter"
                    params={
                      filter.kind === 'gate'
                        ? ['pool', 'ctx']
                        : ['pool', 'score', 'ctx']
                    }
                  />
                  <textarea
                    rows={Math.min(10, Math.max(4, draft.split('\n').length + 1))}
                    spellCheck={false}
                    value={draft}
                    onChange={(e) =>
                      setDraftCode((prev) => ({
                        ...prev,
                        [filter.id]: e.target.value,
                      }))
                    }
                    onKeyDown={(e) => {
                      if ((e.metaKey || e.ctrlKey) && e.key === 'Enter') {
                        e.preventDefault();
                        applyFilterCode(filter.id);
                      }
                      if (e.key === 'Tab') {
                        e.preventDefault();
                        const target = e.currentTarget;
                        const start = target.selectionStart;
                        const end = target.selectionEnd;
                        const next = `${draft.slice(0, start)}  ${draft.slice(end)}`;
                        setDraftCode((prev) => ({
                          ...prev,
                          [filter.id]: next,
                        }));
                        window.requestAnimationFrame(() => {
                          target.selectionStart = target.selectionEnd =
                            start + 2;
                        });
                      }
                    }}
                    className="w-full rounded border border-slate-800 bg-[#07090C] p-1.5 font-mono text-[11px] leading-relaxed text-emerald-200 focus:border-emerald-500 focus:outline-none"
                  />
                  <div className="flex items-center justify-between gap-2">
                    <span className="font-mono text-[10px] text-slate-500">
                      {'}'} · ⌘/Ctrl+Enter
                    </span>
                    <div className="flex items-center gap-1.5">
                      {filter.builtIn ? (
                        <button
                          type="button"
                          onClick={() => resetSingleFilter(filter.id)}
                          className="rounded border border-slate-700 px-2 py-0.5 text-[10px] text-slate-400 hover:text-slate-200"
                        >
                          Reset
                        </button>
                      ) : (
                        <button
                          type="button"
                          onClick={() => deleteFilter(filter.id)}
                          className="inline-flex items-center gap-0.5 rounded border border-rose-500/30 px-2 py-0.5 text-[10px] text-rose-300 hover:bg-rose-950/40"
                        >
                          <Trash2 className="h-2.5 w-2.5" />
                          Delete
                        </button>
                      )}
                      <button
                        type="button"
                        onClick={() => applyFilterCode(filter.id)}
                        className={`inline-flex items-center gap-1 rounded px-2 py-0.5 text-[10px] font-semibold transition ${
                          hasUnsaved
                            ? 'bg-emerald-400 text-slate-950 ring-1 ring-emerald-300'
                            : 'bg-emerald-500 text-slate-950 hover:bg-emerald-400'
                        }`}
                      >
                        {appliedId === filter.id ? (
                          <>
                            <Check className="h-2.5 w-2.5" />
                            Applied
                          </>
                        ) : (
                          <>
                            <Play className="h-2.5 w-2.5" />
                            {filter.enabled ? 'Run' : 'Enable & Run'}
                          </>
                        )}
                      </button>
                    </div>
                  </div>
                </div>
              )}
            </div>
          );
        })}
      </div>

      {/* Add custom filter */}
      <div className="relative">
        <button
          type="button"
          onClick={() => setShowAddMenu((v) => !v)}
          className="inline-flex w-full items-center justify-center gap-1.5 rounded-lg border border-dashed border-slate-700 bg-slate-900/60 px-3 py-1.5 text-xs font-medium text-slate-300 transition hover:border-emerald-500/50 hover:text-emerald-300"
        >
          <Plus className="h-3.5 w-3.5" />
          Add Custom JS Filter
        </button>

        {showAddMenu && (
          <div className="mt-1.5 flex flex-col gap-1 rounded-lg border border-slate-700 bg-slate-900 p-1.5">
            {CUSTOM_FILTER_TEMPLATES.map((tpl) => (
              <button
                key={tpl.label}
                type="button"
                onClick={() =>
                  addCustomFilter(tpl.kind, tpl.name, tpl.description, tpl.code)
                }
                className="flex flex-col rounded px-2 py-1.5 text-left transition hover:bg-slate-800"
              >
                <span className="text-[11px] font-medium text-slate-200">
                  {tpl.label}
                </span>
                <span className="text-[10px] text-slate-400">
                  {tpl.description}
                </span>
              </button>
            ))}
            <div className="mt-0.5 grid grid-cols-2 gap-1 border-t border-slate-800 pt-1">
              <button
                type="button"
                onClick={() =>
                  addCustomFilter(
                    'gate',
                    'Custom Gate Filter',
                    'Return true to include pool.',
                    'return true;',
                  )
                }
                className="rounded bg-slate-950 px-2 py-1 text-[10px] font-medium text-sky-300 hover:bg-slate-800"
              >
                + Blank Gate
              </button>
              <button
                type="button"
                onClick={() =>
                  addCustomFilter(
                    'score',
                    'Custom Score Filter',
                    'Return updated pool score.',
                    'return score;',
                  )
                }
                className="rounded bg-slate-950 px-2 py-1 text-[10px] font-medium text-emerald-300 hover:bg-slate-800"
              >
                + Blank Score
              </button>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
