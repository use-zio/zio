// Shared CodeMirror 6 editor for the four zio editing surfaces (hero/studio
// REPL, bottom dock REPL, doc code blocks, doc execution panel). One factory,
// one theme: colors all come from the global zt-* design tokens via
// editor.css, so html[data-theme] switches propagate without any JS
// re-render. Completion data is fetched lazily from /data/symbols.json
// (build-time exported root symbols) and merged with the static keyword set
// from doc-rich.js — the wasm bundle may lag behind, so every field tolerates
// null (doc → "（暂无文档）", params/rest → no signature detail).


import { EditorState, type Extension } from '@codemirror/state';
import { EditorView, drawSelection, keymap, placeholder } from '@codemirror/view';
import {
  defaultKeymap,
  history,
  historyKeymap,
  indentLess,
  indentMore,
  insertNewlineAndIndent,
} from '@codemirror/commands';
import {
  HighlightStyle,
  StreamLanguage,
  bracketMatching,
  indentUnit,
  syntaxHighlighting,
} from '@codemirror/language';
import {
  autocompletion,
  closeBrackets,
  closeBracketsKeymap,
  completionKeymap,
  completionStatus,
  type Completion,
  type CompletionContext,
  type CompletionResult,
} from '@codemirror/autocomplete';
import { clojure } from '@codemirror/legacy-modes/mode/clojure';
import { tags as t } from '@lezer/highlight';

/** One root symbol exported from the engine at build time (symbols.json). */
interface ZioSymbol {
  name: string;
  kind: string; // native | function | special-form | macro
  doc: string | null;
  params: string[] | null;
  rest: string | null;
  module: string | null;
}

export interface ZioEditorOptions {
  value?: string;
  placeholder?: string;
  /** contenteditable a11y label (CM exposes it on .cm-content). */
  ariaLabel?: string;
  lineWrapping?: boolean;
  /** Single-line-ish dock editor: 1..6 rows unless min/maxRows override. */
  compact?: boolean;
  /** Visible-row budget → CSS vars consumed by editor.css. */
  minRows?: number;
  maxRows?: number;
  /**
   * Enter (and Ctrl / ⌘ + Enter) submits, Shift+Enter inserts a newline.
   * While the completion popup is active, Enter accepts the completion
   * instead of submitting.
   */
  onEnter?: () => void;
  /**
   * Ctrl / ⌘ + Enter only (plain Enter keeps inserting newlines). Used by
   * multi-line doc block editors; takes effect only when onEnter is unset.
   */
  onCtrlEnter?: () => void;
  /**
   * REPL history, owned by the caller (e.g. sessionStorage). Up/Down
   * navigate history only while the cursor sits on the first/last line and
   * the completion popup is closed. pushHistory is called by the editor
   * right before onEnter fires.
   */
  history?: {
    getHistory(): string[];
    pushHistory?(entry: string): void;
  };
}

export interface ZioEditorHandle {
  view: EditorView;
  getValue(): string;
  setValue(value: string): void;
  focus(): void;
  destroy(): void;
}

/* ── Completion data ─────────────────────────────────────────────────── */

// Mirrors the KEYWORDS set in scripts/doc-rich.js (not exported there — this
// module must stay loadable on pages that never load doc-rich.js). Symbols
// from symbols.json take precedence; keywords only fill the gaps. ADR-096
// retires defn/lambda: defun/fn are the definitions, call the call entry.
const KEYWORDS = new Set([
  'def', 'defun', 'defmacro', 'defstruct', 'defprotocol', 'defentity',
  'defclass', 'defgeneric', 'defmethod', 'defpackage', 'defmulti',
  'fn', 'let', 'let*', 'loop', 'recur', 'if', 'cond', 'do', 'try',
  'quote', 'quasiquote', 'unquote', 'unquote-splicing', 'set!',
  'module', 'require', 'export', 'reexport', 'flet', 'labels',
  'call', 'get', 'apply', 'and', 'or', 'not', 'else',
  'nil', 'true', 'false',
]);

const NO_DOC = '（暂无文档）';
const KEYWORD_DOC = 'Zio 核心特殊形式或宏（静态关键词表）。';

type ZioCompletion = Completion & { zioDoc: string | null };

const WORD_RE = /[A-Za-z0-9\-?!*<>=/.+_~^&@:]+/; // Lisp-ish word characters
const WORD_FULL_RE = /^[A-Za-z0-9\-?!*<>=/.+_~^&@:]+$/;

let symbolsPromise: Promise<ZioSymbol[]> | null = null;
let cachedItems: readonly ZioCompletion[] | null = null;

