// Weaves live speech-recognition updates into a user-editable composer without overwriting manual
// edits made inline while dictation is running.

import type { SpeechSegment } from "./speech.js";

export interface DictationPatch {
  value: string;
  /** Replacement text for `[start, oldEnd)` so callers can update the textarea in place. */
  insert: string;
  /** Replaced range `[start, oldEnd)` → `[start, newEnd)` in the composer, for keeping the caret intact. */
  start: number;
  oldEnd: number;
  newEnd: number;
  /** True when newly finalized speech committed on this update. */
  committed: boolean;
}

const WORD_CHAR = /[\p{L}\p{N}]/u;
const NON_SPACE_SCRIPT = /\p{Script=Han}|\p{Script=Hiragana}|\p{Script=Katakana}/u;
const ATTACH_LEFT = /^[,.;:!?)\]\}、。，．！？：；）」』】》〉]/;
const REPEAT_PUNCT = /^[.,?!。，？！]/;
const MAX_ALIGN_NORM = 400;

/** Maps a caret or selection endpoint across a replacement `[start, oldEnd)` → `[start, newEnd)`. */
export function shiftCaret(pos: number, start: number, oldEnd: number, newEnd: number): number {
  if (pos < start) return pos;
  if (pos === start) return oldEnd === start ? newEnd : pos;
  if (pos >= oldEnd) return pos + (newEnd - oldEnd);
  return newEnd;
}

function endsWithNonSpaceScript(text: string): boolean {
  if (!text) return false;
  const last = Array.from(text).at(-1);
  return Boolean(last && NON_SPACE_SCRIPT.test(last));
}

function startsWithNonSpaceScript(text: string): boolean {
  if (!text) return false;
  const first = String.fromCodePoint(text.codePointAt(0)!);
  return NON_SPACE_SCRIPT.test(first);
}

/** Whether inserting `right` immediately after `left` needs an inter-word space. */
function needsSpace(left: string, right: string): boolean {
  if (!left || !right) return false;
  if (/\s$/.test(left) || /^\s/.test(right)) return false;
  if (ATTACH_LEFT.test(right)) return false;
  if (endsWithNonSpaceScript(left) || startsWithNonSpaceScript(right)) return false;
  return true;
}

/** Joins recognition segments cleanly whether or not the browser inserts inter-segment spaces. */
function joinSegments(segments: readonly SpeechSegment[]): string {
  let out = "";
  for (const seg of segments) {
    const piece = seg.text.trimStart();
    if (!piece) continue;
    if (!out) out = piece;
    else out += needsSpace(out, piece) ? ` ${piece}` : piece;
  }
  return out;
}

/** Formats `spoken` for insertion between `before` and `after` without doubling spaces or punctuation. */
function formatInsert(before: string, spoken: string, after: string): string {
  let body = spoken.trimStart();
  if (!body) return "";
  const prevTrimmed = before.trimEnd();
  if (prevTrimmed && REPEAT_PUNCT.test(body) && prevTrimmed.endsWith(body[0])) {
    body = body.slice(1).trimStart();
    if (!body) return "";
  }
  const lead = needsSpace(before, body) ? " " : "";
  const trail = needsSpace(body, after) ? " " : "";
  return `${lead}${body}${trail}`;
}

function normalizedChars(text: string): string[] {
  const out: string[] = [];
  for (const ch of text) {
    if (WORD_CHAR.test(ch)) out.push(ch.toLowerCase());
  }
  return out;
}

/** Returns the index in `current` right after matching all alphanumeric chars of `want` at a word
 * boundary, or -1 if `want` is not a normalized prefix of `current`. */
function normPrefixCut(want: readonly string[], current: string): number {
  if (!want.length) return 0;
  let matched = 0;
  let i = 0;
  while (i < current.length && matched < want.length) {
    const ch = String.fromCodePoint(current.codePointAt(i)!);
    i += ch.length;
    if (!WORD_CHAR.test(ch)) continue;
    if (ch.toLowerCase() !== want[matched]) return -1;
    matched++;
  }
  if (matched < want.length) return -1;
  if (i < current.length) {
    const next = String.fromCodePoint(current.codePointAt(i)!);
    if (WORD_CHAR.test(next) && !NON_SPACE_SCRIPT.test(next)) return -1;
  }
  return i;
}

