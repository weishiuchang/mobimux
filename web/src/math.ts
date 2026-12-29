// LaTeX math for Markdown: linear-time inline and block delimiter parsing, lazy Temml loading
// with exponential-expansion protection, and native MathML hydration.

import type { MarkdownIt, StateBlock, StateInline, Token } from "markdown-it";

export interface TemmlLike {
  renderToString(expression: string, options?: Record<string, unknown>): string;
  __parse?(expression: string, options?: Record<string, unknown>): unknown;
}

/** Per-formula character cap so untrusted agent output cannot stall parsing or rendering. */
export const MAX_MATH_LEN = 4000;
const MAX_AST_NODES = 2000;
const MAX_MML_WEIGHT = 4000;

const TEMML_BASE_OPTS = {
  annotate: false,
  throwOnError: true,
  trust: false,
  strict: false,
  maxExpand: 200,
  maxSize: [20, 20] as [number, number],
};

interface PendingEntry {
  sanitize: (html: string) => string;
  disposeZoomBox?: (wrap: HTMLElement) => void;
}

let loaded: TemmlLike | null = null;
let loading: Promise<TemmlLike | null> | null = null;
/** Live roots waiting on a failed/in-flight Temml fetch, pruned when detached or hydrated. */
const pendingRoots = new Map<HTMLElement, PendingEntry>();

export function hasLoadedMath(): boolean {
  return loaded !== null;
}

export function loadMath(loader: () => Promise<TemmlLike> = defaultLoader): Promise<TemmlLike | null> {
  if (loaded) return Promise.resolve(loaded);
  if (loading) return loading;
  loading = loader().then(
    (engine) => {
      loaded = engine;
      flushPendingRoots(engine);
      return engine;
    },
    () => {
      // Allow a later message to retry after a transient offline/network miss, and prune any
      // detached roots once per failed attempt rather than scanning on every registration.
      loading = null;
      for (const r of [...pendingRoots.keys()]) {
        if (!r.isConnected) pendingRoots.delete(r);
      }
      return null;
    },
  );
  return loading;
}

async function defaultLoader(): Promise<TemmlLike> {
  const mod = await import("temml");
  return (mod.default ?? mod) as TemmlLike;
}

/** Guards against Temml builders that evaluate their body multiple times per nesting depth
 * (`\cancelto` 3x, `\llap`/`\mathllap` 2x), which would otherwise blow up exponentially even under
 * `maxExpand` and `MAX_MATH_LEN`. */
function astWeightSafe(tree: unknown): boolean {
  const stack: Array<{ value: unknown; mult: number }> = [{ value: tree, mult: 1 }];
  let nodes = 0;
  let weight = 0;
  while (stack.length > 0) {
    const item = stack.pop()!;
    const { value, mult } = item;
    if (!value || typeof value !== "object") continue;
    if (Array.isArray(value)) {
      for (let i = value.length - 1; i >= 0; i--) stack.push({ value: value[i], mult });
      continue;
    }
    nodes++;
    weight += mult;
    if (nodes > MAX_AST_NODES || weight > MAX_MML_WEIGHT) return false;
    const rec = value as Record<string, unknown>;
    const bodyMult =
      rec.type === "cancelto" ? 3 : rec.type === "lap" && rec.alignment === "llap" ? 2 : 1;
    for (const key of Object.keys(rec)) {
      if (key === "loc") continue;
      const child = rec[key];
      if (!child || typeof child !== "object") continue;
      const nextMult = key === "body" ? mult * bodyMult : mult;
      if (nextMult > MAX_MML_WEIGHT) return false;
      stack.push({ value: child, mult: nextMult });
    }
  }
  return true;
}

export function renderTex(engine: TemmlLike, tex: string, display: boolean): string | null {
  if (!tex || tex.length > MAX_MATH_LEN) return null;
  const opts = { ...TEMML_BASE_OPTS, displayMode: display };
  try {
    if (tex.includes("\\") && engine.__parse && !astWeightSafe(engine.__parse(tex, opts))) return null;
    return engine.renderToString(tex, opts);
  } catch {
    return null;
  }
}

