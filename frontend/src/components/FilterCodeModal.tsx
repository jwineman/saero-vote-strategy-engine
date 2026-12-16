import {
  Check,
  Code2,
  Play,
  RotateCcw,
  Sparkles,
  Trash2,
  X,
} from 'lucide-react';
import { useEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import type { FilterStageKind } from '../engine/filters';
import {
  applyAutoIndentNewline,
  applyIndent,
  applyOutdent,
  formatFilterJs,
  tokenizeJs,
  type HighlightTokenKind,
} from '../engine/jsFormat';

const TOKEN_CLASSES: Record<HighlightTokenKind, string> = {
  comment: 'text-slate-500',
  string: 'text-emerald-300',
  number: 'text-amber-300',
  keyword: 'text-violet-400',
  boolean: 'text-rose-300',
  param_pool: 'text-sky-300',
  param_score: 'text-amber-200',
  param_ctx: 'text-emerald-300',
  param_scored: 'text-violet-300',
  property: 'text-cyan-200',
  builtin: 'text-blue-300',
  operator: 'text-slate-400',
  plain: 'text-slate-100',
};
import {
  FilterParamSignature,
  type SignatureParamKey,
} from './FilterParamSignature';

export interface FilterCodeModalProps {
  title: string;
  description: string;
  badge: 'gate' | 'score' | 'allocator';
  fnName: 'filter' | 'allocate';
  params: SignatureParamKey[];
  code: string;
  originalCode: string;
  isModified: boolean;
  isBuiltIn: boolean;
  isEnabled: boolean;
  error: string | null;
  elapsedMs: number | null;
  loading: boolean;
  onChangeCode: (nextCode: string) => void;
  onRenameCustom?: (nextName: string) => void;
  onChangeCustomKind?: (nextKind: FilterStageKind) => void;
  onReset?: () => void;
  onDelete?: () => void;
  onApplyAndRun: (formattedCode: string) => void;
  onClose: () => void;
}

export function FilterCodeModal({
  title,
  description,
  badge,
  fnName,
  params,
  code,
  originalCode,
  isModified,
  isBuiltIn,
  isEnabled,
  error,
  elapsedMs,
  loading,
  onChangeCode,
  onRenameCustom,
  onChangeCustomKind,
  onReset,
  onDelete,
  onApplyAndRun,
  onClose,
}: FilterCodeModalProps) {
  const [justFormatted, setJustFormatted] = useState(false);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const gutterRef = useRef<HTMLDivElement | null>(null);
  const highlightRef = useRef<HTMLPreElement | null>(null);

  const lines = code.split('\n');
  const tokens = useMemo(() => tokenizeJs(code), [code]);
  const hasUnsaved = code !== originalCode;

  useEffect(() => {
    const prevOverflow = document.body.style.overflow;
    document.body.style.overflow = 'hidden';
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        // If a parameter signature tooltip is open, let its own Escape handler dismiss it first.
        if (document.querySelector('[role="tooltip"]')) return;
        onClose();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => {
      document.body.style.overflow = prevOverflow;
      window.removeEventListener('keydown', onKeyDown);
    };
  }, [onClose]);

  useEffect(() => {
    textareaRef.current?.focus();
  }, []);

  const syncScroll = () => {
    const el = textareaRef.current;
    if (!el) return;
    if (gutterRef.current) {
      gutterRef.current.scrollTop = el.scrollTop;
    }
    if (highlightRef.current) {
      highlightRef.current.scrollTop = el.scrollTop;
      highlightRef.current.scrollLeft = el.scrollLeft;
    }
  };

  const applyEdit = (edit: {
    value: string;
    selectionStart: number;
    selectionEnd: number;
  }) => {
    onChangeCode(edit.value);
    window.requestAnimationFrame(() => {
      const el = textareaRef.current;
      if (!el) return;
      el.selectionStart = edit.selectionStart;
      el.selectionEnd = edit.selectionEnd;
      syncScroll();
    });
  };

  const handleFormat = () => {
    const formatted = formatFilterJs(code);
    onChangeCode(formatted);
    setJustFormatted(true);
    window.setTimeout(() => setJustFormatted(false), 1200);
  };

  const handleKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    const target = e.currentTarget;
    if ((e.metaKey || e.ctrlKey) && e.key === 'Enter') {
      e.preventDefault();
      onApplyAndRun(code);
      return;
    }
    if (e.shiftKey && e.altKey && e.key.toLowerCase() === 'f') {
      e.preventDefault();
      handleFormat();
      return;
    }
    if (e.key === 'Tab') {
      e.preventDefault();
      const edit = e.shiftKey
        ? applyOutdent(code, target.selectionStart, target.selectionEnd)
        : applyIndent(code, target.selectionStart, target.selectionEnd);
      applyEdit(edit);
      return;
    }
    if (e.key === 'Enter' && !e.metaKey && !e.ctrlKey && !e.altKey) {
      e.preventDefault();
      const edit = applyAutoIndentNewline(
        code,
        target.selectionStart,
        target.selectionEnd,
      );
      applyEdit(edit);
    }
  };

  const badgeClass =
    badge === 'gate'
      ? 'border-sky-500/30 bg-sky-500/15 text-sky-300'
      : badge === 'allocator'
        ? 'border-violet-500/30 bg-violet-500/15 text-violet-300'
        : 'border-emerald-500/30 bg-emerald-500/15 text-emerald-300';

  return createPortal(
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-slate-950/80 p-4 backdrop-blur-sm"
      role="dialog"
      aria-modal="true"
      aria-label={`Edit ${title} JavaScript`}
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) {
          onClose();
        }
      }}
    >
      <div className="flex max-h-[90vh] w-[min(780px,calc(100vw-32px))] flex-col overflow-hidden rounded-2xl border border-slate-700/90 bg-[#0B0F17] shadow-2xl shadow-black/80">
        {/* Header */}
        <div className="flex items-start justify-between gap-3 border-b border-slate-800 px-5 py-4">
          <div className="min-w-0 flex-1">
            <div className="flex flex-wrap items-center gap-2">
              <Code2 className="h-4 w-4 shrink-0 text-emerald-400" />
              {!isBuiltIn && onRenameCustom ? (
                <input
                  type="text"
                  value={title}
                  onChange={(e) => onRenameCustom(e.target.value)}
                  placeholder="Custom filter name"
                  className="min-w-[180px] rounded-md border border-slate-700 bg-slate-900 px-2 py-0.5 text-sm font-semibold text-slate-100 focus:border-emerald-500 focus:outline-none"
                />
              ) : (
                <h3 className="text-sm font-semibold text-slate-100">{title}</h3>
              )}

              {!isBuiltIn && onChangeCustomKind && badge !== 'allocator' ? (
                <select
                  value={badge}
                  onChange={(e) =>
                    onChangeCustomKind(e.target.value as FilterStageKind)
                  }
                  className="rounded border border-slate-700 bg-slate-900 px-1.5 py-0.5 font-mono text-[10px] uppercase text-slate-200 focus:border-emerald-500 focus:outline-none"
                >
                  <option value="gate">gate</option>
                  <option value="score">score</option>
                </select>
              ) : (
                <span
                  className={`rounded border px-1.5 py-0.5 font-mono text-[10px] uppercase ${badgeClass}`}
                >
                  {badge}
                </span>
              )}

              {isModified && (
                <span className="inline-flex items-center gap-1 rounded-full bg-amber-500/10 px-2 py-0.5 text-[10px] font-medium text-amber-300">
                  <span className="h-1.5 w-1.5 rounded-full bg-amber-400" />
                  Edited
                </span>
              )}

              {hasUnsaved && (
                <span className="rounded-full bg-sky-500/10 px-2 py-0.5 text-[10px] font-medium text-sky-300">
                  Unsaved changes
                </span>
              )}
            </div>
            <p className="mt-1 text-xs leading-relaxed text-slate-400">
              {description}
            </p>
          </div>

          <button
            type="button"
            onClick={onClose}
            aria-label="Close code editor"
            className="rounded-lg p-1.5 text-slate-400 transition hover:bg-slate-800 hover:text-slate-100"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {/* Body */}
        <div className="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto px-5 py-4">
          {error && (
            <div className="rounded-lg border border-rose-500/40 bg-rose-950/40 px-3 py-2 font-mono text-xs leading-snug text-rose-200">
              {error}
            </div>
          )}

          {/* Toolbar + interactive parameter signature */}
          <div className="flex flex-col gap-2 rounded-xl border border-slate-800 bg-[#07090C]">
            <div className="flex flex-wrap items-center justify-between gap-2 border-b border-slate-800/90 bg-slate-900/60 px-3 py-2">
              <FilterParamSignature fnName={fnName} params={params} />
              <div className="flex items-center gap-2">
                <span className="hidden font-mono text-[10px] text-slate-500 sm:inline">
                  Tab / ⇧Tab indent
                </span>
                <button
                  type="button"
                  onClick={handleFormat}
                  title="Format & auto-indent code (Shift+Alt+F)"
                  className="inline-flex items-center gap-1 rounded-md border border-slate-700 bg-slate-900 px-2 py-1 text-[11px] font-medium text-slate-200 transition hover:border-sky-500/50 hover:text-sky-200"
                >
                  {justFormatted ? (
                    <>
                      <Check className="h-3 w-3 text-emerald-400" />
                      Formatted
                    </>
                  ) : (
                    <>
                      <Sparkles className="h-3 w-3 text-sky-400" />
                      Format
                    </>
                  )}
                </button>
              </div>
            </div>

            {/* Line-numbered syntax-highlighted code editor */}
            <div className="relative flex min-h-[280px] max-h-[50vh] font-mono text-[13px] leading-6">
              <div
                ref={gutterRef}
                aria-hidden="true"
                className="w-11 shrink-0 select-none overflow-hidden border-r border-slate-800/80 bg-slate-950/60 py-3 pr-2.5 text-right text-slate-600"
              >
                {lines.map((_, idx) => (
                  <div key={idx}>{idx + 1}</div>
                ))}
              </div>
              <div className="relative min-h-[280px] flex-1 overflow-hidden">
                <pre
                  ref={highlightRef}
                  aria-hidden="true"
                  style={{ tabSize: 2, fontVariantLigatures: 'none' }}
                  className="pointer-events-none absolute inset-0 m-0 overflow-hidden whitespace-pre px-3.5 py-3 font-mono text-[13px] font-normal leading-6"
                >
                  {tokens.map((tok, idx) => (
                    <span key={idx} className={TOKEN_CLASSES[tok.kind]}>
                      {tok.text}
                    </span>
                  ))}
                  {code.endsWith('\n') ? '\n' : ''}
                </pre>
                <textarea
                  ref={textareaRef}
                  spellCheck={false}
                  autoCapitalize="off"
                  autoCorrect="off"
                  wrap="off"
                  value={code}
                  onChange={(e) => onChangeCode(e.target.value)}
                  onScroll={syncScroll}
                  onKeyDown={handleKeyDown}
                  style={{
                    tabSize: 2,
                    fontVariantLigatures: 'none',
                    WebkitTextFillColor: 'transparent',
                  }}
                  className="relative z-10 h-full min-h-[280px] w-full resize-none overflow-auto whitespace-pre bg-transparent px-3.5 py-3 font-mono text-[13px] font-normal leading-6 text-transparent caret-emerald-400 selection:bg-sky-500/30 focus:outline-none"
                />
              </div>
            </div>

            <div className="flex items-center justify-between border-t border-slate-800/80 bg-slate-900/40 px-3 py-1.5 font-mono text-[11px] text-slate-500">
              <span>{'}'}</span>
              <span>
                {loading
                  ? 'Running local WASM…'
                  : elapsedMs !== null
                    ? `Local WASM · ${elapsedMs}ms · ⌘/Ctrl+Enter to run`
                    : '⌘/Ctrl+Enter to run · ⇧⌥F to format'}
              </span>
            </div>
          </div>

          <p className="text-[11px] text-slate-500">
            Tip: Edit the numbers in the <code className="text-slate-300">// Config</code> block at the top to test different thresholds — no JavaScript expertise required. Hover or click any parameter above to inspect its fields.
          </p>
        </div>

        {/* Footer */}
        <div className="flex flex-wrap items-center justify-between gap-2 border-t border-slate-800 bg-slate-900/40 px-5 py-3">
          <div className="flex items-center gap-2">
            {isBuiltIn && onReset ? (
              <button
                type="button"
                onClick={onReset}
                className="inline-flex items-center gap-1.5 rounded-lg border border-slate-700 px-3 py-1.5 text-xs font-medium text-slate-300 transition hover:bg-slate-800 hover:text-amber-300"
              >
                <RotateCcw className="h-3.5 w-3.5" />
                Reset to Default
              </button>
            ) : !isBuiltIn && onDelete ? (
              <button
                type="button"
                onClick={onDelete}
                className="inline-flex items-center gap-1.5 rounded-lg border border-rose-500/30 px-3 py-1.5 text-xs font-medium text-rose-300 transition hover:bg-rose-950/50"
              >
                <Trash2 className="h-3.5 w-3.5" />
                Delete Filter
              </button>
            ) : null}
          </div>

          <div className="flex items-center gap-2">
            <button
              type="button"
              onClick={onClose}
              className="rounded-lg border border-slate-700 px-3 py-1.5 text-xs font-medium text-slate-300 transition hover:bg-slate-800 hover:text-slate-100"
            >
              Cancel
            </button>
            <button
              type="button"
              onClick={() => onApplyAndRun(code)}
              className="inline-flex items-center gap-1.5 rounded-lg bg-emerald-500 px-4 py-1.5 text-xs font-semibold text-slate-950 shadow-sm shadow-emerald-500/20 transition hover:bg-emerald-400"
            >
              <Play className="h-3.5 w-3.5" />
              {isEnabled ? 'Apply & Run' : 'Enable & Run'}
            </button>
          </div>
        </div>
      </div>
    </div>,
    document.body,
  );
}
