// How much of its model a conversation has used: the numbers behind the chat header's context
// meter, and the sheet it opens, with how long the session has been up and the agent working.

import { conn } from "./conn";
import { duration, h } from "./dom";
import { modelLabel } from "./modelsearch";
import { openSheet } from "./sheet";
import type { ChatMeta, Tokens, TurnUsage, Usage } from "./types";

/** How full the context is, 0 to 1, when both its size and the model's window are known. */
export function fullness(u: Usage): number | null {
  return u.context !== null && u.window ? Math.min(1, u.context / u.window) : null;
}

/** A short token count: 950 → "950", 5432 → "5.4k", 351696 → "352k", 1214000 → "1.21M". */
export function compact(n: number): string {
  const trim = (x: string) => x.replace(/\.?0+$/, "");
  if (n < 1000) return `${n}`;
  if (n < 10_000) return `${trim((n / 1000).toFixed(1))}k`;
  if (n < 999_500) return `${Math.round(n / 1000)}k`;
  if (n < 9_995_000) return `${trim((n / 1_000_000).toFixed(2))}M`;
  return `${trim((n / 1_000_000).toFixed(1))}M`;
}

/** Tokens a request sends: fresh, read from the cache, and written to it. */
const sent = (t: Tokens) => t.input + t.cache_read + t.cache_write;

/** `part` as a share of `whole`, to a tenth of a percent: "99.5%", "under 0.1%". */
function percent(part: number, whole: number): string {
  if (!whole || !part) return "0%";
  const p = (part / whole) * 100;
  return p < 0.1 ? "under 0.1%" : `${p.toFixed(1).replace(/\.0$/, "")}%`;
}

const dollars = (c: number) => (c > 0 && c < 0.01 ? "under $0.01" : `$${c.toFixed(2)}`);

/** A sheet row: a label, and its value with, under it, smaller, what explains it. */
function row(label: string, value: Node | string, sub?: string | null): HTMLElement {
  return h(
    "div",
    { class: "usage-row" },
    h("span", { class: "usage-label" }, label),
    h("span", { class: "usage-value" }, h("span", null, value), sub ? h("span", { class: "usage-sub" }, sub) : null),
  );
}

/** What sent tokens were: read from the cache, written to it, and read fresh (each left out
 * when it is under a tenth of a percent). */
function sentSub(t: Tokens): string {
  const s = sent(t);
  const parts = [`${percent(t.cache_read, s)} from the cache`];
  if (t.cache_write * 1000 >= s) parts.push(`${percent(t.cache_write, s)} into it`);
  if (t.input * 1000 >= s) parts.push(`${percent(t.input, s)} fresh`);
  return parts.join(", ");
}

/** A turn's rows: its time, requests, how it changed the context, and its tokens and cost. */
function turnRows(t: TurnUsage, live: boolean): HTMLElement[] {
  const { context_from: from, context_to: to } = t;
  const context =
    to === null
      ? null
      : from === null
        ? row("Context", `${compact(to)}`, "none measured before it")
        : row("Context", `${to < from ? "−" : "+"}${compact(Math.abs(to - from))}`, `${compact(from)} → ${compact(to)}`);
  return [
    row(live ? "Time so far" : "Time", duration(t.secs)),
    row("Requests", `${t.requests}`),
    ...(context ? [context] : []),
    row("Written", compact(t.tokens.output)),
    row("Sent", compact(sent(t.tokens)), sentSub(t.tokens)),
    ...(t.cost !== null ? [row("Cost", dollars(t.cost))] : []),
  ];
}

/** How many more turns like `t` the context has room for, as a sentence; null when `t` did not
 * grow it measurably or the model's limit is not known. */
function room(u: Usage, t: TurnUsage | null): string | null {
  if (!t || t.context_from === null || t.context_to === null || u.context === null || !u.window) return null;
  const grew = t.context_to - t.context_from;
  if (grew <= 0) return null;
  const n = Math.floor(Math.max(0, u.window - u.context) / grew);
  if (n === 0) return "Less room left than the last turn took.";
  return n >= 100 ? "Room for 100+ more turns like the last." : `Room for about ${n} more turn${n === 1 ? "" : "s"} like the last.`;
}

export interface UsageActions {
  /** Sends the agent's compact command; omitted for read-only conversations. */
  compact?: () => void;
  /** Opens the running session's model picker; omitted when the session cannot change model. */
  changeModel?: (onChosen: (model: string) => void) => void;
}

/** The Context and tokens sheet: how full the context is, the turn under way and the latest
 * finished one, and the whole session's time, requests, tokens and cost. `m` is the chat's meta.
 * `actions` supplies Compact and the model picker button; omitted for read-only conversations.
 * Returns an update for the open sheet: false once it has been closed. */