function isEscaped(src: string, index: number): boolean {
  let backslashes = 0;
  for (let i = index - 1; i >= 0 && src.charCodeAt(i) === 92; i--) backslashes++;
  return backslashes % 2 === 1;
}

function findUnescapedInSlice(src: string, needle: string, start: number, end: number): number {
  let at = src.indexOf(needle, start);
  while (at >= 0 && at + needle.length <= end) {
    if (!isEscaped(src, at)) return at;
    // Step by 1, not needle.length, so `\$$` still finds an unescaped `$$` starting right after `\$`.
    at = src.indexOf(needle, at + 1);
  }
  return -1;
}

// ---- O(n) block math scanner ----

const FENCE_RE = /^(?:`{3,}|~{3,})/;

interface BlockIndex {
  fromLine: number;
  endLine: number;
  fromBMark: number;
  cumLen: Int32Array;
  nextBreak: Int32Array;
  closesDollar: number[];
  closesBracket: number[];
}

const blockIndices = new WeakMap<StateBlock, Map<string, BlockIndex>>();

function getBlockIndex(state: StateBlock, startLine: number, endLine: number): BlockIndex {
  let map = blockIndices.get(state);
  if (!map) {
    map = new Map();
    blockIndices.set(state, map);
  }
  // Key by nesting level and container state because markdown-it mutates bMarks/tShift in place
  // while tokenizing blockquotes and lists, then restores them.
  const key = `${state.level}:${state.parentType}:${state.blkIndent}:${endLine}`;
  const cached = map.get(key);
  if (cached && startLine >= cached.fromLine && state.bMarks[cached.fromLine] === cached.fromBMark) {
    return cached;
  }

  const len = endLine - startLine;
  const cumLen = new Int32Array(len + 1);
  const isBreak = new Uint8Array(len);
  const closesDollar: number[] = [];
  const closesBracket: number[] = [];

  for (let i = 0; i < len; i++) {
    const l = startLine + i;
    const pos = state.bMarks[l] + state.tShift[l];
    const max = state.eMarks[l];
    const text = state.src.slice(pos, max);
    cumLen[i + 1] = cumLen[i] + text.length + 1;
    const trimmed = text.trim();
    // LaTeX forbids blank lines in math mode; stopping at blank lines and code fences keeps an
    // unclosed delimiter from swallowing later paragraphs, tables, or code blocks.
    if (trimmed === "" || FENCE_RE.test(trimmed)) {
      isBreak[i] = 1;
      continue;
    }
    const dIdx = findUnescapedInSlice(text, "$$", 0, text.length);
    if (dIdx >= 0 && text.slice(dIdx + 2).trim() === "") closesDollar.push(l);
    const bIdx = findUnescapedInSlice(text, "\\]", 0, text.length);
    if (bIdx >= 0 && text.slice(bIdx + 2).trim() === "") closesBracket.push(l);
  }

  const nextBreak = new Int32Array(len + 1);
  nextBreak[len] = endLine;
  for (let i = len - 1; i >= 0; i--) {
    nextBreak[i] = isBreak[i] ? startLine + i : nextBreak[i + 1];
  }

  const index: BlockIndex = {
    fromLine: startLine,
    endLine,
    fromBMark: state.bMarks[startLine],
    cumLen,
    nextBreak,
    closesDollar,
    closesBracket,
  };
  map.set(key, index);
  return index;
}

function firstAfter(sorted: number[], minExclusive: number): number {
  let lo = 0;
  let hi = sorted.length;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    if (sorted[mid] <= minExclusive) lo = mid + 1;
    else hi = mid;
  }
  return lo < sorted.length ? sorted[lo] : -1;
}

function mathBlock(state: StateBlock, startLine: number, endLine: number, silent: boolean): boolean {
  if (state.sCount[startLine] - state.blkIndent >= 4) return false;
  const pos = state.bMarks[startLine] + state.tShift[startLine];
  const max = state.eMarks[startLine];
  const first = state.src.slice(pos, max);
  const open = first.startsWith("$$") ? "$$" : first.startsWith("\\[") ? "\\[" : "";
  if (!open) return false;
  const close = open === "$$" ? "$$" : "\\]";

  const sameLineClose = findUnescapedInSlice(first, close, open.length, first.length);
  if (sameLineClose >= 0) {
    if (sameLineClose - open.length > MAX_MATH_LEN) return false;
    if (first.slice(sameLineClose + close.length).trim() !== "") return false;
    const tex = first.slice(open.length, sameLineClose).trim();
    if (!tex) return false;
    if (silent) return true;
    const token = state.push("math_block", "math", 0);
    token.block = true;
    token.content = tex;
    token.markup = open;
    token.map = [startLine, startLine + 1];
    token.meta = { raw: first.trim() };
    state.line = startLine + 1;
    return true;
  }

  if (startLine + 1 >= endLine) return false;
  const idx = getBlockIndex(state, startLine, endLine);
  const closes = open === "$$" ? idx.closesDollar : idx.closesBracket;
  const closeLine = firstAfter(closes, startLine);
  if (closeLine < 0 || closeLine >= endLine) return false;
  const relStart = startLine - idx.fromLine;
  const relClose = closeLine - idx.fromLine;
  if (closeLine >= idx.nextBreak[relStart + 1]) return false;
  if (idx.cumLen[relClose + 1] - idx.cumLen[relStart] > MAX_MATH_LEN + 16) return false;

  const lines: string[] | null = silent ? null : [first.slice(open.length)];
  let totalLen = first.length - open.length;
  let nonEmpty = first.slice(open.length).trim().length > 0;
  for (let l = startLine + 1; l <= closeLine; l++) {
    if (state.sCount[l] < state.blkIndent) return false;
    const lPos = state.bMarks[l] + state.tShift[l];
    const lMax = state.eMarks[l];
    const text = state.src.slice(lPos, lMax);
    let piece = text;
    if (l === closeLine) {
      const cIdx = findUnescapedInSlice(text, close, 0, text.length);
      if (cIdx < 0 || text.slice(cIdx + close.length).trim() !== "") return false;
      piece = text.slice(0, cIdx);
    }
    totalLen += piece.length + 1;
    if (totalLen > MAX_MATH_LEN + 16) return false;
    if (!nonEmpty && piece.trim().length > 0) nonEmpty = true;
    lines?.push(piece);
  }
  if (!nonEmpty) return false;
  if (silent) return true;

  const joined = lines!.join("\n");
  const tex = joined.trim();
  if (!tex || tex.length > MAX_MATH_LEN) return false;

  const token = state.push("math_block", "math", 0);
  token.block = true;
  token.content = tex;
  token.markup = open;
  token.map = [startLine, closeLine + 1];
  token.meta = { raw: `${open}${joined}${close}` };
  state.line = closeLine + 1;
  return true;
}

// ---- O(n) inline math scanner ----

interface InlineScanCache {
  from: number;
  /** Index of the first unescaped delimiter on the line at or after `from`, or -1 on miss. */
  hit: number;
  /** End of line (index of `\n` or `posMax`) when `hit === -1`. */
  until: number;
}

const inlineScans = new WeakMap<StateInline, Map<string, InlineScanCache>>();

/** Finds the first unescaped `needle` on the current line at or after `start`, caching the scan
 * range per inline parse so repeated unclosed/invalid delimiters stay O(n) overall. */
function findCloseOnLine(state: StateInline, needle: string, start: number): number {
  let map = inlineScans.get(state);
  if (!map) {
    map = new Map();
    inlineScans.set(state, map);
  }
  const prev = map.get(needle);
  if (prev && start >= prev.from) {
    if (prev.hit >= start) return prev.hit;
    if (prev.hit < 0 && start < prev.until) return -1;
  }

  const src = state.src;
  const max = state.posMax;
  const c0 = needle.charCodeAt(0);
  const c1 = needle.length > 1 ? needle.charCodeAt(1) : -1;
  const lastStart = max - needle.length;
  let i = start;
  for (; i < max; i++) {
    const code = src.charCodeAt(i);
    if (code === 10) {
      map.set(needle, { from: start, hit: -1, until: i });
      return -1;
    }
    if (code === c0 && i <= lastStart && (c1 < 0 || src.charCodeAt(i + 1) === c1) && !isEscaped(src, i)) {
      map.set(needle, { from: start, hit: i, until: i });
      return i;
    }
  }
  map.set(needle, { from: start, hit: -1, until: max });
  return -1;
}

function mathInline(state: StateInline, silent: boolean): boolean {
  const src = state.src;
  const pos = state.pos;
  const max = state.posMax;
  const ch = src.charCodeAt(pos);
  if (ch !== 36 && ch !== 92) return false; // '$' or '\\'

  if (ch === 36) {
    if (pos + 1 < max && src.charCodeAt(pos + 1) === 36) {
      const closeIdx = findCloseOnLine(state, "$$", pos + 2);
      if (closeIdx < 0 || closeIdx - (pos + 2) > MAX_MATH_LEN) return false;
      const body = src.slice(pos + 2, closeIdx);
      const tex = body.trim();
      if (!tex || body.includes("`")) return false;
      if (!silent) {
        const token = state.push("math_inline_display", "math", 0);
        token.content = tex;
        token.markup = "$$";
        token.meta = { raw: src.slice(pos, closeIdx + 2) };
      }
      state.pos = closeIdx + 2;
      return true;
    }

    // Strict boundaries avoid turning currency (`$5-$10`), shell variables (`$PATH:$HOME`,
    // `${A}/${B}`), code spans, or identifiers (`Outer$Inner$Leaf`) into math.
    if (pos > 0 && /[A-Za-z0-9$]/.test(src[pos - 1])) return false;
    if (pos + 1 >= max || /[\s$]/.test(src[pos + 1])) return false;
    const closeIdx = findCloseOnLine(state, "$", pos + 1);
    if (closeIdx < 0 || closeIdx - (pos + 1) > MAX_MATH_LEN) return false;
    const body = src.slice(pos + 1, closeIdx);
    if (!body || /\s$/.test(body) || body.includes("`")) return false;
    if (closeIdx + 1 < max && /[A-Za-z0-9${]/.test(src[closeIdx + 1])) return false;

    if (!silent) {
      const token = state.push("math_inline", "math", 0);
      token.content = body;
      token.markup = "$";
      token.meta = { raw: src.slice(pos, closeIdx + 1) };
    }
    state.pos = closeIdx + 1;
    return true;
  }

  if (pos + 1 >= max) return false;
  const next = src.charCodeAt(pos + 1);
  if (next !== 40 && next !== 91) return false; // '(' or '['
  const close = next === 40 ? "\\)" : "\\]";
  const closeIdx = findCloseOnLine(state, close, pos + 2);
  if (closeIdx < 0 || closeIdx - (pos + 2) > MAX_MATH_LEN) return false;
  const tex = src.slice(pos + 2, closeIdx).trim();
  if (!tex) return false;

  if (!silent) {
    const token = state.push(next === 40 ? "math_inline" : "math_inline_display", "math", 0);
    token.content = tex;
    token.markup = src.slice(pos, pos + 2);
    token.meta = { raw: src.slice(pos, closeIdx + 2) };
  }
  state.pos = closeIdx + 2;
  return true;
}

