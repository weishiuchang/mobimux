// The session page: a swipe left in a chat (or its ⚙ button) slides it in over the chat. It shows
// how the chat shows on this phone, the session's actions, its asides, and its labels with their
// instructions. A swipe right or the back gesture returns to the chat, which stays as it was
// underneath.

import { chooseAsideMode, type AsideMode } from "./asidemode";
import { conn } from "./conn";
import { h, onLongPress, switchRow, toast } from "./dom";
import { editLabel, instructionsOf, labelName, pickLabels } from "./labels";
import { JARVIS_ON_OPEN, jarvisOnOpen, jarvisOpenLabels } from "./jarvisstate";
import { PROJECT_FOLDER_HINT, projectFolderInput, setProjectFolder } from "./projectfolder";
import {
  sessionFollowups,
  subscribeSessionFollowups,
  updateSessionFollowups,
} from "./sessionstate";
import { confirmSheet, openSheet } from "./sheet";
import { archiveIcon, clearIcon, fileIcon, laptopIcon, pencilIcon, powerIcon, reloadIcon, searchIcon, shareIcon, terminalIcon } from "./icons";
import { continueOnComputer, currentTree, renameSession, sessionOf } from "./tree";
import { endsWholeSession, sessionPanes } from "./sessionpanes";
import { openIdle } from "./idle";
import { effectiveIdle } from "./idleconfig";
import { openFollowups, sessionFollowupSummary } from "./followups";
import { settingsRow } from "./settingsrow";
import type { ChatMeta } from "./types";

/** What the session page needs from its chat. */
interface SessionChat {
  pane: string;
  /** A subagent's conversation, or an agent outside tmux: nothing to change. */
  readOnly: boolean;
  outside: boolean;
  meta(): ChatMeta | null;
  /** Starts an aside about the latest reply in this mode; null while there is none. */
  newAside(): ((mode?: AsideMode) => void) | null;
  /** Puts text in the message box. */
  fillInstructions(text: string): void;
  /** Types one of the agent's own commands. */
  typeCommand(command: string): void;
  /** Shares the whole conversation through the phone's share sheet. */
  shareConversation(): void;
  /** Opens the find bar over the chat. */
  openFind(): void;
  /** Asks for a file from the agent's folder, and opens it. */
  viewFile(): void;
  /** Text size control, always shown on the session page. */
  quickControls(): Node[];
  /** The session's switches in the What to show popup. */
  viewControls(): Node[];
  viewBox: HTMLElement;
  viewSummary(): { text: string; differs: boolean };
  notificationSummary(): string;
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
  const projectCard = h("section", { class: "card" });
  const asidesCard = h("section", { class: "card" });
  const labelsCard = h("section", { class: "card" });
  const actionsCard = h("section", { class: "card" });
  const quickCard = h("section", { class: "card" });
  const jarvisCard = h("section", { class: "card" });
  const popupCard = h("section", { class: "card settings-popup-group" });
  const title = h("div", { class: "subtitle" });
  const body = h("div", { class: "page" }, projectCard, quickCard, jarvisCard, actionsCard, popupCard);
  const el = h(
    "div",
    { class: "session-page", hidden: true, role: "dialog", "aria-label": "Session" },
    h(
      "header",
      null,
      h("button", { class: "icon back", title: "Back to the chat", "aria-label": "Back to the chat", onclick: () => close() }, "‹"),
      h("div", { class: "titles" }, h("div", { class: "title" }, "Session"), title),
    ),
    body,
  );
  document.body.append(el);
  let open = false;
  let rendered = "";
  let stopProject: (() => void) | null = null;
  let stopProjectInput: (() => void) | null = null;

  function render() {
    const m = chat.meta();
    const s = sessionOf(chat.pane);
    // Only what is shown: the tree's other changes do not rebuild the page.
    const key = JSON.stringify([m, s, currentTree()?.instructions, currentTree()?.label_jarvis, !!currentTree()?.voice]);
    if (key === rendered) return;
    rendered = key;
    title.textContent = m?.session ?? "";
    renderJarvis(m);
    renderActions(m);
    renderPopupRows(m);
  }

  function renderPopupRows(m: ChatMeta | null) {
    renderAsides(m);
    renderLabels(m);
    const s = sessionOf(chat.pane);
    const view = chat.viewSummary();
    whatPopup.update(`${view.differs ? "≠ default · " : ""}${view.text}`);
    notifyPopup.el.hidden = !m?.session_key || !!m.sub || !!m.aside || m.caps?.notify === false;
    notifyPopup.update(chat.notificationSummary());
    followupsPopup.el.hidden = chat.readOnly || !s || !m?.agent || !!m.aside || !!s.reviewer;
    idlePopup.el.hidden = chat.readOnly || !s || !!m?.aside || !!s.reviewer;
    if (s) {
      followupsPopup.update(sessionFollowupSummary(s));
      const global = currentTree()?.settings.idle_defaults;
      if (global) {
        const idle = effectiveIdle(s.idle, global);
        idlePopup.update(`${idle.enabled ? "On" : "Off"} · ${idle.idle_secs}s idle · at most ${idle.max_consecutive} consecutive`);
      }
    }
    popupCard.hidden = [...popupCard.children].every((row) => row instanceof HTMLElement && row.hidden);
  }