export function showUsage(u: Usage, m: ChatMeta | null, actions?: UsageActions) {
  let close: () => Promise<void> = () => Promise.resolve();
  let latestU = u;
  let latestM = m;
  const liveModel = (u: Usage, m: ChatMeta | null) =>
    modelLabel(m?.agent) ||
    (u.model ? modelLabel({ kind: "", model: u.model, provider: u.provider ?? null }) : "");
  let lastLive = liveModel(u, m);
  let chosenModel: string | null = null;
  let upTimer: number | null = null;
  const clearTick = () => {
    if (upTimer !== null) {
      clearInterval(upTimer);
      upTimer = null;
    }
  };
  const content = (u: Usage, m: ChatMeta | null) => {
    clearTick();
    const share = fullness(u);
    const t = u.total;
    const working = m?.state !== "idle";
    // The latest finished turn: the one before while the agent is still on its latest.
    const finished = working ? u.previous_turn : u.turn;
    const level = share === null ? "" : share >= 0.8 ? " bad" : share >= 0.5 ? " warn" : "";
    const of =
      u.context === null
        ? "known again after the next reply"
        : u.window
          ? `${compact(u.context)} of ${compact(u.window)} tokens`
          : "tokens; the model's limit is not known";
    const compacted = u.compactions === 0 ? null : u.compactions === 1 ? "Compacted once." : `Compacted ${u.compactions} times.`;
    const contextNote = [u.context === null ? "Just compacted." : room(u, finished), u.context === null ? null : compacted].filter(Boolean).join(" ");
    const created = m?.created ?? null;
    const upFor = (from: number) => duration(Math.max(0, conn.serverNow() - from));
    const up = created === null ? null : h("span", null, upFor(created));
    const each = (x: string) => (u.turns > 1 ? `about ${x} a turn` : null);
    // Up counts on while the sheet is open.
    if (up && created !== null) {
      upTimer = window.setInterval(() => {
        if (!up.isConnected) return clearTick();
        up.textContent = upFor(created);
      }, 1000);
    }
    const canModel = Boolean(actions?.changeModel && m?.agent && m.caps?.model !== false);
    const modelText = chosenModel || liveModel(u, m) || "Model";
    const titleActions = [
      actions?.compact
        ? h(
            "button",
            {
              type: "button",
              class: "usage-compact",
              title: "Send /compact to the agent",
              onclick: () => void close().then(actions.compact),
            },
            "Compact",
          )
        : null,
      canModel
        ? h(
            "button",
            {
              type: "button",
              class: "usage-model",
              title: `Change model (${modelText})`,
              "aria-haspopup": "dialog",
              onclick: () => {
                actions?.changeModel?.((chosen) => {
                  chosenModel = chosen;
                  renderBody();
                });
              },
            },
            h("span", { class: "usage-model-text" }, modelText),
            h("span", { class: "model-picker-chevron", "aria-hidden": "true" }, "▾"),
          )
        : null,
    ].filter((n): n is HTMLButtonElement => n !== null);
    return [
      h(
        "div",
        { class: "usage-title" },
        h("h2", null, "Context and tokens"),
        titleActions.length ? h("div", { class: "usage-actions" }, ...titleActions) : null,
      ),
      h(
        "div",
        { class: `usage-context${level}` },
        h(
          "div",
          { class: "usage-head" },
          h("span", { class: "usage-big" }, share !== null ? `${Math.round(share * 100)}%` : u.context !== null ? compact(u.context) : "–"),
          h("span", { class: "usage-of" }, of),
        ),
        h("span", { class: "ctx-bar" }, h("span", { class: "ctx-fill", style: `width: ${Math.round((share ?? 0) * 100)}%` })),
        contextNote ? h("span", { class: "usage-of" }, contextNote) : null,
      ),
      working && u.turn ? h("h3", { class: "sheet-sub" }, "This turn, so far") : null,
      ...(working && u.turn ? turnRows(u.turn, true) : []),
      h("h3", { class: "sheet-sub" }, working ? "The turn before" : "Latest turn"),
      ...(finished ? turnRows(finished, false) : [h("p", { class: "usage-none" }, "None finished yet.")]),
      h("h3", { class: "sheet-sub" }, "Whole session"),
      row("Turns", `${u.turns}`),
      row("Working", duration(u.working_secs), each(duration(Math.round(u.working_secs / Math.max(1, u.turns))))),
      up ? row("Up", up) : null,
      row("Requests", `${u.requests}`, each(`${Math.round(u.requests / Math.max(1, u.turns))}`)),
      row("Written", compact(t.output)),
      row("Sent", compact(sent(t)), sentSub(t)),
      u.cost !== null ? row("Cost", dollars(u.cost), each(dollars(u.cost / Math.max(1, u.turns)))) : row("Cost", "Not recorded"),
      row("Model", u.model ?? "Not known", u.provider),
      h(
        "details",
        { class: "usage-help" },
        h("summary", null, "What these mean"),
        h("p", null, `The context is how much of the model's window the conversation fills, from the latest reply; the agent's own compact command frees it. The room left is at the latest finished turn's pace.`),
        h("p", null, `A turn runs from one prompt to the next. Its time is from the prompt to the last thing the agent recorded: waiting on your answer within a turn counts, time between turns does not.${up ? " Up is how long the tmux session has existed." : ""}`),
        h("p", null, `A request is one step of the agent's, and each one sends the whole conversation again, so Sent counts it each time. Most of it is read from the cache, for a fraction of the price (a tenth, for Claude); what goes into the cache costs a little more than fresh. Written is what the model wrote: replies, thinking and tool calls.`),
        h("p", null, `${m?.usage_note ?? "Counted from what the agent recorded for each reply."} An estimate: requests the agent makes on its own, and subagents' work, may be missing.`),
      ),
      h("div", { class: "sheet-actions" }, h("button", { type: "button", class: "primary", onclick: () => close() }, "Close")),
    ];
  };
  const body = h("div", { class: "usage-body" }, ...content(u, m));
  const renderBody = () => {
    if (!body.isConnected) return false;
    const open = body.querySelector("details")?.open ?? false;
    body.replaceChildren(...content(latestU, latestM).filter((n): n is HTMLElement => n !== null));
    const details = body.querySelector<HTMLDetailsElement>("details");
    if (details) details.open = open;
    return true;
  };
  const opened = openSheet(body);
  close = opened;
  void opened.done.then(clearTick);
  return {
    update(u: Usage, m: ChatMeta | null): boolean {
      const nextLive = liveModel(u, m);
      if (nextLive && nextLive !== lastLive) chosenModel = null;
      lastLive = nextLive;
      latestU = u;
      latestM = m;
      return renderBody();
    },
  };
}
