/**
 * Lightweight, zero-dependency JavaScript formatter and indentation utilities
 * for the Wingman Filter Code Editor modal.
 */

export const INDENT_UNIT = '  ';

interface LineDelimiterStats {
  leadingClosers: number;
  netDelta: number;
  inBlockCommentOut: boolean;
}

/**
 * Counts unmatched leading closing delimiters (`}`, `)`, `]`) and the net
 * nesting delta across a single line while ignoring strings, template literals,
 * line comments (`//`), and block comments (`/* ... *\/`).
 */
function analyzeLineDelimiters(
  trimmed: string,
  inBlockCommentIn: boolean,
): LineDelimiterStats {
  let inBlockComment = inBlockCommentIn;
  let inQuote: "'" | '"' | '`' | null = null;
  let escape = false;
  let leadingClosers = 0;
  let seenCodeToken = false;
  let delta = 0;

  for (let i = 0; i < trimmed.length; i++) {
    const ch = trimmed[i];
    const next = trimmed[i + 1];

    if (inBlockComment) {
      if (ch === '*' && next === '/') {
        inBlockComment = false;
        i += 1;
      }
      continue;
    }

    if (inQuote) {
      if (escape) {
        escape = false;
      } else if (ch === '\\') {
        escape = true;
      } else if (ch === inQuote) {
        inQuote = null;
      }
      continue;
    }

    if (ch === '/' && next === '/') {
      break;
    }
    if (ch === '/' && next === '*') {
      inBlockComment = true;
      i += 1;
      continue;
    }
    if (ch === "'" || ch === '"' || ch === '`') {
      seenCodeToken = true;
      inQuote = ch;
      continue;
    }
    if (ch === ' ' || ch === '\t') {
      continue;
    }

    if (ch === '}' || ch === ')' || ch === ']') {
      if (!seenCodeToken) {
        leadingClosers += 1;
      }
      delta -= 1;
    } else if (ch === '{' || ch === '(' || ch === '[') {
      seenCodeToken = true;
      delta += 1;
    } else {
      seenCodeToken = true;
    }
  }

  return {
    leadingClosers,
    netDelta: delta,
    inBlockCommentOut: inBlockComment,
  };
}

/**
 * Strips trailing inline `//` comments outside string literals so continuation
 * heuristics (`=`, `?`, `:`, `&&`, `||`, `=>`) inspect code only.
 */
function stripInlineComment(line: string): string {
  let inQuote: "'" | '"' | '`' | null = null;
  let escape = false;
  for (let i = 0; i < line.length; i++) {
    const ch = line[i];
    const next = line[i + 1];
    if (inQuote) {
      if (escape) escape = false;
      else if (ch === '\\') escape = true;
      else if (ch === inQuote) inQuote = null;
      continue;
    }
    if (ch === "'" || ch === '"' || ch === '`') {
      inQuote = ch;
      continue;
    }
    if (ch === '/' && next === '/') {
      return line.slice(0, i).trimEnd();
    }
  }
  return line.trimEnd();
}

/**
 * Formats user JavaScript filter bodies with clean 2-space indentation:
 * - Normalizes CRLF & tabs
 * - Re-indents blocks (`{}`, `()`, `[]`) and multi-line continuations (`=`, `&&`, `||`, `?`, `:`)
 * - Trims trailing whitespace and collapses consecutive blank lines to at most 1
 */
export function formatFilterJs(source: string): string {
  const rawLines = source.replace(/\r\n?/g, '\n').split('\n');
  const out: string[] = [];
  let depth = 0;
  let inBlockComment = false;
  let prevWasBlank = false;
  let continuationExtra = 0;

  for (const rawLine of rawLines) {
    const trimmed = rawLine.trim();
    if (trimmed.length === 0) {
      if (out.length > 0 && !prevWasBlank) {
        out.push('');
        prevWasBlank = true;
      }
      continuationExtra = 0;
      continue;
    }
    prevWasBlank = false;

    const stats = analyzeLineDelimiters(trimmed, inBlockComment);
    const isCaseLine = /^(case\b|default\s*:)/.test(trimmed);
    const effectiveDepth = Math.max(
      0,
      depth - stats.leadingClosers - (isCaseLine ? 1 : 0),
    );
    const startsContinuation = /^(\?|:|&&|\|\||\.)/.test(trimmed);
    const lineIndent =
      effectiveDepth +
      (startsContinuation || continuationExtra > 0 ? 1 : 0);

    out.push(`${INDENT_UNIT.repeat(lineIndent)}${trimmed}`);

    depth = Math.max(0, depth + stats.netDelta);
    inBlockComment = stats.inBlockCommentOut;

    const codeOnly = stripInlineComment(trimmed);
    const endsContinuation =
      !inBlockComment &&
      stats.netDelta === 0 &&
      /(?:=|\?|:|&&|\|\||=>)$/.test(codeOnly) &&
      !codeOnly.endsWith(';');
    continuationExtra = endsContinuation ? 1 : 0;
  }

  while (out.length > 0 && out[out.length - 1] === '') {
    out.pop();
  }
  return out.join('\n');
}

