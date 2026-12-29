// Extracts clipboard payloads from wide zoom boxes (code blocks, tables, display equations, diffs,
// tool output, screens) so one-tap Copy produces clean pasteable text without UI chrome.

export type BoxCopyPayload =
  | { kind: "text"; text: string; label: string }
  | { kind: "rendered"; html: string; text: string; label: string };

export interface BoxCellLike {
  textContent: string | null;
}

export interface BoxRowLike {
  querySelectorAll(selector: string): Iterable<BoxCellLike>;
}

export interface BoxElementLike {
  tagName: string;
  textContent: string | null;
  classList: { contains(token: string): boolean };
  dataset?: { mathTex?: string };
  firstElementChild?: { tagName: string } | null;
  querySelectorAll?(selector: string): Iterable<BoxRowLike>;
  cloneNode?(deep?: boolean): unknown;
  outerHTML?: string;
  className?: string;
  style?: { transform: string };
}

function cleanTableCell(raw: string): string {
  return raw.replace(/\r?\n/g, " ").replace(/\t/g, " ").trim();
}

function tableToTsv(el: BoxElementLike): string {
  const rows: string[] = [];
  for (const tr of el.querySelectorAll?.("tr") ?? []) {
    const cells: string[] = [];
    for (const cell of tr.querySelectorAll("th, td")) {
      cells.push(cleanTableCell(cell.textContent ?? ""));
    }
    if (cells.length) rows.push(cells.join("\t"));
  }
  return rows.join("\n");
}

function cleanTableHtml(el: BoxElementLike): string | null {
  if (!el.cloneNode) return null;
  const clone = el.cloneNode(true) as Partial<BoxElementLike> | null;
  if (!clone) return null;
  if (clone.style) clone.style.transform = "";
  if (typeof clone.className === "string") {
    clone.className = clone.className
      .split(/\s+/)
      .filter((c) => c && c !== "zoom-content")
      .join(" ");
  }
  return typeof clone.outerHTML === "string" ? clone.outerHTML : null;
}

/** Strips at most one trailing newline added by Markdown fenced code blocks or line-diff builders,
 * while preserving internal newlines and intentional extra blank lines. */
function stripSingleTrailingNewline(text: string): string {
  return text.replace(/\r?\n$/, "");
}

function hasSyntheticTrailingNewline(el: BoxElementLike): boolean {
  if (el.classList.contains("diff")) return true;
  return el.firstElementChild?.tagName.toUpperCase() === "CODE";
}

/** Builds the clipboard payload for a wide box's content element. */
export function extractBoxCopy(el: BoxElementLike): BoxCopyPayload {
  const tag = el.tagName.toUpperCase();
  if (tag === "TABLE") {
    const tsv = tableToTsv(el);
    const text = tsv || stripSingleTrailingNewline(el.textContent ?? "");
    const html = cleanTableHtml(el);
    if (html) return { kind: "rendered", html, text, label: "Table copied" };
    return { kind: "text", text, label: "Table copied" };
  }
  if (el.classList.contains("math-block")) {
    const tex = el.dataset?.mathTex?.trim();
    if (tex) return { kind: "text", text: tex, label: "Formula copied" };
    return { kind: "text", text: (el.textContent ?? "").trim(), label: "Formula copied" };
  }
  const raw = el.textContent ?? "";
  const text = hasSyntheticTrailingNewline(el) ? stripSingleTrailingNewline(raw) : raw;
  return { kind: "text", text, label: "Copied" };
}