function fetchSymbols(): Promise<ZioSymbol[]> {
  if (symbolsPromise) return symbolsPromise;
  const base = document.querySelector('meta[name="zt-base"]')?.getAttribute('content')?.replace(/\/$/, '') ?? '';
  symbolsPromise = fetch(`${base}/data/symbols.json`)
    .then((res) => (res.ok ? res.json() : []))
    .then((data: unknown) => (Array.isArray(data) ? (data as ZioSymbol[]) : []))
    .catch(() => []); // fail-soft: completion stays keyword-only
  return symbolsPromise;
}

function kindToType(kind: string | undefined): string {
  if (kind === 'native' || kind === 'function') return 'function';
  if (kind === 'macro' || kind === 'special-form') return 'keyword';
  return 'variable';
}

// "params 有值时 (name a b & rest)" — otherwise no detail (kind shows as the
// completion icon type instead).
function signatureOf(sym: ZioSymbol): string | undefined {
  if (!sym.params || sym.params.length === 0) return undefined;
  const parts = [...sym.params.map(String)];
  if (sym.rest) parts.push('&', String(sym.rest));
  return `(${sym.name} ${parts.join(' ')})`.replace(/\s+/, ' ');
}

async function completionItems(): Promise<readonly ZioCompletion[]> {
  if (cachedItems) return cachedItems;
  const symbols = await fetchSymbols();
  const items: ZioCompletion[] = [];
  const seen = new Set<string>();
  for (const sym of Array.isArray(symbols) ? symbols : []) {
    if (!sym || typeof sym.name !== 'string' || !sym.name) continue;
    seen.add(sym.name);
    const doc = typeof sym.doc === 'string' && sym.doc.trim() ? sym.doc : null;
    items.push({
      label: sym.name,
      type: kindToType(sym.kind),
      detail: signatureOf(sym),
      info: doc ?? NO_DOC, // CM renders string info via document.createTextNode
      zioDoc: doc,
    });
  }
  for (const kw of KEYWORDS) {
    if (seen.has(kw)) continue;
    items.push({ label: kw, type: 'keyword', info: KEYWORD_DOC, zioDoc: null });
  }
  items.sort((a, b) => a.label.localeCompare(b.label));
  cachedItems = items;
  return items;
}

async function zioCompletionSource(context: CompletionContext): Promise<CompletionResult | null> {
  const word = context.matchBefore(WORD_RE);
  // Empty word (e.g. right after `(` or `#`) → no popup at all.
  if (!word || word.from === word.to) return null;
  const items = await completionItems();
  if (!items.length) return null;
  const typed = word.text.toLowerCase();
  const starts: ZioCompletion[] = [];
  const includes: ZioCompletion[] = [];
  for (const item of items) {
    const label = item.label.toLowerCase();
    if (label.startsWith(typed)) starts.push(item);
    else if (label.includes(typed)) includes.push(item);
  }
  const options = [...starts, ...includes].slice(0, 120);
  if (!options.length) return null;
  return { from: word.from, options, validFor: WORD_FULL_RE };
}

/* ── Syntax highlighting (colors resolve from theme tokens at paint time) ── */

const zioHighlight = HighlightStyle.define([
  { tag: [t.comment], color: 'var(--syn-comment)' },
  { tag: [t.string, t.special(t.string)], color: 'var(--syn-string)' },
  { tag: [t.number], color: 'var(--syn-number)' },
  { tag: [t.keyword], color: 'var(--syn-keyword)' },
  { tag: [t.atom, t.bool, t.null], color: 'var(--syn-kwtoken)' },
  // StreamLanguage maps clojure's "builtin" (operator position) to
  // standard(variableName); paint it like a call head.
  { tag: [t.standard(t.variableName), t.macroName], color: 'var(--syn-macro)' },
]);

/* ── Keymap: submit / newline / history ──────────────────────────────── */

interface HistoryPos {
  get(): number;
  set(value: number): void;
}