/** Finds the word-boundary prefix of `current` with minimum Levenshtein edit distance to `want`,
 * so revised, merged, or split words inside a frozen utterance never drop newly appended words. */
function alignFrozenCut(want: readonly string[], current: string): number {
  const m = want.length;
  const maxGot = m * 2 + 24;
  const got: string[] = [];
  const boundaries: Array<{ gotLen: number; cut: number }> = [];
  let i = 0;
  while (i < current.length && got.length < maxGot) {
    const ch = String.fromCodePoint(current.codePointAt(i)!);
    i += ch.length;
    if (!WORD_CHAR.test(ch)) continue;
    got.push(ch.toLowerCase());
    if (i >= current.length) {
      boundaries.push({ gotLen: got.length, cut: i });
    } else {
      const next = String.fromCodePoint(current.codePointAt(i)!);
      if (!WORD_CHAR.test(next) || NON_SPACE_SCRIPT.test(ch) || NON_SPACE_SCRIPT.test(next)) {
        boundaries.push({ gotLen: got.length, cut: i });
      }
    }
  }
  if (!boundaries.length) return current.length;

  let prev = new Uint16Array(m + 1);
  let curr = new Uint16Array(m + 1);
  for (let k = 0; k <= m; k++) prev[k] = k;

  let bestDist = Infinity;
  let bestCut = current.length;
  let bIdx = 0;

  for (let j = 1; j <= got.length; j++) {
    curr[0] = j;
    const gch = got[j - 1];
    for (let k = 1; k <= m; k++) {
      const sub = prev[k - 1] + (want[k - 1] === gch ? 0 : 1);
      const del = curr[k - 1] + 1;
      const ins = prev[k] + 1;
      curr[k] = sub < del ? (sub < ins ? sub : ins) : del < ins ? del : ins;
    }
    const tmp = prev;
    prev = curr;
    curr = tmp;
    while (bIdx < boundaries.length && boundaries[bIdx].gotLen === j) {
      if (prev[m] < bestDist) {
        bestDist = prev[m];
        bestCut = boundaries[bIdx].cut;
      }
      bIdx++;
    }
  }
  return bestCut;
}

/** Returns only the portion of `current` that extends past `frozen`, so re-emitting, capitalizing,
 * punctuating, or spelling-revising an already-edited interim utterance never reverts user edits. */
function remainderAfterFrozen(frozen: string, current: string): string {
  const f = frozen.trim();
  const c = current.trim();
  if (!f) return c;
  if (!c) return "";
  const want = normalizedChars(f);
  if (!want.length) return c;

  const exactCut = normPrefixCut(want, c);
  if (exactCut >= 0) {
    const tail = c.slice(exactCut).trimStart();
    // Drop punctuation-only finalization (e.g. a trailing period) on an utterance the user edited.
    return WORD_CHAR.test(tail) ? tail : "";
  }
  if (want.length <= MAX_ALIGN_NORM) {
    const cut = alignFrozenCut(want, c);
    const tail = c.slice(cut).trimStart();
    return WORD_CHAR.test(tail) ? tail : "";
  }
  const frozenWords = f.split(/\s+/).length;
  let seen = 0;
  for (const m of c.matchAll(/\S+/g)) {
    if (seen === frozenWords) return c.slice(m.index).trimStart();
    seen++;
  }
  return "";
}

/** Tracks one live dictation session against the composer's text: finalized segments commit once
 * and are never rewritten, edits outside the live interim span shift it cleanly, and edits inside
 * the live interim span freeze what was already spoken so only newly spoken words append after it. */
export class DictationSession {
  private doc: string;
  private anchor: number;
  private liveEnd: number;
  private committedCount = 0;
  private frozenInterim = "";
  private lastInterim = "";

  constructor(initial: string) {
    this.doc = initial;
    this.anchor = initial.length;
    this.liveEnd = initial.length;
  }