export function createMathPlugin(getEngine: () => TemmlLike | null): (md: MarkdownIt) => void {
  return (md: MarkdownIt) => {
    md.block.ruler.after("fence", "math_block", mathBlock, {
      alt: ["paragraph", "reference", "blockquote", "list"],
    });
    // Placed before `escape` so `\(` / `\[` are seen before escaping, while still after `linkify`
    // so URLs containing `$` stay intact; `backticks` still wins at `` ` `` before reaching `$`.
    md.inline.ruler.before("escape", "math_inline", mathInline);

    const esc = (s: string) => md.utils.escapeHtml(s);

    const render = (tex: string, display: boolean, raw: string, kind: "inline" | "inline-display" | "block"): string => {
      if (tex.length > MAX_MATH_LEN) return kind === "block" ? `<p>${esc(raw)}</p>\n` : esc(raw);
      const engine = getEngine();
      if (engine) {
        const html = renderTex(engine, tex, display);
        if (!html) return kind === "block" ? `<p>${esc(raw)}</p>\n` : esc(raw);
        if (kind === "block") return `<div class="math-block" data-math-tex="${esc(tex)}">${html}</div>\n`;
        if (kind === "inline-display") return `<span class="math-display">${html}</span>`;
        return html;
      }
      const attrs = `data-math-display="${display ? "1" : "0"}" data-math-tex="${esc(tex)}"`;
      if (kind === "block") return `<div class="math-block math-pending" ${attrs}>${esc(raw)}</div>\n`;
      if (kind === "inline-display") return `<span class="math-display math-pending" ${attrs}>${esc(raw)}</span>`;
      return `<span class="math-pending" ${attrs}>${esc(raw)}</span>`;
    };

    md.renderer.rules.math_inline = (tokens: Token[], idx: number) => {
      const t = tokens[idx];
      const raw = (t.meta as { raw?: string } | undefined)?.raw ?? `$${t.content}$`;
      return render(t.content, false, raw, "inline");
    };
    md.renderer.rules.math_inline_display = (tokens: Token[], idx: number) => {
      const t = tokens[idx];
      const raw = (t.meta as { raw?: string } | undefined)?.raw ?? `$$${t.content}$$`;
      return render(t.content, true, raw, "inline-display");
    };
    md.renderer.rules.math_block = (tokens: Token[], idx: number) => {
      const t = tokens[idx];
      const raw = (t.meta as { raw?: string } | undefined)?.raw ?? `$$\n${t.content}\n$$`;
      return render(t.content, true, raw, "block");
    };
  };
}