function buildKeymap(opts: ZioEditorOptions, historyPos: HistoryPos) {
  const submit = (view: EditorView): boolean => {
    // The editor offers the caller's pushHistory hook the raw document right
    // before onEnter fires. Callers that need exactly-once semantics (e.g. a
    // submit button that shares this path) dedupe in their implementation.
    if (opts.history?.pushHistory) opts.history.pushHistory(view.state.doc.toString());
    historyPos.set(-1);
    opts.onEnter?.();
    return true;
  };
  const historyMove = (view: EditorView, forward: boolean): boolean => {
    const hist = opts.history;
    if (!hist || completionStatus(view.state) === 'active') return false;
    const selection = view.state.selection.main;
    if (!selection.empty) return false;
    const line = view.state.doc.lineAt(selection.head);
    // Only intercept at the very first (Up) / last (Down) line — otherwise
    // the arrow keys keep their default cursor-movement meaning.
    if (forward ? line.number !== view.state.doc.lines : line.number !== 1) return false;
    const entries = hist.getHistory();
    if (!entries.length) return false;
    let pos = historyPos.get();
    if (!forward) {
      pos = pos < 0 ? entries.length - 1 : Math.max(0, pos - 1);
    } else {
      if (pos < 0) return false;
      pos += 1;
      if (pos >= entries.length) { // past the newest entry → back to the prompt
        historyPos.set(-1);
        replaceDoc(view, '');
        return true;
      }
    }
    historyPos.set(pos);
    replaceDoc(view, entries[pos] ?? '');
    return true;
  };

  const modEnterRun = (view: EditorView): boolean => {
    if (completionStatus(view.state) === 'active') return false;
    const handler = opts.onEnter ?? opts.onCtrlEnter;
    if (!handler) return false;
    if (opts.onEnter) return submit(view);
    historyPos.set(-1);
    handler();
    return true;
  };
  const bindings = [
    {
      key: 'Enter',
      run: (view: EditorView): boolean => {
        if (completionStatus(view.state) === 'active') return false; // accept completion
        if (opts.onEnter) return submit(view);
        return insertNewlineAndIndent(view);
      },
      // Shift+Enter always inserts a newline, even when Enter submits.
      shift: insertNewlineAndIndent,
    },
    { key: 'ArrowUp', run: (view: EditorView) => historyMove(view, false) },
    { key: 'ArrowDown', run: (view: EditorView) => historyMove(view, true) },
    { key: 'Tab', run: indentMore, shift: indentLess },
    { key: 'Mod-Enter', run: modEnterRun },
    // 旧 textarea 行为是 Ctrl 或 ⌘ 都能提交;Mod-Enter 在 mac 上只认 ⌘,
    // 这里补一条 Ctrl-Enter 让两个修饰键在所有平台都可用。
    { key: 'Ctrl-Enter', run: modEnterRun },
  ];
  return keymap.of([
    ...bindings,
    ...closeBracketsKeymap,
    ...completionKeymap,
    ...defaultKeymap,
    ...historyKeymap,
  ]);
}

function replaceDoc(view: EditorView, value: string) {
  view.dispatch({
    changes: { from: 0, to: view.state.doc.length, insert: value },
    selection: { anchor: value.length },
    scrollIntoView: true,
  });
}

/* ── Factory ─────────────────────────────────────────────────────────── */

export function createZioEditor(host: HTMLElement, opts: ZioEditorOptions = {}): ZioEditorHandle {
  host.classList.add('zio-editor');
  if (opts.compact) host.classList.add('zio-editor-compact');
  if (opts.minRows != null) host.style.setProperty('--zio-editor-min-rows', String(opts.minRows));
  if (opts.maxRows != null) host.style.setProperty('--zio-editor-max-rows', String(opts.maxRows));

  // -1 = at the live prompt, not browsing history. Reset when a submit path
  // runs or the value is cleared, so a button-click submit also re-anchors
  // Up/Down browsing at the newest entry.
  let historyPos = -1;
  const extensions: Extension[] = [
    history(),
    StreamLanguage.define(clojure), // zio shares the clojure lang alias
    drawSelection(),
    bracketMatching(),
    closeBrackets(), // ( ) [ ] { } " auto-close
    autocompletion({
      override: [zioCompletionSource],
      activateOnTyping: true,
      icons: true,
    }),
    syntaxHighlighting(zioHighlight),
    indentUnit.of('  '), // parity with the old two-space textarea indent
    buildKeymap(opts, { get: () => historyPos, set: (v) => { historyPos = v; } }),
    placeholder(opts.placeholder ?? ''),
    EditorView.contentAttributes.of({
      'aria-label': opts.ariaLabel ?? 'Zio 源码',
      spellcheck: 'false',
      autocorrect: 'off',
      autocapitalize: 'off',
    }),
  ];
  if (opts.lineWrapping) extensions.push(EditorView.lineWrapping);

  const view = new EditorView({
    state: EditorState.create({ doc: opts.value ?? '', extensions }),
    parent: host,
  });

  return {
    view,
    getValue: () => view.state.doc.toString(),
    setValue: (value: string) => {
      replaceDoc(view, value);
      if (value === '') historyPos = -1;
    },
    focus: () => view.focus(),
    destroy: () => view.destroy(),
  };
}
