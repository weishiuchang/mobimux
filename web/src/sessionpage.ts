// The session page: a swipe left in a chat (or its ⚙ button) slides it in over the chat. It shows
// how the agent is doing, its stats (uptime, time working, tokens), its asides, its labels and
// their briefs, how the chat shows on this phone, and the session's actions. A swipe right or the
// back gesture returns to the chat, which stays as it was underneath.

import { conn } from "./conn";
import { duration, h } from "./dom";
import { briefOf, editBrief, pickLabels } from "./labels";
import { confirmSheet } from "./sheet";
import { archiveIcon, clearIcon, laptopIcon, pencilIcon, powerIcon, shareIcon } from "./icons";
import { continueOnComputer, currentTree, renameSession, sessionOf } from "./tree";
import type { ChatMeta, Tokens, Usage } from "./types";
import { compact, fullness, showUsage } from "./usage";

/** What the session page needs from its chat. */
interface SessionChat {
  pane: string;
  /** A subagent's conversation, or an agent outside tmux: nothing to change. */
  readOnly: boolean;
  outside: boolean;
  meta(): ChatMeta | null;
  usage(): Usage | null;
  /** Starts an aside about the latest reply; null while there is none. */
  newAside(): (() => void) | null;
  /** Puts text in the message box. */
  fillBrief(text: string): void;
  /** Types one of the agent's own commands. */
  typeCommand(command: string): void;
  /** Shares the whole conversation through the phone's share sheet. */
  shareConversation(): void;
  /** How the chat shows on this phone, find and files; `leave` closes the page. */
  chatControls(leave: () => void): Node[];
  endSession(): void;
  /** This session's notification settings, kept up to date by the chat once loaded. */
  notifyBox: HTMLElement;
  loadNotify(): void;
}

/** A swipe from this close to the screen's side is the phone's back gesture. */
const EDGE = 24;
const SLOP = 12;
/** How far right a swipe on the page goes to return to the chat. */
const SWIPE_BACK = 80;

/** Puts `kids` in `el`, leaving out the ones not shown. */
function fill(el: HTMLElement, ...kids: (Node | string | null | undefined)[]) {
  el.replaceChildren(...kids.filter((k): k is Node | string => k !== null && k !== undefined));
}

