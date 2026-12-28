import {
  Check,
  Code2,
  Copy,
  Download,
  HelpCircle,
  Plus,
  RotateCcw,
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
import { FilterCodeModal } from './FilterCodeModal';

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
        feeToTvl1d, feeAccel1d7d, fortyAcresShare, autopilotShare }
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
  const [modalTargetId, setModalTargetId] = useState<string | null>(null);
  const [draftCode, setDraftCode] = useState<string>('');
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

  const openEditorModal = (id: string, currentCode: string) => {
    setDraftCode(currentCode);
    setModalTargetId(id);
  };

  const closeEditorModal = () => {
    setModalTargetId(null);
  };

  const applyFilterCode = (id: string, nextCode: string) => {
    onChange((cur) => ({
      ...cur,
      filters: cur.filters.map((f) =>
        f.id === id ? { ...f, code: nextCode, enabled: true } : f,
      ),
    }));
    flashApplied(id);
    setModalTargetId(null);
  };

  const applyAllocatorCode = (nextCode: string) => {
    onChange((cur) => ({
      ...cur,
      allocator: {
        ...cur.allocator,
        code: nextCode,
      },
    }));
    flashApplied('__allocator__');
    setModalTargetId(null);
  };

  const resetSingleFilter = (id: string) => {
    const def = DEFAULT_FILTERS.find((d) => d.id === id);
    if (!def) return;
    setDraftCode(def.code);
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
    setDraftCode(def);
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
    setShowAddMenu(false);
    openEditorModal(id, code);
  };

  const deleteFilter = (id: string) => {
    if (modalTargetId === id) setModalTargetId(null);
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
      setModalTargetId(null);
    } catch (err) {
      setImportError(err instanceof Error ? err.message : String(err));
    }
  };

  const allocDirty = isAllocatorModified(pipeline.allocator);
  const activeModalFilter =
    modalTargetId && modalTargetId !== '__allocator__'
      ? (pipeline.filters.find((f) => f.id === modalTargetId) ?? null)
      : null;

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
              setModalTargetId(null);
              onResetAll();
            }}
            title="Reset all Filters to Wingman V2 defaults"
            className="rounded p-1 text-slate-400 transition hover:bg-slate-800 hover:text-amber-300"
          >
            <RotateCcw className="h-3.5 w-3.5" />
          </button>
        </div>
      </div>

      {/* Inline filter execution error banner */}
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

      {/* Allocation Engine + modal JS editor trigger */}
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
            onClick={() =>
              openEditorModal('__allocator__', pipeline.allocator.code)
            }
            title="Open Allocation Filter code editor"
            className={`inline-flex items-center gap-1 rounded px-1.5 py-0.5 font-mono text-[10px] transition ${
              appliedId === '__allocator__'
                ? 'bg-emerald-500/20 text-emerald-300 ring-1 ring-emerald-500/40'
                : 'bg-slate-900 text-slate-400 hover:bg-slate-800 hover:text-slate-100'
            }`}
          >
            {appliedId === '__allocator__' ? (
              <>
                <Check className="h-3 w-3" />
                Saved
              </>
            ) : (
              <>
                <Code2 className="h-3 w-3" />
                JS
              </>
            )}
          </button>
        </div>
        <div className="grid grid-cols-2 gap-1">
          <button
            type="button"
            onClick={() => onSwitchPreset('equal_weight')}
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
            onClick={() => onSwitchPreset('water_fill')}
            className={`rounded py-1 text-[11px] font-medium transition ${
              pipeline.allocator.preset === 'water_fill'
                ? 'bg-emerald-500/20 text-emerald-300 ring-1 ring-emerald-500/40'
                : 'bg-slate-900 text-slate-400 hover:text-slate-200'
            }`}
          >
            WaterFill (250k+)
          </button>
        </div>
      </div>

      {/* Filter list */}
      <div className="flex flex-col gap-2">
        {pipeline.filters.map((filter) => {
          const modified = isFilterModified(filter);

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
                  onClick={() => openEditorModal(filter.id, filter.code)}
                  title="Open filter JavaScript editor"
                  className={`inline-flex shrink-0 items-center gap-1 rounded px-1.5 py-0.5 font-mono text-[10px] transition ${
                    appliedId === filter.id
                      ? 'bg-emerald-500/20 text-emerald-300 ring-1 ring-emerald-500/40'
                      : 'bg-slate-900 text-slate-400 hover:bg-slate-800 hover:text-slate-100'
                  }`}
                >
                  {appliedId === filter.id ? (
                    <>
                      <Check className="h-3 w-3" />
                      Saved
                    </>
                  ) : (
                    <>
                      <Code2 className="h-3 w-3" />
                      JS
                    </>
                  )}
                </button>
              </div>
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
                    `// Config — return true to keep the pool, false to drop it\nconst minTvlUsd = 100_000;\n\nreturn pool.tvlUsd >= minTvlUsd;`,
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
                    `// Config — return the adjusted numeric score for this pool\nconst multiplier = 1.0;\n\nreturn score * multiplier;`,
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

      {/* Modal JS Code Editor — Allocation Filter */}
      {modalTargetId === '__allocator__' && (
        <FilterCodeModal
          title={
            pipeline.allocator.preset === 'water_fill'
              ? 'Allocation Filter — WaterFill (250k+)'
              : 'Allocation Filter — Equal-Weight'
          }
          description={
            pipeline.allocator.preset === 'water_fill'
              ? 'Distributes votes across top pools by concave vote-depth WaterFill to avoid self-dilution on large stacks.'
              : 'Splits your voting power equally across the Top N highest-scoring pools.'
          }
          badge="allocator"
          fnName="allocate"
          params={['scored', 'ctx']}
          code={draftCode}
          originalCode={pipeline.allocator.code}
          isModified={allocDirty}
          isBuiltIn
          isEnabled
          error={error}
          elapsedMs={elapsedMs}
          loading={loading}
          onChangeCode={setDraftCode}
          onReset={resetAllocator}
          onApplyAndRun={applyAllocatorCode}
          onClose={closeEditorModal}
        />
      )}

      {/* Modal JS Code Editor — Gate / Score Filter */}
      {activeModalFilter && (
        <FilterCodeModal
          title={activeModalFilter.name}
          description={activeModalFilter.description}
          badge={activeModalFilter.kind}
          fnName="filter"
          params={
            activeModalFilter.kind === 'gate'
              ? ['pool', 'ctx']
              : ['pool', 'score', 'ctx']
          }
          code={draftCode}
          originalCode={activeModalFilter.code}
          isModified={isFilterModified(activeModalFilter)}
          isBuiltIn={activeModalFilter.builtIn}
          isEnabled={activeModalFilter.enabled}
          error={error}
          elapsedMs={elapsedMs}
          loading={loading}
          onChangeCode={setDraftCode}
          onRenameCustom={
            activeModalFilter.builtIn
              ? undefined
              : (nextName) =>
                  onChange((cur) => ({
                    ...cur,
                    filters: cur.filters.map((f) =>
                      f.id === activeModalFilter.id
                        ? { ...f, name: nextName }
                        : f,
                    ),
                  }))
          }
          onChangeCustomKind={
            activeModalFilter.builtIn
              ? undefined
              : (nextKind) =>
                  onChange((cur) => ({
                    ...cur,
                    filters: cur.filters.map((f) =>
                      f.id === activeModalFilter.id
                        ? { ...f, kind: nextKind }
                        : f,
                    ),
                  }))
          }
          onReset={
            activeModalFilter.builtIn
              ? () => resetSingleFilter(activeModalFilter.id)
              : undefined
          }
          onDelete={
            activeModalFilter.builtIn
              ? undefined
              : () => deleteFilter(activeModalFilter.id)
          }
          onApplyAndRun={(nextCode) =>
            applyFilterCode(activeModalFilter.id, nextCode)
          }
          onClose={closeEditorModal}
        />
      )}
    </div>
  );
}
