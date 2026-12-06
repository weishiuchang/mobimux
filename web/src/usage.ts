// How much of its model a conversation has used: the numbers behind the chat header's context
// meter, and the sheet it opens, with how long the session has been up and the agent working.

import { conn } from "./conn";
import { duration, h } from "./dom";
import { openSheet } from "./sheet";
import type { ChatMeta, Tokens, TurnUsage, Usage } from "./types";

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

/** Tokens a request sends: fresh, read from the cache, and written to it. */
const sent = (t: Tokens) => t.input + t.cache_read + t.cache_write;

/** A turn as the sheet shows it: its requests, how it grew the context (or, with nothing measured
 * before it, the size it reached), what the model wrote, and under that what it sent (mostly from
 * the cache). */
function turnText(t: TurnUsage): HTMLElement {
  const s = sent(t.tokens);
  const { context_from: from, context_to: to } = t;
  const context =
    to === null ? null : from === null ? `context ${compact(to)}` : `context ${to < from ? "−" : "+"}${compact(Math.abs(to - from))}`;
  const parts = [
    `${t.requests} request${t.requests === 1 ? "" : "s"}`,
    context,
    `${compact(t.tokens.output)} written`,
  ].filter((p) => p !== null);
  const cached = s ? Math.round((t.tokens.cache_read / s) * 1000) / 10 : 0;
  return h(
    "span",
    { class: "usage-turn" },
    h("span", null, parts.join(" · ")),
    h("span", { class: "usage-turn-sent" }, `${compact(s)} sent, ${cached}% from the cache`),
  );
}

/** The Context and tokens sheet: how full the context is, how long the session has been up and
 * the agent working, and the tokens this conversation has used. `m` is the chat's meta. */
export function showUsage(u: Usage, m: ChatMeta | null) {
  const n = (x: number) => x.toLocaleString("en");
  const share = fullness(u);
  const t = u.total;
  // The latest finished turn: the one before while the agent is still on its latest.
  const turn = m?.state === "idle" ? u.turn : u.previous_turn;
  const row = (label: string, value: Node | string) => h("div", { class: "usage-row" }, h("span", null, label), h("span", { class: "usage-value" }, value));
  const level = share === null ? "" : share >= 0.8 ? " bad" : share >= 0.5 ? " warn" : "";
  const contextNote =
    u.context === null
      ? "The conversation was just compacted: known again after the next reply."
      : u.window
        ? `${n(u.context)} of ${n(u.window)} tokens, from the latest reply. The agent's own compact command frees it.`
        : `${n(u.context)} tokens, from the latest reply. The model's limit is not known.`;
  const source = m?.usage_note ?? "Counted from what the agent recorded for each reply.";
  const created = m?.created ?? null;
  const upFor = (from: number) => duration(Math.max(0, conn.serverNow() - from));
  const up = created === null ? null : h("span", null, upFor(created));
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
    h("h3", { class: "sheet-sub" }, "Time"),
    up ? row("Up", up) : null,
    row("Working", duration(u.working_secs)),
    h(
      "p",
      { class: "usage-note" },
      `${up ? "Up is how long the tmux session has existed. " : ""}Working is the time the agent spent on its turns in this conversation, from each prompt to the last thing it recorded before the next; waiting on your answer within a turn counts, time between turns does not.`,
    ),
    h("h3", { class: "sheet-sub" }, "Used in this session (an estimate)"),
    row("Requests to the model", n(u.requests)),
    row("Read fresh", n(t.input)),
    row("Read from the cache", n(t.cache_read)),
    row("Written to the cache", n(t.cache_write)),
    row("Written by the model", n(t.output)),
    row("All tokens", n(t.input + t.cache_read + t.cache_write + t.output)),
    // The latest finished turn's: always shown, so it is not missed before one has finished.
    row("Tokens per turn", turn ? turnText(turn) : "None finished yet"),
    row("Cost", u.cost !== null ? `$${u.cost.toFixed(2)}` : "Not recorded"),
    row("Model", u.model ?? "Not known"),
    h(
      "p",
      { class: "usage-note" },
      `${source} Every request sends the whole conversation, so its tokens count each time. Tokens per turn is the latest finished turn: its requests (one per step), how much it grew the context, and what the model wrote (replies, thinking and tool calls); what it sent is mostly read from the cache, at about a tenth of the price. Requests the agent makes on its own, and subagents' work, may be missing.`,
    ),
    h("div", { class: "sheet-actions" }, h("button", { type: "button", class: "primary", onclick: () => close() }, "Close")),
  );
  // Up counts on while the sheet is open.
  if (up && created !== null) {
    const tick = window.setInterval(() => {
      if (!up.isConnected) return clearInterval(tick);
      up.textContent = upFor(created);
    }, 1000);
  }
}