export function sessionPage(chat: SessionChat) {
  const statsCard = h("section", { class: "card" });
  const asidesCard = h("section", { class: "card" });
  const labelsCard = h("section", { class: "card" });
  const actionsCard = h("section", { class: "card" });
  const chatCard = h("section", { class: "card" });
  const title = h("div", { class: "subtitle" });
  const body = h("div", { class: "page" }, chatCard, actionsCard, statsCard, asidesCard, labelsCard);
  const el = h(
    "div",
    { class: "session-page", hidden: true, role: "dialog", "aria-label": "Session" },
    h(
      "header",
      null,
      h("button", { class: "icon", title: "Back to the chat", "aria-label": "Back to the chat", onclick: () => close() }, "‹"),
      h("div", { class: "titles" }, h("div", { class: "title" }, "Session"), title),
    ),
    body,
  );
  document.body.append(el);
  let open = false;
  let tick = 0;
  let rendered = "";

  const since = (t: number) => Math.max(0, conn.serverNow() - t);
  const kv = (k: string, v: Node | string) => h("div", { class: "kv" }, h("span", { class: "k" }, k), h("span", { class: "v" }, v));
  /** A length of time that counts on while the page is open. */
  const counting = (from: number) => h("span", { "data-from": from }, duration(since(from)));

  function render() {
    const m = chat.meta();
    const u = chat.usage();
    const s = sessionOf(chat.pane);
    // Only what is shown: the tree's other changes, and the clock, do not rebuild the page.
    const key = JSON.stringify([m, u, s, currentTree()?.briefs]);
    if (key === rendered) return;
    rendered = key;
    title.textContent = m?.session ?? "";
    renderStats(m, u);
    renderAsides(m);
    renderLabels(m);
    renderActions(m);
  }

  function renderStats(m: ChatMeta | null, u: Usage | null) {
    const sent = (t: Tokens) => t.input + t.cache_read + t.cache_write;
    // The latest finished turn: the one before while the agent is still on its latest.
    const turn = u && (m?.state === "idle" ? u.turn : u.previous_turn);
    const share = u ? fullness(u) : null;
    fill(statsCard, 
      h("h2", null, "Stats"),
      m?.created ? kv("Up", counting(m.created)) : null,
      ...(u
        ? [
            kv("Working", duration(u.working_secs)),
            kv("Tokens sent", `≈ ${compact(sent(u.total))}`),
            kv("Tokens received", `≈ ${compact(u.total.output)}`),
            turn ? kv("Tokens per turn", `≈ ${compact(sent(turn))} sent · ${compact(turn.output)} received`) : null,
            share !== null ? kv("Context", `${Math.round(share * 100)}% full`) : null,
            u.cost !== null ? kv("Cost", `$${u.cost.toFixed(2)}`) : null,
            u.model ? kv("Model", u.model) : null,
            h(
              "p",
              { class: "hint" },
              "Working is the time on the agent's turns in this conversation, from its prompts to its last step. Tokens are an estimate from what the agent recorded; sent counts the whole conversation each request carries; per turn is the latest finished turn's.",
            ),
            h("button", { class: "wide", onclick: () => showUsage(u, m?.usage_note ?? null) }, "Token details"),
          ]
        : [h("p", { class: "hint" }, m?.source === "screen" ? "Time working and tokens come from the agent's transcript; this one is read from its screen." : "Loading…")]),
    );
  }

  function renderAsides(m: ChatMeta | null) {
    // Asides are asked of a main conversation: not of a subagent, an aside, or an agent outside tmux.
    asidesCard.hidden = chat.readOnly || !!m?.aside || m?.source !== "transcript";
    if (asidesCard.hidden || !m) return;
    const start = chat.newAside();
    fill(asidesCard, 
      h(
        "div",
        { class: "card-head" },
        h("h2", null, "Asides"),
        h("button", { class: "turn-btn", disabled: !start, title: "Ask about the latest reply, without the agent's main conversation seeing it", onclick: () => start?.() }, "+ New"),
      ),
      ...(m.asides.length
        ? [...m.asides].reverse().map((a) =>
            h(
              "a",
              { class: `aside-row${a.unread ? " unread" : ""}`, href: `#/chat/${a.pane}` },
              h("span", { class: "aside-q" }, a.question),
              h("span", { class: `state ${a.state === "asking" ? "asking" : a.unread ? "unread" : a.state}` }, a.state === "asking" ? "needs you" : a.state === "working" ? "thinking" : a.unread ? "new reply" : "read"),
            ),
          )
        : [h("p", { class: "hint" }, "None yet. An aside asks about a reply in a copy of the conversation: the agent's main conversation does not see it.")]),
    );
  }

  function renderLabels(m: ChatMeta | null) {
    const s = sessionOf(chat.pane);
    labelsCard.hidden = chat.readOnly || !s || !!m?.aside;
    if (labelsCard.hidden || !s) return;
    const briefs = currentTree()?.briefs ?? {};
    const brief = briefOf(s.labels);
    fill(labelsCard, 
      h(
        "div",
        { class: "card-head" },
        h("h2", null, "Labels and brief"),
        h("button", { class: "turn-btn", onclick: () => pickLabels([{ pane: chat.pane, session: s }], currentTree()?.labels ?? []) }, "Edit labels"),
      ),
      ...(s.labels.length
        ? s.labels.map((l) =>
            h(
              "div",
              { class: "label-row" },
              h("div", { class: "label-name" }, l, briefs[l] ? h("div", { class: "label-brief" }, briefs[l]) : h("div", { class: "label-brief" }, "No brief")),
              h("button", { class: "turn-btn", onclick: () => editBrief(l) }, briefs[l] ? "Edit brief" : "Add brief"),
            ),
          )
        : [h("p", { class: "hint" }, "No labels. A label's brief tells the agents started with it how to work.")]),
      brief
        ? h(
            "button",
            {
              class: "wide",
              title: "For an agent already running: it was started before the brief, or without the label",
              onclick: () => {
                close();
                chat.fillBrief(brief);
              },
            },
            "Put the brief in the message box",
          )
        : null,
    );
  }

  function renderActions(m: ChatMeta | null) {
    const s = sessionOf(chat.pane);
    const busy = m?.state === "working";
    const commands = !chat.readOnly && m?.agent ? m.commands : null;
    const item = (icon: SVGSVGElement, label: string, run: () => void, cls = "", disabled = false) =>
      h("button", { class: `menu-item with-icon${cls ? ` ${cls}` : ""}`, disabled, onclick: run }, icon, label);
    const items = [
      m?.source === "transcript" ? item(shareIcon(), "Share the conversation", () => chat.shareConversation()) : null,
      !chat.readOnly && m ? item(pencilIcon(), "Rename", () => renameSession(chat.pane, m.session)) : null,
      s && !m?.aside ? item(archiveIcon(), s.archived ? "Unarchive" : "Archive", () => conn.send({ t: "archive", pane: chat.pane, on: !s.archived })) : null,
      chat.outside ? null : item(laptopIcon(), "Continue on the computer", () => continueOnComputer(chat.pane)),
      commands?.clear
        ? item(
            clearIcon(),
            "Clear session",
            () =>
              confirmSheet(
                "Clear this session?",
                `The agent starts a new, empty conversation (${commands.clear}) and no longer remembers this one. The old conversation stays on disk.`,
                "Clear session",
                () => (close(), chat.typeCommand(commands.clear!)),
              ),
            "danger",
            busy,
          )
        : null,
      busy && commands?.clear ? h("p", { class: "hint" }, "Clear waits until the agent is idle.") : null,
      m?.owned && !chat.readOnly ? item(powerIcon(), m.aside ? "End aside" : "End session", () => chat.endSession(), "danger") : null,
    ].filter((x) => x !== null);
    actionsCard.hidden = !items.length && !m?.notify_session;
    fill(actionsCard, h("h2", null, m?.aside ? "Aside" : "Session"), h("div", { class: "menu" }, ...items), m?.notify_session ? chat.notifyBox : null);
  }

  // ---- open and close: a history entry of its own, so the back gesture returns to the chat ----
  function show() {
    if (open) return;
    open = true;
    rendered = "";
    render();
    // Built once per opening: its switches and size keep their own state while it is open.
    fill(chatCard, h("h2", null, "Chat"), ...chat.chatControls(close));
    if (chat.meta()?.notify_session) chat.loadNotify();
    el.hidden = false;
    body.scrollTop = 0;
    requestAnimationFrame(() => el.classList.add("open"));
    history.pushState({ sessionPage: true }, "");
    tick = window.setInterval(() => {
      for (const t of el.querySelectorAll<HTMLElement>("[data-from]")) t.textContent = duration(since(Number(t.dataset.from)));
    }, 1000);
  }
  function hide() {
    if (!open) return;
    open = false;
    clearInterval(tick);
    el.classList.remove("open");
    el.style.transform = "";
    window.setTimeout(() => {
      if (!open) el.hidden = true;
    }, 220);
  }
  function close() {
    if (open) history.back();
  }
  // Back to the chat's own entry closes it; a sheet over it closing leaves it open.
  const onPop = () => {
    if (!(history.state as { sessionPage?: boolean } | null)?.sessionPage) hide();
  };
  window.addEventListener("popstate", onPop);
  window.addEventListener("hashchange", hide);

  // A swipe right returns to the chat; the page follows the finger.
  let swipe: { x0: number; y0: number; dx: number; axis: "x" | "y" | null } | null = null;
  el.addEventListener("touchstart", (e) => {
    const t = e.touches[0];
    const edge = t.clientX < EDGE || t.clientX > innerWidth - EDGE;
    swipe = e.touches.length === 1 && !edge ? { x0: t.clientX, y0: t.clientY, dx: 0, axis: null } : null;
  }, { passive: true });
  el.addEventListener("touchmove", (e) => {
    if (!swipe || e.touches.length !== 1) return;
    const dx = e.touches[0].clientX - swipe.x0;
    const dy = e.touches[0].clientY - swipe.y0;
    if (!swipe.axis && Math.hypot(dx, dy) > SLOP) swipe.axis = Math.abs(dx) > Math.abs(dy) * 1.5 ? "x" : "y";
    if (swipe.axis !== "x") return;
    if (e.cancelable) e.preventDefault();
    swipe.dx = Math.max(0, dx);
    el.style.transition = "none";
    el.style.transform = `translateX(${swipe.dx}px)`;
  }, { passive: false });
  const endSwipe = () => {
    const back = swipe?.axis === "x" && swipe.dx >= SWIPE_BACK;
    swipe = null;
    el.style.transition = "";
    el.style.transform = "";
    if (back) close();
  };
  el.addEventListener("touchend", endSwipe);
  el.addEventListener("touchcancel", endSwipe);

  return {
    show,
    get open() {
      return open;
    },
    /** The chat's meta, usage or the tree changed. */
    changed() {
      if (open) render();
    },
    /** The chat is closing. */
    remove() {
      hide();
      clearInterval(tick);
      window.removeEventListener("popstate", onPop);
      window.removeEventListener("hashchange", hide);
      el.remove();
    },
  };
}