export interface TextEditResult {
  value: string;
  selectionStart: number;
  selectionEnd: number;
}

/**
 * Handles `Tab` in the code editor: inserts 2 spaces when collapsed, or indents
 * every line overlapping the active selection when multi-line.
 */
export function applyIndent(
  value: string,
  selectionStart: number,
  selectionEnd: number,
): TextEditResult {
  if (selectionStart === selectionEnd) {
    return {
      value: `${value.slice(0, selectionStart)}${INDENT_UNIT}${value.slice(selectionEnd)}`,
      selectionStart: selectionStart + INDENT_UNIT.length,
      selectionEnd: selectionStart + INDENT_UNIT.length,
    };
  }

  const lineStart = value.lastIndexOf('\n', selectionStart - 1) + 1;
  const effectiveEnd =
    selectionEnd > selectionStart && value[selectionEnd - 1] === '\n'
      ? selectionEnd - 1
      : selectionEnd;
  const lineEndIdx = value.indexOf('\n', effectiveEnd);
  const blockEnd = lineEndIdx === -1 ? value.length : lineEndIdx;

  const block = value.slice(lineStart, blockEnd);
  const lines = block.split('\n');
  const indented = lines.map((line) => `${INDENT_UNIT}${line}`).join('\n');

  return {
    value: `${value.slice(0, lineStart)}${indented}${value.slice(blockEnd)}`,
    selectionStart: selectionStart + INDENT_UNIT.length,
    selectionEnd: selectionEnd + INDENT_UNIT.length * lines.length,
  };
}

/**
 * Handles `Shift+Tab` in the code editor: removes up to 2 leading spaces (or 1 tab)
 * from the current line or every line overlapping the selection.
 */
export function applyOutdent(
  value: string,
  selectionStart: number,
  selectionEnd: number,
): TextEditResult {
  const lineStart = value.lastIndexOf('\n', selectionStart - 1) + 1;
  const effectiveEnd =
    selectionEnd > selectionStart && value[selectionEnd - 1] === '\n'
      ? selectionEnd - 1
      : selectionEnd;
  const lineEndIdx = value.indexOf('\n', effectiveEnd);
  const blockEnd = lineEndIdx === -1 ? value.length : lineEndIdx;

  const block = value.slice(lineStart, blockEnd);
  const lines = block.split('\n');
  let removedFirst = 0;
  let removedTotal = 0;

  const outdented = lines
    .map((line, idx) => {
      let remove = 0;
      if (line.startsWith(INDENT_UNIT)) remove = INDENT_UNIT.length;
      else if (line.startsWith('\t') || line.startsWith(' ')) remove = 1;
      if (idx === 0) removedFirst = remove;
      removedTotal += remove;
      return line.slice(remove);
    })
    .join('\n');

  const nextStart = Math.max(lineStart, selectionStart - removedFirst);
  const nextEnd = Math.max(nextStart, selectionEnd - removedTotal);

  return {
    value: `${value.slice(0, lineStart)}${outdented}${value.slice(blockEnd)}`,
    selectionStart: nextStart,
    selectionEnd: nextEnd,
  };
}

/**
 * Handles `Enter` in the code editor: preserves current line indentation, adds an
 * extra indent level after `{`, `(`, or `[`, and cleanly splits `{|}` pairs across lines.
 */
export function applyAutoIndentNewline(
  value: string,
  selectionStart: number,
  selectionEnd: number,
): TextEditResult {
  const lineStart = value.lastIndexOf('\n', selectionStart - 1) + 1;
  const lineBeforeCursor = value.slice(lineStart, selectionStart);
  const baseIndent = lineBeforeCursor.match(/^[\t ]*/)?.[0] ?? '';
  const codeBefore = stripInlineComment(lineBeforeCursor).trimEnd();
  const opensBlock = /[{([]$/.test(codeBefore);
  const nextChar = value[selectionEnd] ?? '';
  const closesImmediately =
    (codeBefore.endsWith('{') && nextChar === '}') ||
    (codeBefore.endsWith('(') && nextChar === ')') ||
    (codeBefore.endsWith('[') && nextChar === ']');

  if (opensBlock && closesImmediately) {
    const innerIndent = `${baseIndent}${INDENT_UNIT}`;
    const insert = `\n${innerIndent}\n${baseIndent}`;
    const caret = selectionStart + 1 + innerIndent.length;
    return {
      value: `${value.slice(0, selectionStart)}${insert}${value.slice(selectionEnd)}`,
      selectionStart: caret,
      selectionEnd: caret,
    };
  }

  const nextIndent = opensBlock ? `${baseIndent}${INDENT_UNIT}` : baseIndent;
  const insert = `\n${nextIndent}`;
  const caret = selectionStart + insert.length;
  return {
    value: `${value.slice(0, selectionStart)}${insert}${value.slice(selectionEnd)}`,
    selectionStart: caret,
    selectionEnd: caret,
  };
}
