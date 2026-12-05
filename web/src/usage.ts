// How much of its model a conversation has used: the numbers behind the chat header's context
// meter, and the sheet it opens.

import { h } from "./dom";
import { openSheet } from "./sheet";
import type { Usage } from "./types";

/** How full the context is, 0 to 1, when both its size and the model's window are known. */
export function fullness(u: Usage): number | null {
  return u.context !== null && u.window ? Math.min(1, u.context / u.window) : null;
}

/** A short token count: 950 → "950", 351696 → "352k", 1200000 → "1.2M". */
export function compact(n: number): string {
  if (n < 1000) return `${n}`;
  if (n < 1_000_000) return `${Math.round(n / 1000)}k`;
  return `${(n / 1_000_000).toFixed(1).replace(/\.0$/, "")}M`;
}

/** The sheet with how full the context is and the tokens this conversation has used. `note` is
 * the agent's word on where its figures come from. */
export function showUsage(u: Usage, note: string | null) {
  const n = (x: number) => x.toLocaleString("en");
  const share = fullness(u);
  const t = u.total;
  const row = (label: string, value: string) => h("div", { class: "usage-row" }, h("span", null, label), h("span", { class: "usage-value" }, value));
  const level = share === null ? "" : share >= 0.8 ? " bad" : share >= 0.5 ? " warn" : "";
  const contextNote =
    u.context === null
      ? "The conversation was just compacted: known again after the next reply."
      : u.window
        ? `${n(u.context)} of ${n(u.window)} tokens, from the latest reply. The agent's own compact command frees it.`
        : `${n(u.context)} tokens, from the latest reply. The model's limit is not known.`;
  const source = note ?? "Counted from what the agent recorded for each reply.";
  const close = openSheet(
    h("h2", null, "Context and tokens"),
    h("h3", { class: "sheet-sub" }, "How full the context is"),
    h(
      "div",
      { class: `usage-context${level}` },
      h("span", { class: "usage-big" }, share !== null ? `${Math.round(share * 100)}%` : u.context !== null ? compact(u.context) : "–"),
      h("span", { class: "ctx-bar" }, h("span", { class: "ctx-fill", style: `width: ${Math.round((share ?? 0) * 100)}%` })),
    ),
    h("p", { class: "usage-note" }, contextNote),
    h("h3", { class: "sheet-sub" }, "Used in this session (an estimate)"),
    row("Requests to the model", n(u.requests)),
    row("Read fresh", n(t.input)),
    row("Read from the cache", n(t.cache_read)),
    row("Written to the cache", n(t.cache_write)),
    row("Written by the model", n(t.output)),
    row("All tokens", n(t.input + t.cache_read + t.cache_write + t.output)),
    row("Cost", u.cost !== null ? `$${u.cost.toFixed(2)}` : "Not recorded"),
    row("Model", u.model ?? "Not known"),
    h("p", { class: "usage-note" }, `${source} Requests the agent makes on its own, and subagents' work, may be missing.`),
    h("div", { class: "sheet-actions" }, h("button", { type: "button", class: "primary", onclick: () => close() }, "Close")),
  );
}