export const mathPlugin = createMathPlugin(() => loaded);

function applyHydration(root: HTMLElement, engine: TemmlLike, entry: PendingEntry) {
  if (!root.isConnected) return;
  const targets = root.classList?.contains("math-pending")
    ? [root]
    : [...root.querySelectorAll<HTMLElement>(".math-pending")];
  for (const el of targets) {
    const tex = el.dataset.mathTex ?? "";
    const display = el.dataset.mathDisplay === "1";
    const raw = el.textContent ?? "";
    const html = renderTex(engine, tex, display);
    if (html) {
      const clean = entry.sanitize(html);
      if (el.classList.contains("math-block") || el.classList.contains("math-display")) {
        el.classList.remove("math-pending");
        if (!el.classList.contains("math-block")) delete el.dataset.mathTex;
        delete el.dataset.mathDisplay;
        el.innerHTML = clean;
      } else {
        const tpl = document.createElement("template");
        tpl.innerHTML = clean;
        el.replaceWith(tpl.content);
      }
    } else if (el.classList.contains("math-block")) {
      const p = document.createElement("p");
      p.textContent = raw;
      const box = el.parentElement;
      const wrap = box?.classList.contains("zbox") && box.parentElement?.classList.contains("zwrap") ? box.parentElement : null;
      if (wrap) entry.disposeZoomBox?.(wrap);
      (wrap ?? el).replaceWith(p);
    } else {
      el.replaceWith(document.createTextNode(raw));
    }
  }
}

function flushPendingRoots(engine: TemmlLike) {
  for (const [root, entry] of [...pendingRoots]) {
    pendingRoots.delete(root);
    applyHydration(root, engine, entry);
  }
}

/** Replaces pending math placeholders in `root` once Temml finishes loading. Keeps still-connected
 * roots registered if loading fails transiently so a later retry hydrates them too. */
export async function hydrateMath(
  root: HTMLElement,
  sanitize: (html: string) => string,
  disposeZoomBox?: (wrap: HTMLElement) => void,
  loader?: () => Promise<TemmlLike>,
): Promise<void> {
  const entry: PendingEntry = { sanitize, disposeZoomBox };
  pendingRoots.set(root, entry);
  const engine = await loadMath(loader);
  if (!engine) return;
  if (pendingRoots.delete(root)) applyHydration(root, engine, entry);
}

/** Test helper to reset module-level loader state between isolated unit tests. */
export function resetMathLoaderForTest() {
  loaded = null;
  loading = null;
  pendingRoots.clear();
}