  /** The project folder, shared with Follow-ups and the chat title's session sheet. */
  function renderProject() {
    stopProject?.();
    stopProject = null;
    stopProjectInput?.();
    stopProjectInput = null;
    const m = chat.meta();
    const key = m?.session_key;
    const config = key && m?.followups ? sessionFollowups(key, m.followups) : null;
    projectCard.hidden = chat.readOnly || !config || !key || !!m?.aside;
    if (projectCard.hidden || !config || !key) return;
    const project = projectFolderInput(config.project_dir, (dir) =>
      updateSessionFollowups(chat.pane, key, (c) => setProjectFolder(c, dir)),
    );
    fill(
      projectCard,
      h("h2", null, "Project folder"),
      h("div", { class: "copy-field" }, project.input, project.box),
      h("p", { class: "hint" }, PROJECT_FOLDER_HINT),
    );
    stopProjectInput = project.stop;
    stopProject = subscribeSessionFollowups(key, () => {
      if (document.activeElement !== project.input) project.input.value = config.project_dir;
    });
  }

  function renderJarvis(m: ChatMeta | null) {
    const t = currentTree();
    const s = sessionOf(chat.pane);
    jarvisCard.hidden = chat.readOnly || !t?.voice || !s || !m?.agent || !!m.aside || !!s.reviewer;
    if (jarvisCard.hidden || !t || !s) return;
    const from = jarvisOpenLabels(t, s);
    const byLabel = from.length > 0;
    const hint =
      s.jarvis_open !== null && s.jarvis_open !== byLabel
        ? byLabel
          ? `Off for this session only: its label ${from.join(", ")} turns it on.`
          : "On for this session."
        : byLabel
          ? `On from its label ${from.join(", ")}.`
          : "Opening this session starts Jarvis here, or moves him here from another session.";
    fill(
      jarvisCard,
      h("h2", null, "Jarvis"),
      switchRow(JARVIS_ON_OPEN, hint, jarvisOnOpen(t, s), false, (on) =>
        conn.send({ t: "jarvis_open", pane: chat.pane, on: on === byLabel ? null : on }),
      ),
    );
  }

  function renderAsides(m: ChatMeta | null) {
    // Asides are asked of a main conversation: not of a subagent, an aside, or an agent outside tmux.
    asidesCard.hidden = chat.readOnly || !!m?.aside || m?.source !== "transcript";
    asidesPopup.el.hidden = asidesCard.hidden;
    if (asidesCard.hidden || !m) return;
    const unread = m.asides.filter((aside) => aside.unread).length;
    asidesPopup.update(`${m.asides.length} aside${m.asides.length === 1 ? "" : "s"}`, unread ? `${unread} unread` : "");
    const start = chat.newAside();
    const add = h("button", { class: "turn-btn", disabled: !start, title: "Ask about the latest reply (hold for other modes)", onclick: () => start?.("turn") }, "+ New");
    onLongPress(add, () => start && chooseAsideMode(start));
    fill(asidesCard,
      h(
        "div",
        { class: "card-head" },
        h("h2", null, "Asides"),
        add,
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
        : [h("p", { class: "hint" }, "None yet. An aside asks about a reply with read-only conversation context; the agent's main conversation does not see it.")]),
    );
  }