  private applyEditRange(next: string, editStart: number, prevEditEnd: number, nextEditEnd: number): void {
    const delta = nextEditEnd - prevEditEnd;
    if (prevEditEnd <= this.anchor) {
      this.anchor += delta;
      this.liveEnd += delta;
    } else if (editStart < this.liveEnd) {
      // User edited inside the live interim span: freeze the recognizer's interim text so future
      // revisions or finalization of those words never overwrite the manual change.
      if (this.lastInterim) this.frozenInterim = this.lastInterim;
      const end = Math.max(nextEditEnd, Math.min(next.length, this.liveEnd + delta));
      this.anchor = end;
      this.liveEnd = end;
    }
    this.doc = next;
  }

  /** Fast O(1) reconciliation when `beforeinput` gives the exact edited range. */
  syncUserRange(next: string, editStart: number, prevEditEnd: number, nextEditEnd: number): void {
    if (next === this.doc) return;
    this.applyEditRange(next, editStart, prevEditEnd, nextEditEnd);
  }

  /** Reconciles any manual composer edit (typing, backspace, autocorrect, paste, clear) with the
   * live dictation span before further speech arrives. */
  syncUserEdit(next: string): void {
    if (next === this.doc) return;
    const prev = this.doc;
    const minLen = Math.min(prev.length, next.length);
    let p = 0;
    while (p < minLen && prev.charCodeAt(p) === next.charCodeAt(p)) p++;
    let s = 0;
    const maxSuffix = minLen - p;
    while (s < maxSuffix && prev.charCodeAt(prev.length - 1 - s) === next.charCodeAt(next.length - 1 - s)) s++;
    this.applyEditRange(next, p, prev.length - s, next.length - s);
  }

  /** Applies the browser's latest recognition segments to `currentDoc`. Returns null when the
   * composer text does not need to change. */
  applySpeech(currentDoc: string, segments: readonly SpeechSegment[]): DictationPatch | null {
    if (currentDoc !== this.doc) this.syncUserEdit(currentDoc);
    if (segments.length < this.committedCount) {
      this.committedCount = 0;
      this.frozenInterim = "";
      this.lastInterim = "";
    }

    let nextCommitted = this.committedCount;
    while (nextCommitted < segments.length && segments[nextCommitted].isFinal) nextCommitted++;

    const newlyFinal = joinSegments(segments.slice(this.committedCount, nextCommitted));
    const stillInterim = joinSegments(segments.slice(nextCommitted));
    const oldDoc = this.doc;
    const oldStart = this.anchor;
    const oldEnd = this.liveEnd;
    let committed = false;

    let finalToCommit = "";
    if (nextCommitted > this.committedCount) {
      committed = true;
      if (this.frozenInterim) {
        const remainingFrozen = remainderAfterFrozen(newlyFinal, this.frozenInterim);
        if (remainingFrozen) {
          this.frozenInterim = remainingFrozen;
        } else {
          finalToCommit = remainderAfterFrozen(this.frozenInterim, newlyFinal);
          this.frozenInterim = "";
        }
      } else {
        finalToCommit = newlyFinal;
      }
      this.committedCount = nextCommitted;
    }

    this.lastInterim = stillInterim;
    const interimToShow = this.frozenInterim ? remainderAfterFrozen(this.frozenInterim, stillInterim) : stillInterim;

    const baseBefore = this.doc.slice(0, this.anchor);
    const after = this.doc.slice(this.liveEnd);
    let insert = "";
    let before = baseBefore;
    if (finalToCommit) {
      const insertedFinal = formatInsert(before, finalToCommit, interimToShow ? "" : after);
      insert += insertedFinal;
      before += insertedFinal;
      this.anchor = before.length;
    }
    const insertedInterim = interimToShow ? formatInsert(before, interimToShow, after) : "";
    insert += insertedInterim;
    const nextDoc = baseBefore + insert + after;
    this.liveEnd = baseBefore.length + insert.length;
    this.doc = nextDoc;

    if (nextDoc === oldDoc) return null;
    return { value: nextDoc, insert, start: oldStart, oldEnd, newEnd: this.liveEnd, committed };
  }
}