  function renderLabels(m: ChatMeta | null) {
    const s = sessionOf(chat.pane);
    labelsCard.hidden = chat.readOnly || !s || !!m?.aside;
    labelsPopup.el.hidden = labelsCard.hidden;
    if (labelsCard.hidden || !s) return;
    const all = currentTree()?.instructions ?? {};
    const told = instructionsOf(s.labels);
    const withInstructions = s.labels.filter((label) => all[label]).length;
    labelsPopup.update(s.labels.length ? `${s.labels.length} label${s.labels.length === 1 ? "" : "s"} · ${withInstructions} with instructions` : "No labels");
    fill(labelsCard,
      h(
        "div",
        { class: "card-head" },
        h("h2", null, "Labels and instructions"),
        h("button", { class: "turn-btn", onclick: () => pickLabels([{ pane: chat.pane, session: s }], currentTree()?.labels ?? []) }, "Pick labels"),
      ),
      ...(s.labels.length
        ? s.labels.map((l) =>
            h(
              "div",
              { class: "label-row" },
              h("div", { class: "label-name" }, labelName(l), h("div", { class: "label-instructions" }, all[l] ?? "No instructions")),
              h("button", { class: "turn-btn", onclick: () => editLabel(l) }, "Edit label"),
            ),
          )
        : [h("p", { class: "hint" }, "No labels. A label's instructions tell the agents started with it how to work.")]),
      told
        ? h(
            "button",
            {
              class: "wide",
              title: "For an agent already running: it was started before the instructions, or without the label",
              onclick: () => {
                close();
                chat.fillInstructions(told);
              },
            },
            "Put the instructions in the message box",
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
      item(searchIcon(), "Find in the conversation", () => (close(), chat.openFind())),
      !chat.outside && m?.caps?.terminal !== false
        ? item(terminalIcon(), "Terminal", () => {
            location.hash = `#/term/${encodeURIComponent(chat.pane)}`;
          })
        : null,
      !chat.outside && m?.caps?.files !== false ? item(fileIcon(), "View file…", () => chat.viewFile()) : null,
      m?.source === "transcript" ? item(shareIcon(), "Share the conversation", () => chat.shareConversation()) : null,
      !chat.readOnly && m && m.caps?.rename !== false ? item(pencilIcon(), "Rename", () => renameSession(chat.pane, m.session)) : null,
      s && !m?.aside && m?.caps?.archive !== false ? item(archiveIcon(), s.archived ? "Unarchive" : "Archive", () => conn.send({ t: "archive", pane: chat.pane, on: !s.archived })) : null,
      !chat.outside && m?.caps?.terminal !== false ? item(laptopIcon(), "Continue on the computer", () => continueOnComputer(chat.pane)) : null,
      commands?.reload
        ? item(reloadIcon(), "Reload harness", () =>
            confirmSheet(
              "Reload the harness?",
              `The agent program reloads itself (${commands.reload}), picking up changes to its settings, extensions and skills, and keeps this conversation. It is queued: it goes once the agent finishes its turn and anything queued before it.`,
              "Reload harness",
              () => {
                if (!conn.online) return toast("Not connected: nothing was queued", "error");
                conn.send({ t: "queue_add", pane: chat.pane, text: commands.reload });
                close();
              },
            ),
          )
        : null,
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
      m?.owned && !chat.readOnly
        ? item(
            powerIcon(),
            m.aside
              ? "End aside"
              : (() => {
                  const s = sessionOf(chat.pane);
                  const p = s ? sessionPanes(s).all.find((x) => x.pane.key === chat.pane)?.pane : null;
                  return !s || endsWholeSession(s, p) ? "End session" : "End agent";
                })(),
            () => chat.endSession(),
            "danger",
          )
        : null,
    ].filter((x) => x !== null);
    fill(actionsCard, h("h2", null, "Actions"), h("div", { class: "menu actions" }, ...items));
  }

  const asidesPopup = settingsRow("Asides", "None yet", () => openSheet(asidesCard));
  const whatPopup = settingsRow("What to show", "", () => openSheet(h("h2", null, "What to show"), ...chat.viewControls()));
  const notifyPopup = settingsRow("Notifications", "", () => {
    openSheet(chat.notifyBox);
    chat.loadNotify();
  });
  const followupsPopup = settingsRow("Follow-ups", "", () => {
    const session = sessionOf(chat.pane);
    const pane = session?.windows.flatMap((window) => window.panes).find((item) => item.key === chat.pane);
    if (session && pane) openFollowups(pane, session);
  });
  const idlePopup = settingsRow("Idle re-prompting", "", () => {
    const session = sessionOf(chat.pane);
    if (session) openIdle(chat.pane, session);
  });
  const labelsPopup = settingsRow("Labels & instructions", "", () => openSheet(labelsCard));
  popupCard.append(asidesPopup.el, whatPopup.el, notifyPopup.el, followupsPopup.el, idlePopup.el, labelsPopup.el);
  const settingsChanged = () => {
    if (open) renderPopupRows(chat.meta());
  };
  chat.viewBox.addEventListener("mobimux:session-settings", settingsChanged);
  chat.notifyBox.addEventListener("mobimux:session-settings", settingsChanged);

  // ---- open and close: a history entry of its own, so the back gesture returns to the chat ----
  function show() {
    if (open) return;
    open = true;
    rendered = "";
    render();
    renderProject();
    // Built once per opening: its switch and size keep their own state while it is open.
    fill(quickCard, h("h2", null, "Quick controls"), ...chat.quickControls());
    const m = chat.meta();
    if (m?.session_key && !m.sub) chat.loadNotify();
    el.hidden = false;
    body.scrollTop = 0;
    requestAnimationFrame(() => el.classList.add("open"));
    history.pushState({ sessionPage: true }, "");
  }
  function hide() {
    if (!open) return;
    open = false;
    stopProject?.();
    stopProject = null;
    stopProjectInput?.();
    stopProjectInput = null;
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
    close,
    get open() {
      return open;
    },
    /** The chat's meta or the tree changed. */
    changed() {
      if (open) render();
    },
    /** The chat is closing. */
    remove() {
      hide();
      window.removeEventListener("popstate", onPop);
      window.removeEventListener("hashchange", hide);
      chat.viewBox.removeEventListener("mobimux:session-settings", settingsChanged);
      chat.notifyBox.removeEventListener("mobimux:session-settings", settingsChanged);
      el.remove();
    },
  };
}
