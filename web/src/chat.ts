// Chat mode: an agent's conversation as message bubbles, with a composer.

import { conn, type Pending } from "./conn";
import { dialogView, openDialog } from "./dialog";
import { lineDiff } from "./diff";
import { clearable, copyText, h, onLongPress, type RenderedShare, shareRendered, shareText, switchRow, toast } from "./dom";
import { type Attachment, MAX_BYTES, splitAttachments, upload, withAttachments } from "./attach";
import { deleteFile, getFile, putFile } from "./filestore";
import { isImageFile, stripImageMetadata } from "./imagemeta";
import { fillDraft, getDraft, getDraftEdit, getDraftFiles, setDraft, setDraftEdit, setDraftFiles, takeFilled } from "./drafts";
import { asEdit, quoteOf, splitEdit } from "./edits";
import { splitHandsFreePrompt } from "./voiceinput";
import { askFile, linkFiles, sentFileChip, toolFiles, whenSeen } from "./files";
import { changeAgentModel, modelLabel } from "./modelaction";
import { clearNotifications, onSubscriptionChange, PREF_ROWS, prefsSummary, subscription, unsupported } from "./notifications";
import { PROJECT_FOLDER_HINT, projectFolderInput, setProjectFolder } from "./projectfolder";
import {
  sessionFollowups,
  subscribeSessionFollowups,
  syncSessionFollowups,
  updateSessionFollowups,
} from "./sessionstate";
import { type ChatView, sessionViews, setSessionView, setViewDefaults, VIEW_ROWS, viewDefaults, viewOf, viewSummary } from "./chatview";
import { asideIcon, chevronDownIcon, chevronsUpIcon, chevronUpIcon, clipIcon, dotIcon, fileIcon, gearIcon, micIcon, shareIcon, speakerIcon, stopIcon } from "./icons";
import { pathCompletion } from "./pathcomplete";
import { canSpeak, pronounce, speak, speakable, stopSpeaking } from "./speak";
import { canListen, listen, type SpeechSegment } from "./speech";
import { DictationSession, shiftCaret } from "./dictation";
import { canPlayVoiceAudio, VoiceReadPlayer } from "./voiceaudio";
import { ensureMathLoaded, hasLoadedMath, mathExportCss, renderMarkdown, renderSharedMarkdown, whenMathReady } from "./markdown";
import { confirmSheet, menuSheet, openSheet } from "./sheet";
import { DEFAULT_TEXT, previewTextPx, setTextPx, textPx } from "./textsize";
import { ActivityState, typingBubbleMode } from "./activity";
import { agentIcon, currentTree, renameSessionTo, sessionOf } from "./tree";
import { endsWholeSession, sessionPanes } from "./sessionpanes";
import { sessionPage } from "./sessionpage";
import { taskEnd, taskMark, taskNews, taskStopButton } from "./tasks";
import type { Answered, AsideRef, Block, ChatMeta, Ev, Printed, PushPrefs, Queued, ServerMsg, Subagent, Task, Usage } from "./types";
import { compact, fullness, showUsage } from "./usage";
import { handsFree, handsFreeSupported } from "./handsfree";
import { takeShared } from "./share";
import { chooseAsideMode, type AsideMode } from "./asidemode";
import { automationBanner, refreshAutomation } from "./idle";
import { captureFocal, disposeZoomBoxes, type FocalAnchor, keepFocal, zoomBox } from "./zoom";
import { zoomControl, zoomLocked } from "./zoomlock";

/** How long the stop button rests after a tap at most: mobimux waits 8 seconds for the agent to
 * stop. */
const STOP_REST_MS = 10000;

/** A conversation text-size pinch: its starting distance and size, the point to keep under the
 * fingers, and the scroller styles to give back when it ends. */
interface FontPinch {
  d0: number;
  f0: number;
  anchor: FocalAnchor | null;
  mid: { x: number; y: number };
  touchAction: string;
  overflowAnchor: string;
}

/** How long an agent idles after a prompt was delivered before the chat stops waiting for its
 * conversation to show it. */
const DELIVERED_IDLE_MS = 15000;

/** How far below the top of the screen a message jumped to starts, in pixels. */
const LAND_GAP = 8;

/** A swipe from this close to the screen's side is the phone's back gesture, not the chat's. */
const SWIPE_EDGE = 24;
/** How far a finger moves before a swipe is taken as sideways or a scroll. */
const SWIPE_SLOP = 12;
/** How far a swipe goes to reach the home page (right) or the session page (left). */
const SWIPE_GO = 80;
/** Tool calls in a row beyond this many fold into one line. */
const RUN_FOLD = 3;
/** How an aside's first prompt starts, and where its question begins (both written by the server's
 * aside_prompt). */
const ASIDE_PREFIX = "Aside: ";
const QUESTION_MARK = "\n\nQuestion: ";
/** How long the agent shows something in place of its input box before the chat shows it too: * not for a moment's redraw. */
const PANEL_DELAY_MS = 1500;
const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/** Where a chat was left: the turn at the top of the view and how far its top was above it. */
interface ChatAnchor {
  /** The turn's prompt event index; null for the synthetic turn before the first prompt. */
  index: number | null;
  offset: number;
}

/** A chat's scroll position, with a fallback when no turn is at the top. */
interface ChatPosition {
  anchor: ChatAnchor | null;
  bottom: boolean;
  top: number;
}

/** What a chat looked like when it was last opened, and where it was left. */
interface ChatSpot {
  count: number;
  tail: string;
  at: ChatPosition | null;
}

/** Per chat, for reopening it: new content goes to the latest, otherwise back where it was. */
const chatSpots = new Map<string, ChatSpot>();

/** A short mark of an event, to notice a conversation replaced by one of the same length. */
function eventMark(ev: Ev | undefined): string {
  if (!ev) return "";
  const text = JSON.stringify(ev);
  let hash = 2166136261;
  for (let i = 0; i < text.length; i++) {
    hash ^= text.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  return `${ev.k}:${text.length}:${hash >>> 0}`;
}

/** A bubble's timestamp: "2026 Dec 11, 23:55" in the reader's local time. */
function bubbleTime(at: number | undefined): HTMLElement | null {
  if (at === undefined) return null;
  const d = new Date(at);
  if (Number.isNaN(d.getTime())) return null;
  const text = `${d.getFullYear()} ${MONTHS[d.getMonth()]} ${d.getDate()}, ${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
  return h("time", { class: "bubble-time", datetime: d.toISOString() }, text);
}

/** A bubble with its timestamp above it, outside the bubble's box. */
function bubbleWrap(at: number | undefined, bubble: HTMLElement): HTMLElement {
  return h("div", { class: "bubble-wrap" }, bubbleTime(at), bubble);
}
/** A question gone from view and back within this long is the agent redrawing its screen. */
const REDRAW_MS = 3000;
/** The reply a new aside is about, handed to the new-aside page. */
export const NEW_ASIDE_KEY = "mobimux.newAside";
/** What an aside is asked when the user wants a summary of it for the main conversation. */
const SUMMARY_PROMPT = "Summarize this aside in a few sentences, for the main conversation.";

type ResultEv = Extract<Ev, { k: "result" }>;
type ToolEv = Extract<Ev, { k: "tool" }>;

/** One tool call. Its details are built when first opened. */
class ToolCard {
  el: HTMLElement;
  private body: HTMLElement;
  private stat: HTMLElement;
  private subLink: HTMLElement;
  private taskLine: HTMLElement;
  private built = false;
  result: ResultEv | null = null;

  constructor(
    readonly ev: ToolEv,
    private pane: string,
    private scroller: () => HTMLElement,
  ) {
    this.stat = h("span", { class: "tool-stat" }, "…");
    this.subLink = h("span", { class: "tool-sub" });
    this.taskLine = h("div", { class: "tool-task", hidden: true });
    const head = h(
      "button",
      { class: "tool-head", onclick: () => this.toggle() },
      h("span", { class: "tool-name" }, ev.name),
      h("span", { class: "tool-sum" }, ev.summary),
      this.stat,
    );
    this.body = h("div", { class: "tool-body", hidden: true });
    this.el = h("div", { class: "tool" }, head, this.subLink, this.taskLine, this.body);
  }

  setResult(r: ResultEv) {
    this.result = r;
    this.stat.textContent = r.error ? "✗" : "✓";
    this.el.classList.toggle("failed", r.error);
    if (this.built) this.build(true);
  }

  setSubagent(pane: string, s: Subagent | undefined) {
    this.subLink.replaceChildren();
    if (!s) return;
    this.subLink.append(
      h(
        "a",
        { class: `sub-link ${s.done ? "done" : "working"}`, href: `#/chat/${pane}/${s.id}` },
        `${s.done ? "✓" : "◐"} ${s.kind}: ${s.description || "subagent"} ›`,
      ),
    );
  }

  /** The background task this call started: running (with a stop button unless `readOnly`) or
   * how it ended, and what it said last. */
  setTask(pane: string, t: Task | undefined, readOnly: boolean) {
    this.taskLine.replaceChildren();
    this.taskLine.hidden = !t;
    if (!t) return;
    this.taskLine.className = `tool-task ${t.ended ? "done" : "working"}`;
    const said = taskNews(t);
    this.taskLine.append(
      h("span", { class: "task-mark" }, taskMark(t)),
      h("span", { class: "task-news" }, `${t.ended ? taskEnd(t) : `${t.kind} running`}${said && said !== taskEnd(t) ? ` · ${said}` : ""}`),
      !t.ended && !readOnly ? taskStopButton(pane, t) : "",
    );
  }

  private toggle() {
    if (!this.built) this.build(false);
    this.body.hidden = !this.body.hidden;
    this.el.classList.toggle("open", !this.body.hidden);
  }

  private build(rebuild: boolean) {
    if (rebuild) {
      disposeZoomBoxes(this.body);
      this.body.replaceChildren();
    }
    this.built = true;
    const { ev } = this;
    // The files the call names (its path, or paths in its input), as links.
    const files = h("div", { class: "tool-files-slot" });
    this.body.append(files);
    void toolFiles(`${ev.summary}\n${ev.diff?.path ?? ""}\n${ev.input ?? ""}`, this.pane).then((row) => row && files.replaceWith(row));
    if (ev.diff) {
      const pre = h("pre", { class: "diff" });
      for (const l of lineDiff(ev.diff.old, ev.diff.new)) {
        pre.append(h("span", { class: `dl d${l.op === "+" ? "add" : l.op === "-" ? "del" : "ctx"}` }, `${l.op} ${l.text}\n`));
      }
      this.body.append(h("div", { class: "tool-label" }, ev.diff.path), zoomBox(pre, this.scroller));
    } else if (ev.input) {
      this.body.append(zoomBox(h("pre", { class: "tool-input" }, ev.input), this.scroller));
    }
    if (this.result) {
      const text = this.result.text || "(no output)";
      this.body.append(
        h("div", { class: "tool-label" }, this.result.error ? "Error" : "Result"),
        zoomBox(h("pre", { class: `tool-result${this.result.error ? " error" : ""}` }, text), this.scroller),
      );
    }
  }
}

/** Consecutive tool calls. Past a few, only the latest shows until the run is opened. */
class Run {
  el: HTMLElement;
  private head: HTMLButtonElement;
  private body: HTMLElement;
  private n = 0;
  private open = false;

  constructor() {
    this.head = h("button", { class: "run-head", hidden: true, onclick: () => this.toggle() });
    this.body = h("div", { class: "run-body" });
    this.el = h("div", { class: "run" }, this.head, this.body);
  }

  add(card: ToolCard) {
    this.body.append(card.el);
    this.n++;
    this.render();
  }

  private toggle() {
    this.open = !this.open;
    this.render();
  }

  private render() {
    const fold = this.n >= RUN_FOLD;
    this.head.hidden = !fold;
    this.el.classList.toggle("folded", fold && !this.open);
    this.head.textContent = `${this.open ? "▾" : "▸"} ${this.n} tool calls`;
  }
}

/** One of the agent's replies: a bubble and its footer of asides and actions. */
interface Reply {
  index: number;
  text: string;
  el: HTMLElement;
  foot: HTMLElement | null;
  key: string;
}

/** A prompt and everything the agent did in answer, with a footer of asides and actions. Events
 * before the first prompt in view form a turn without a prompt (and without a footer). */
class Turn {
  el: HTMLElement;
  body: HTMLElement;
  foot: HTMLElement | null = null;
  footKey = "";
  events: Ev[] = [];
  /** For a turn whose prompt is before the loaded page: that prompt, and the note saying so. */
  lead: string | null = null;
  note: HTMLElement | null = null;

  constructor(
    /** The prompt's index among the conversation's events, or null for a turn without one. */
    readonly index: number | null,
  ) {
    this.body = h("div", { class: "turn-body" });
    this.el = h("div", { class: "turn" }, this.body);
  }

  /** Whether the turn's own prompt is among its events. */
  get own(): boolean {
    return this.events[0]?.k === "user";
  }

  get prompt(): string {
    const ev = this.events[0];
    return ev?.k === "user" ? ev.text : (this.lead ?? "");
  }

  /** The prompt and the agent's answers, as text to share. */
  text(agent: string): string {
    const lead = !this.own && this.lead ? [`**You:**\n\n${this.lead.trim()}`] : [];
    return lead
      .concat(
        this.events.flatMap((ev) =>
          ev.k === "user"
            ? [`**You:**\n\n${ev.text.trim()}`]
            : ev.k === "answer"
              ? [`**You:**\n\n${answersMarkdown(ev.answers)}`]
              : ev.k === "assistant"
                ? [`**${agent}:**\n\n${ev.text.trim()}`]
                : [],
        ),
      )
      .join("\n\n");
  }

  /** The agent's answers alone. */
  answers(): string {
    return this.events.flatMap((ev) => (ev.k === "assistant" ? [ev.text.trim()] : [])).join("\n\n");
  }
}

/** A label and its body, as one part of a shared reply or turn. */
function sharedPart(label: string, body: HTMLElement): HTMLElement {
  return h("section", null, h("div", null, h("strong", null, `${label}:`)), body);
}

/** The text of a rendered element as the page lays it out: what a text-only share target gets.
 * The element is laid out off screen, then left detached for the caller to use. */
function laidOutText(el: HTMLElement): string {
  // Chromium inserts line breaks around MathML layout boxes in `innerText`; flatten inline `<math>`
  // on a scratch copy so plain-text shares stay on one line while the real HTML keeps `<math>`.
  const target = el.querySelector("math") ? (el.cloneNode(true) as HTMLElement) : el;
  if (target !== el) {
    for (const m of target.querySelectorAll("math")) {
      const flat = (m.textContent ?? "").replace(/\s+/g, " ").trim();
      const block = m.getAttribute("display") === "block" || m.classList.contains("tml-display");
      m.replaceWith(block ? `\n${flat}\n` : flat);
    }
  }
  const host = h(
    "div",
    { style: "position:fixed;left:-10000px;top:0;width:800px;opacity:0;pointer-events:none;", "aria-hidden": "true" },
    target,
  );
  document.body.append(host);
  const text = target.innerText;
  host.remove();
  return text.trim();
}

/** A reply or turn as it is shown, for sharing: the prompt as plain text, and each reply rendered
 * from its Markdown without the chat's controls, so no Markdown marks or zoom buttons come along. */
function sharedReply(agent: string, prompt: string, replies: Reply[]): RenderedShare {
  const html: string[] = [];
  const text: string[] = [];
  const p = prompt.trim();
  if (p) {
    const body = h("div", { style: "white-space: pre-wrap" }, p);
    html.push(sharedPart("You", body).outerHTML);
    text.push(`You:\n${p}`);
  }
  for (const r of replies) {
    const body = renderSharedMarkdown(r.text);
    const words = laidOutText(body);
    html.push(sharedPart(agent, body).outerHTML);
    text.push(`${agent}:\n${words}`);
  }
  const outHtml = html.join("\n");
  return { html: outHtml, text: text.join("\n\n"), css: outHtml.includes("<math") ? mathExportCss() : undefined };
}

/** The user's answers as Markdown: each question quoted, then its answer and note (as the
 * server's export writes them). */
function answersMarkdown(answers: Answered[]): string {
  return answers
    .map((a) => [a.question.trim().split("\n").map((l) => `> ${l}`).join("\n"), a.answer.trim(), ...(a.note ? [`_${a.note.trim()}_`] : [])].join("\n\n"))
    .join("\n\n");
}

export function chatView(root: HTMLElement, pane: string, sub: string | null): () => void {
  /** An agent outside tmux, which another application runs. */
  const outside = pane.startsWith("proc:");
  /** Only read: a subagent's conversation, or an agent outside tmux. */
  const readOnly = sub !== null || outside;
  let meta: ChatMeta | null = null;
  let first = 0;
  let screenMode = false;
  /** The key this chat's session keeps its own view under; null outside tmux, where the switches
   * change the defaults. */
  let viewKey: string | null = sessionOf(pane)?.key ?? null;
  let view: ChatView = viewOf(viewKey);
  /** This chat's memory of where it was and what it had shown when last opened. */
  const spotKey = `${pane}\u0000${sub ?? ""}`;
  let openMode: "latest" | "restore" | null = null;
  let openSettled = false;
  let pendingRestore: { pos: ChatPosition; done: () => void } | null = null;
  const viewBox = h("div", { class: "view-box" });
  const cards = new Map<string, ToolCard>();
  const orphanResults = new Map<string, ResultEv>();

  // ---- layout ----
  const title = h("div", { class: "title" }, "…");
  const subtitle = h("div", { class: "subtitle" });
  const titles = h(
    "button",
    {
      class: "titles tappable",
      title: "Session name and project folder",
      onclick: () => meta && !readOnly && sessionSheet(),
    },
    title,
    subtitle,
  );
  // How full the agent's context is; a tap shows the tokens used.
  let usage: Usage | null = null;
  let usageSheet: ReturnType<typeof showUsage> | null = null;
  const ctxText = h("span", { class: "ctx-text" });
  const ctxFill = h("span", { class: "ctx-fill" });
  const ctxBtn = h(
    "button",
    {
      class: "ctx-btn",
      hidden: true,
      onclick: () => {
        if (!usage) return;
        usageSheet = showUsage(
          usage,
          meta,
          readOnly
            ? undefined
            : {
                compact: () => typeCommand("/compact"),
                changeModel: (onChosen) => {
                  if (!meta?.agent) return;
                  changeAgentModel(pane, meta.agent, onChosen);
                },
              },
        );
      },
    },
    ctxText,
    h("span", { class: "ctx-bar" }, ctxFill),
  );
  const terminalLink = h("a", {
    class: "icon",
    title: "Terminal",
    href: `#/term/${pane}`,
  }, "⌨");
  const header = h(
    "header",
    null,
    h("button", { class: "icon back", title: "Back", onclick: () => goBack() }, "‹"),
    titles,
    ctxBtn,
    h("button", { class: "icon", title: "Session: settings and actions (swipe left)", "aria-label": "Session", onclick: () => page.show() }, gearIcon()),
    outside ? null : terminalLink,
  );

  /** The chat title's popup: the session's name and the project folder Follow-ups uses. */
  function sessionSheet() {
    if (!meta || readOnly) return;
    const sessionKey = meta.session_key;
    const followups =
      sessionKey && meta.followups ? sessionFollowups(sessionKey, meta.followups) : null;
    const canRename = meta.caps?.rename !== false;
    const name = h("input", {
      type: "text",
      value: meta.session,
      autocapitalize: "off",
      autocorrect: "off",
      spellcheck: "false",
      autofocus: true,
      disabled: !canRename,
    }) as HTMLInputElement;
    const project =
      followups && sessionKey
        ? projectFolderInput(followups.project_dir, (dir) =>
            updateSessionFollowups(pane, sessionKey, (c) => setProjectFolder(c, dir)),
          )
        : null;
    const close = openSheet(
      h(
        "form",
        {
          class: "sheet-form",
          onsubmit: (e: Event) => {
            e.preventDefault();
            const current = meta?.session;
            if (!current || !canRename) return;
            close().then(() => renameSessionTo(pane, current, name.value));
          },
        },
        h("h2", null, "Session"),
        h("label", null, "Session name", clearable(name)),
        project ? h("label", null, "Project folder", project.input, project.box) : null,
        followups
          ? h("p", { class: "hint" }, PROJECT_FOLDER_HINT)
          : null,
        h(
          "div",
          { class: "sheet-actions" },
          h("button", { type: "button", onclick: () => close() }, "Cancel"),
          canRename ? h("button", { type: "submit", class: "primary" }, "Save") : null,
        ),
      ),
    );
    if (followups && sessionKey && project) {
      const off = subscribeSessionFollowups(sessionKey, () => {
        if (document.activeElement !== project.input) project.input.value = followups.project_dir;
      });
      void close.done.then(() => {
        off();
        project.stop();
      });
    }
    name.select();
  }
  const asideBar = h("div", { class: "aside-bar", hidden: true });
  const findInput = h("input", { type: "search", placeholder: "Find in this conversation", enterkeyhint: "search", autocapitalize: "off", autocorrect: "off", spellcheck: "false" });
  const findCount = h("span", { class: "find-count" });
  const findEarlier = h("button", { class: "find-earlier", hidden: true, onclick: () => loadOlder() }, "Search earlier");
  const findBar = h(
    "div",
    { class: "findbar", hidden: true },
    clearable(findInput),
    findCount,
    findEarlier,
    h("button", { class: "icon", title: "Earlier match", "aria-label": "Earlier match", onclick: () => stepFind(-1) }, "↑"),
    h("button", { class: "icon", title: "Later match", "aria-label": "Later match", onclick: () => stepFind(1) }, "↓"),
    h("button", { class: "icon", title: "Close", "aria-label": "Close find", onclick: () => closeFind() }, "✕"),
  );
  const earlier = h("button", { class: "earlier", hidden: true, onclick: () => loadOlder() }, "Load earlier messages");
  const list = h("div", { class: "msgs" });
  /** Shown for a conversation with nothing in it yet (an agent just started). */
  const emptyNote = h("p", { class: "chat-empty", hidden: true }, "No messages yet. Send a prompt to start the conversation.");
  /** Whether the conversation has arrived, to tell an empty one from one still loading. */
  let loaded = false;
  const showEmpty = () => (emptyNote.hidden = !loaded || screenMode || next > 0);
  const screenBox = h("div", { class: "screen", hidden: true });
  const pendingBox = h("div", { class: "pending" });
  // The agent is working: its typing dots, with its interrupt beside them. mobimux presses the
  // agent's Esc once, so the button rests until the agent stops (or mobimux gives up waiting).
  let stopTimer = 0;
  /** What the agent is doing in the current turn, for the typing bubble's expansion. */
  const activity = new ActivityState(Boolean(sub));
  let typingOpen = false;
  const stopReady = () => {
    clearTimeout(stopTimer);
    stopBtn.disabled = false;
  };
  const stopBtn = h(
    "button",
    {
      class: "stop",
      title: "Interrupt",
      "aria-label": "Interrupt",
      onclick: () => {
        stopBtn.disabled = true;
        stopTimer = window.setTimeout(stopReady, STOP_REST_MS);
        conn.send({ t: "interrupt", pane });
      },
    },
    "■",
  );
  const typingDots = h(
    "span",
    { class: "typing-dots" },
    h("span", { class: "tdot" }),
    h("span", { class: "tdot" }),
    h("span", { class: "tdot" }),
  );
  const typingText = h("span", { class: "typing-activity", hidden: true });
  const typingOffline = h(
    "span",
    { class: "typing-offline", hidden: true },
    h("span", { class: "dot", "aria-hidden": "true" }),
    h("span", { class: "typing-offline-text" }, "Not connected"),
    h("span", { class: "typing-offline-go", "aria-hidden": "true" }, "Connection status ›"),
  );
  const typingToggle = h(
    "button",
    {
      type: "button",
      class: "bubble typing-toggle",
      "aria-expanded": "false",
      onclick: (e: Event) => {
        e.preventDefault();
        e.stopPropagation();
        if (!conn.online) {
          location.hash = "#/status";
          return;
        }
        typingOpen = !typingOpen;
        renderTyping();
      },
    },
    typingDots,
    typingText,
    typingOffline,
  );
  const typing = h(
    "div",
    { class: "msg agent typing", hidden: true, "aria-label": "The agent is working" },
    typingToggle,
    readOnly ? "" : stopBtn,
  );
  function renderTyping() {
    const mode = typingBubbleMode(conn.online, typingOpen);
    const offline = mode === "offline";
    typingToggle.classList.toggle("offline", offline);
    if (offline) {
      typingToggle.removeAttribute("aria-expanded");
      typingToggle.title = "Connection status";
      typingToggle.setAttribute("aria-label", "Not connected. Open connection status");
      typing.setAttribute("aria-label", "Not connected to mobimux");
      typingDots.hidden = true;
      typingText.hidden = true;
      typingOffline.hidden = false;
      if (!readOnly) stopBtn.hidden = true;
      return;
    }
    const expanded = mode === "activity";
    typingToggle.setAttribute("aria-expanded", String(expanded));
    const label = expanded ? "Hide what the agent is doing" : "Show what the agent is doing";
    typingToggle.title = label;
    typingToggle.setAttribute("aria-label", label);
    typing.setAttribute("aria-label", "The agent is working");
    typingOffline.hidden = true;
    typingDots.hidden = expanded;
    typingText.hidden = !expanded;
    if (expanded) typingText.textContent = activity.current() ?? "Working, nothing to show yet.";
    if (!readOnly) stopBtn.hidden = false;
  }
  renderTyping();
  // Prompts waiting for the agent to finish: after its current turn, so below the typing dots.
  const queueBox = h("div", { class: "pending queue", hidden: true });
  const scroller = h("div", { class: "chat" }, earlier, emptyNote, list, screenBox, pendingBox, typing, queueBox);
  // Jumps: at the top right, to the start of the conversation and to the user's prompt above the
  // screen; at the bottom right, to the start of the message being read and to the latest one.
  const toStart = h("button", { class: "jump", hidden: true, title: "Start of the conversation", "aria-label": "Start of the conversation", onclick: () => jumpToStart() }, chevronsUpIcon());
  const toPrompt = h("button", { class: "jump", hidden: true, title: "Your previous prompt", "aria-label": "Your previous prompt", onclick: () => jumpToPrompt() }, chevronUpIcon());
  const toBottom = h("button", { class: "jump", hidden: true, title: "Latest message", "aria-label": "Latest message", onclick: () => glideToBottom() }, chevronDownIcon());
  const upJumps = h("div", { class: "jumps up" }, toStart, toPrompt);
  const toBubble = h("button", { class: "jump", hidden: true, title: "Start of this message", "aria-label": "Start of this message", onclick: () => jumpToBubble() }, dotIcon());
  const downJumps = h("div", { class: "jumps down" }, toBubble, toBottom);
  const dialogBox = h("div", { class: "dialog", hidden: true });
  const alertBox = h("div", { class: "alert-box", hidden: true });
  const automationBox = h("div", { class: "automation-box", hidden: true });
  const panelBox = h("div", { class: "panel-card", hidden: true });
  const input = h("textarea", { rows: 1, enterkeyhint: "enter" });
  const sendBtn = h("button", { class: "send", title: "Send (hold to queue)", "aria-label": "Send (hold to queue)", onclick: () => void send() }, "➤");
  onLongPress(sendBtn, () => sendChoice());
  const picker = h("input", { type: "file", multiple: true, hidden: true });
  const photoPicker = h("input", { type: "file", accept: "image/*", multiple: true, hidden: true });
  const cameraPicker = h("input", { type: "file", accept: "image/*", capture: "environment", hidden: true });
  function openAttachMenu() {
    if (!matchMedia("(pointer: coarse)").matches) {
      picker.click();
      return;
    }
    const item = (label: string, target: HTMLInputElement) =>
      h("button", {
        class: "menu-item",
        onclick: () => {
          // Open the native picker synchronously inside the tap gesture before popstate closes the sheet.
          void close();
          target.click();
        },
      }, label);
    const close = openSheet(
      h("h2", null, "Attach"),
      h("div", { class: "menu" }, item("Photos", photoPicker), item("Camera", cameraPicker), item("Files", picker)),
    );
  }
  const attachBtn = h("button", { class: "attach", title: "Attach a file or photo", "aria-label": "Attach a file or photo", onclick: () => openAttachMenu() }, clipIcon());
  const filesBox = h("div", { class: "attachments", hidden: true });
  const editBar = h("div", { class: "edit-bar", hidden: true });
  const quickBox = h("div", { class: "quick-prompts", hidden: true, role: "toolbar", "aria-label": "Saved prompts" });
  // The terminal's footer: one line, or every line once tapped.
  const footerBox = h("button", {
    class: "term-footer",
    hidden: true,
    "aria-expanded": "false",
    title: "What the terminal shows below the agent's input box",
    onclick: () => footerBox.setAttribute("aria-expanded", `${footerBox.getAttribute("aria-expanded") !== "true"}`),
  });
  const micBtn = h("button", { class: "mic", title: "Speak", "aria-label": "Speak", "aria-pressed": "false", hidden: !canListen(), onclick: () => toggleMic() }, micIcon());
  const composer = sub
    ? h("div", { class: "composer note" }, "Subagent conversation · ", h("a", { href: `#/chat/${pane}` }, "back to the agent"))
    : outside
    ? h("div", { class: "composer note" }, "View only: another application runs this agent, outside tmux")
    : h("div", { class: "composer" }, attachBtn, picker, photoPicker, cameraPicker, clearable(input), micBtn, sendBtn);
  // Ordinary dictation stays in the composer. Zero-tap hands-free replaces it while enabled.
  const hands = handsFree({
    pane,
    storageKey: `mobimux.handsfree.${pane}`,
    replaceComposer: (on) => {
      composer.hidden = on;
      if (!on) requestAnimationFrame(grow);
    },
    state: () => ({ state: meta?.state ?? "idle", dialog: meta?.dialog ?? null }),
    lastReply: () => {
      const r = [...replies.values()].reduce<Reply | null>((a, r) => (!a || r.index > a.index ? r : a), null);
      const md = r?.el.querySelector<HTMLElement>(".md");
      if (!r || !md) return null;
      const text = speakable(md);
      return text ? { index: r.index, text } : null;
    },
    reading: () => reading !== null,
    stopReading: () => stopReading(),
    send: (text) => {
      conn.prompt(pane, text, sentAfter());
      requestAnimationFrame(scrollToBottom);
    },
    answer: (n, text) => {
      const d = meta?.dialog;
      if (!d) return;
      for (const b of dialogBox.querySelectorAll("button")) b.disabled = true;
      conn.send({ t: "answer", pane, n, sig: d.sig, text });
    },
    nextQuestion: () => {
      const d = meta?.dialog;
      if (d?.nav) conn.send({ t: "dialog_move", pane, sig: d.sig, back: false });
    },
    stop: () => {
      const d = meta?.dialog;
      if (d) conn.send({ t: "dialog_close", pane, sig: d.sig });
      else if (meta?.state === "working") conn.send({ t: "interrupt", pane });
    },
  });
  const completion = readOnly
    ? null
    : pathCompletion(input, { pane }, () => {
        dictation?.syncUserEdit(input.value);
        grow();
        setDraft(pane, input.value);
      });
  root.append(header, findBar, asideBar, h("div", { class: "chat-wrap" }, scroller, upJumps, downJumps), panelBox, dialogBox, automationBox, alertBox, editBar, filesBox, quickBox, ...(completion ? [completion.box] : []), hands.bar, composer, footerBox);
  applyView();

  const scrollerOf = () => scroller;
  const atBottom = () => scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 80;
  /** A long last reply held with its top in view, so it reads from its start: the chat follows
   * the conversation from there as it would from the bottom. Let go when something comes after it
   * (a message, or the typing dots), and when the user scrolls. */
  let parked: HTMLElement | null = null;
  /** New content arrived below while the view was scrolled up: the ↓ jump is filled and pulses. */
  let hasNew = false;
  /** Whether new messages should come into view: the chat is at the bottom, or holds a reply. */
  const following = () => parked !== null || atBottom();
  const scrollToBottom = () => {
    seek = null;
    parked = null;
    hasNew = false;
    stopGlide();
    scroller.scrollTop = scroller.scrollHeight;
    showJumps();
  };
  const glideToBottom = () => {
    seek = null;
    parked = null;
    hasNew = false;
    showJumps();
    glideTo(scroller.scrollHeight);
  };
  /** Shows the conversation's end as it comes in: the start of the last reply, or of a printout
   * after it, when it is too long to fit on the screen and nothing follows it (the agent is done),
   * else the bottom. `glide`
   * eases there; otherwise it is there at once (a chat just opened). */
  function showEnd(glide: boolean, done?: () => void) {
    requestAnimationFrame(() => {
      const reply = typing.hidden ? (lastPrinted ?? lastReply?.el) : null;
      if (reply?.isConnected) {
        const top = scroller.scrollTop + below(reply) - LAND_GAP;
        if (top < scroller.scrollHeight - scroller.clientHeight - 4) {
          parked = reply;
          seek = null;
          if (glide) glideTo(top);
          else {
            stopGlide();
            scroller.scrollTop = top;
            showJumps();
          }
          done?.();
          return;
        }
      }
      scrollToBottom();
      done?.();
    });
  }
  // Each scroll holds the jumps at 60%; after scrolling stops they fade to faint (the
  // `.jumps.idle .jump` transition). `.hold` snaps there without a transition, so repeated scroll
  // events never restart a fade part way.
  let scrolling = false;
  let scrollJumps: number | undefined;
  function wakeJumps() {
    for (const jumps of [upJumps, downJumps]) {
      jumps.classList.add("hold");
      jumps.classList.remove("idle");
    }
  }
  function settleJumps() {
    scrolling = false;
    for (const jumps of [upJumps, downJumps]) {
      jumps.classList.remove("hold");
      jumps.classList.add("idle");
    }
    showJumps();
  }
  function scheduleJumps() {
    clearTimeout(scrollJumps);
    scrollJumps = window.setTimeout(() => {
      scrollJumps = undefined;
      settleJumps();
    }, 150);
  }
  wakeJumps();
  scheduleJumps();
  /** Whether the view was at the bottom as of its latest scroll (a glide's counts once it ends). */
  let pinned = true;
  /** The text-size pinch under way, if any; the size observer must not fight its anchoring. */
  let fontPinch: FontPinch | null = null;
  scroller.addEventListener("scroll", () => {
    if (!glide) pinned = atBottom();
    scrolling = true;
    showJumps();
    wakeJumps();
    scheduleJumps();
  });
  // Things that change size after they are drawn (suggestions above the composer, reply footers,
  // file links, pictures loading, the keyboard) keep the view where it was following: at the
  // bottom, or at the start of a held reply. Read further up, it stays put.
  const sizes = new ResizeObserver(() => {
    if (glide || seek || fontPinch) return;
    if (parked?.isConnected) scroller.scrollTop += below(parked) - LAND_GAP;
    else if (pinned) scroller.scrollTop = scroller.scrollHeight;
    showJumps();
  });
  for (const el of [scroller, ...scroller.children]) sizes.observe(el);

  // ---- jumps glide: quick, but the eye sees which way and how far they went ----
  /** The jump under way: where it started and ends, and when it began. */
  let glide: { from: number; to: number; t0: number; ms: number; raf: number } | null = null;
  /** Scrolls the conversation to `top` in a few hundred milliseconds, easing out; at once where the
   * phone asks for less motion. */
  function glideTo(top: number) {
    stopGlide();
    const to = Math.max(0, Math.min(top, scroller.scrollHeight - scroller.clientHeight));
    const from = scroller.scrollTop;
    if (Math.abs(to - from) < 2 || matchMedia("(prefers-reduced-motion: reduce)").matches) {
      scroller.scrollTop = to;
      return;
    }
    // Longer for further, within a range that still reads as quick.
    const g = { from, to, t0: performance.now(), ms: 220 + Math.min(200, Math.abs(to - from) / 15), raf: 0 };
    const step = (now: number) => {
      const p = Math.min(1, (now - g.t0) / g.ms);
      scroller.scrollTop = g.from + (g.to - g.from) * (1 - (1 - p) ** 3);
      if (p < 1) g.raf = requestAnimationFrame(step);
      else glide = null;
    };
    glide = g;
    g.raf = requestAnimationFrame(step);
  }
  function stopGlide() {
    if (glide) cancelAnimationFrame(glide.raf);
    glide = null;
  }
  /** Ends a jump under way at once, where it was going: a press during one counts from there. */
  function finishGlide() {
    const g = glide;
    stopGlide();
    if (g) scroller.scrollTop = g.to;
  }
  // The user's own scrolling takes over, and lets a held reply go.
  const userScrolls = () => {
    stopGlide();
    parked = null;
  };
  scroller.addEventListener("touchstart", userScrolls, { passive: true });
  scroller.addEventListener("wheel", userScrolls, { passive: true });

  /** What the user said: their prompts, and the commands whose printouts the chat shows. */
  const PROMPTS = ".msg.user, .printed";
  /** Where a jump that needs earlier pages is headed, while they load. */
  let seek: "prompt" | "start" | null = null;
  /** The top of `el` below the top of the conversation's view, in pixels. */
  const below = (el: Element) => el.getBoundingClientRect().top - scroller.getBoundingClientRect().top;
  /** Shows the jumps that lead somewhere: up while there is more above, to a prompt while one
   * is above the screen (the first prompt on the page tells) or earlier pages may hold one, and
   * the bottom-right jumps (• and ↓) only while scrolled up. While scrolling, the visibility stays
   * as it was so buttons don't blink at the thresholds; the scroll listener applies it once
   * scrolling settles. */
  function showJumps() {
    const at = atBottom();
    if (at) hasNew = false;
    toBottom.classList.toggle("new", hasNew && !at);
    if (scrolling) return;
    const top = first === 0 && scroller.scrollTop < 8;
    const firstPrompt = list.querySelector(PROMPTS);
    toStart.hidden = top;
    toPrompt.hidden = !(first > 0 || (firstPrompt && below(firstPrompt) < -4));
    toBottom.hidden = at;
    toBubble.hidden = at || !bubbleAtTop();
  }

  /** The message to go to the start of: the one the top of the screen is in, the one at the top
   * where a jump lands it, or the one below the top when the view is above a message. Read where
   * the top edge, the landing line and the middle meet a reply (at the left) or a prompt (at the
   * right, clear of the up jumps): a few lookups, however long the conversation. A bubble is
   * represented by its wrapper, so the timestamp above it is part of the message's start. */
  function bubbleAtTop(): HTMLElement | null {
    const r = scroller.getBoundingClientRect();
    const messageAt = (x: number, y: number) => {
      const hit = document.elementFromPoint(x, y);
      return hit?.closest<HTMLElement>(".msgs .printed") ?? hit?.closest<HTMLElement>(".bubble-wrap") ?? null;
    };
    for (const x of [r.left + 24, r.right - 90]) {
      const atTop = messageAt(x, r.top + 2);
      if (atTop && below(atTop) < -4) return atTop;
      const atLanding = messageAt(x, r.top + LAND_GAP + 2);
      if (atLanding) {
        const top = below(atLanding);
        if (top >= -4 && top < LAND_GAP + 4) return atLanding;
      }
      const belowTop = messageAt(x, r.top + r.height / 2);
      if (belowTop) return belowTop;
    }
    // Above the first message, which may be shorter than half the view.
    const first = list.querySelector<HTMLElement>(".bubble-wrap, .msgs .printed");
    return first && below(first) >= -4 ? first : null;
  }

  /** Scrolls to the start of the message being read. */
  function jumpToBubble() {
    // A press at the same start may not scroll, so wake the button here as well: every press
    // brings it back to 60% and starts its fade again.
    wakeJumps();
    scheduleJumps();
    finishGlide();
    const b = bubbleAtTop();
    if (b) land(b);
    showJumps();
  }

  /** Scrolls `el` to the top of the screen. The up jumps may lie over the end of its first line:
   * they sit at the right edge and fade to faint, so the whole screen goes to reading. */
  function land(el: Element) {
    glideTo(scroller.scrollTop + below(el) - LAND_GAP);
  }

  /** The rendered turn for an anchor: a prompt's turn, or the synthetic one before the first. */
  function findTurn(index: number | null): HTMLElement | null {
    if (index === null) return syntheticTurn?.el.isConnected ? syntheticTurn.el : null;
    const t = turns.get(index);
    return t?.el.isConnected ? t.el : null;
  }

  /** Puts a turn's top where it was when the chat was left. */
  function placeTurn(el: HTMLElement, offset: number) {
    const now = el.getBoundingClientRect().top - scroller.getBoundingClientRect().top;
    scroller.scrollTop += now - offset;
    showJumps();
  }

  /** The turn at the top of the view now, for reopening it here. */
  function capturePosition(): ChatPosition {
    const r = scroller.getBoundingClientRect();
    let anchor: ChatAnchor | null = null;
    for (const x of [r.left + 24, r.left + r.width / 2, r.right - 90]) {
      const el = document.elementFromPoint(x, r.top + 3)?.closest<HTMLElement>(".turn");
      if (!el || !list.contains(el)) continue;
      const turn = turnOf.get(el);
      if (!turn) continue;
      anchor = { index: turn.index, offset: el.getBoundingClientRect().top - r.top };
      break;
    }
    return { anchor, bottom: atBottom(), top: scroller.scrollTop };
  }

  /** Restores a saved position, loading earlier pages until its turn is present. */
  function restorePosition(pos: ChatPosition, done: () => void) {
    const anchor = pos.anchor;
    if (!anchor) {
      if (pos.bottom) scrollToBottom();
      else scroller.scrollTop = pos.top;
      showJumps();
      done();
      return;
    }
    const el = findTurn(anchor.index);
    if (el) {
      placeTurn(el, anchor.offset);
      done();
      return;
    }
    if (first === 0) {
      if (pos.bottom) scrollToBottom();
      else scroller.scrollTop = pos.top;
      showJumps();
      done();
      return;
    }
    pendingRestore = { pos, done };
    loadOlder();
  }

  /** Scrolls to the user's nearest prompt above the screen, loading earlier pages until one is. */
  function jumpToPrompt() {
    finishGlide();
    let target: Element | null = null;
    for (const p of list.querySelectorAll(PROMPTS)) {
      if (below(p) >= -4) break;
      target = p;
    }
    if (target) {
      seek = null;
      land(target);
    } else if (first > 0) {
      seek = "prompt";
      loadOlder();
    } else seek = null;
    showJumps();
  }

  /** Scrolls to the very start of the conversation, loading every earlier page first. */
  function jumpToStart() {
    finishGlide();
    if (first > 0) {
      seek = "start";
      toStart.classList.add("busy");
      loadOlder();
      return;
    }
    seek = null;
    toStart.classList.remove("busy");
    glideTo(0);
  }

  // ---- events ----
  const subagentFor = (toolId: string) => meta?.agent?.subagents.find((s) => s.tool_use_id === toolId);
  const taskFor = (toolId: string) => meta?.agent?.tasks.find((t) => t.tool_use_id === toolId);

  /** Turns by their prompt's event index, for their footers, and by element. */
  const turns = new Map<number, Turn>();
  const turnOf = new WeakMap<Element, Turn>();
  /** The turn before the first prompt, which has no index of its own. */
  let syntheticTurn: Turn | null = null;
  /** The agent's replies in view, by event index, each with its footer. */
  const replies = new Map<number, Reply>();
  /** The reply that is the conversation's last event, if the last event is a reply. */
  let lastReply: Reply | null = null;
  /** The printout card that ends the conversation, if one does: shown from its start as a reply
   * would be. */
  let lastPrinted: HTMLElement | null = null;

  /** In an aside: whether its own first question has been shown; earlier turns are context. */
  let asideBegun = false;

  /** An aside's first prompt: its last quote and question, without the instructions. */
  function asideQuestion(text: string, when: number | undefined): HTMLElement | null {
    const at = text.indexOf(QUESTION_MARK);
    if (!text.startsWith(ASIDE_PREFIX) || at < 0) return null;
    const lines = text.slice(0, at).split("\n");
    let start = lines.length;
    while (start > 0 && lines[start - 1].startsWith("> ")) start--;
    const quoted = lines
      .slice(start)
      .map((l) => l.slice(2))
      .join("\n");
    return h(
      "div",
      { class: "msg user" },
      bubbleWrap(
        when,
        h("div", { class: "bubble" }, h("div", { class: "aside-about" }, "Aside about"), h("blockquote", { class: "turn-quote" }, renderMarkdown(quoted, scrollerOf)), text.slice(at + QUESTION_MARK.length)),
      ),
    );
  }

  class Renderer {
    private run: Run | null = null;
    turn: Turn | null = null;
    /** `older`: renders a page before what is shown. */
    constructor(
      private target: HTMLElement,
      private older = false,
    ) {}

    private startTurn(index: number | null, ev?: Ev): Turn {
      const t = new Turn(index);
      turnOf.set(t.el, t);
      if (index === null && !this.older) syntheticTurn = t;
      if (meta?.aside) {
        const first = ev?.k === "user" && ev.text.startsWith(ASIDE_PREFIX);
        if (first && !this.older) asideBegun = true;
        t.el.classList.toggle("forked", this.older ? !first && asideBegun : !asideBegun);
      }
      const prev = this.turn;
      this.turn = t;
      this.run = null;
      this.target.append(t.el);
      if (index !== null) {
        turns.set(index, t);
        if (!readOnly) renderFoot(t);
      }
      // The turn before is no longer the one in progress.
      if (prev && !readOnly) renderFoot(prev);
      return t;
    }

    /** Starts the page inside a turn whose prompt came earlier. */
    continueTurn(lead: { index: number; text: string }) {
      const t = this.startTurn(lead.index);
      t.lead = lead.text;
      t.note = h(
        "button",
        { class: "turn-lead", title: "Load the start of this turn", onclick: () => loadOlder() },
        "↑ This turn began with: ",
        h("span", { class: "turn-lead-text" }, lead.text.replace(/\s+/g, " ").slice(0, 200)),
      );
      t.body.append(t.note);
      if (!readOnly) renderFoot(t);
    }

    add(ev: Ev, index: number) {
      const turn = ev.k === "user" ? this.startTurn(index, ev) : (this.turn ?? this.startTurn(null));
      turn.events.push(ev);
      const body = turn.body;
      switch (ev.k) {
        case "result": {
          const card = cards.get(ev.id);
          if (card) card.setResult(ev);
          else orphanResults.set(ev.id, ev);
          return;
        }
        case "tool": {
          const card = new ToolCard(ev, pane, scrollerOf);
          cards.set(ev.id, card);
          const r = orphanResults.get(ev.id);
          if (r) {
            card.setResult(r);
            orphanResults.delete(ev.id);
          }
          card.setSubagent(pane, subagentFor(ev.id));
          card.setTask(pane, taskFor(ev.id), readOnly);
          if (!this.run || body.lastElementChild !== this.run.el) {
            this.run = new Run();
            body.append(this.run.el);
          }
          this.run.add(card);
          return;
        }
        case "user":
          body.append((meta?.aside && asideQuestion(ev.text, ev.at)) || promptBubble(ev.text, ev.at));
          return;
        case "answer":
          body.append(answerBubble(ev.answers, ev.at));
          return;
        case "assistant": {
          const md = renderMarkdown(ev.text, scrollerOf);
          const bubble = h("div", { class: "bubble" }, md);
          const r: Reply = { index, text: ev.text, el: h("div", { class: "msg agent" }, bubbleWrap(ev.at, bubble)), foot: null, key: "" };
          whenSeen(r.el, () => void linkFiles(md, bubble, pane));
          body.append(r.el);
          replies.set(index, r);
          if (!readOnly) renderReplyFoot(r);
          return;
        }
        case "thinking":
          body.append(h("details", { class: "thinking" }, h("summary", null, "Thinking"), h("div", { class: "thinking-text" }, ev.text)));
          return;
        case "status":
          body.append(h("div", { class: "status" }, ev.text));
          return;
        case "note":
          body.append(h("div", { class: "status note" }, h("span", { class: "note-from" }, `[${ev.from}]`), " ", ev.text));
          return;
        case "error":
          body.append(h("div", { class: "agent-error", role: "alert" }, h("span", { class: "agent-error-mark", "aria-hidden": "true" }, "⚠"), h("span", null, ev.text)));
          return;
      }
    }
  }

  // ---- turn footers: asides about the turn, and what can be done with it ----
  const agentName = () => meta?.agent?.kind ?? "agent";
  /** What the turn's footer says about it: in progress, done or stopped by an error, and how many
   * tool calls. */
  function turnState(t: Turn): string {
    const live = t === tail.turn ? meta?.state : "idle";
    // A turn that ended on a failed request did not finish (a retry that worked comes after it).
    const failed = t.events.at(-1)?.k === "error";
    const state = live === "working" ? "● working" : live === "asking" ? "⚠ needs you" : failed ? "✕ stopped by an error" : "✓ done";
    const tools = t.own ? t.events.filter((e) => e.k === "tool").length : 0;
    return tools ? `${state} · ${tools} tool call${tools === 1 ? "" : "s"}` : state;
  }

  /** A turn's footer: whether it is in progress or done, and how many tool calls it made. */
  function renderFoot(t: Turn) {
    if (t.index === null) return;
    const state = turnState(t);
    if (t.foot && state === t.footKey) return;
    t.footKey = state;
    const foot = h(
      "div",
      { class: "turn-foot" },
      h("div", { class: "turn-status" }, h("span", { class: `turn-state ${state.startsWith("●") ? "working" : ""}` }, state)),
    );
    if (t.foot) t.foot.replaceWith(foot);
    else t.el.append(foot);
    t.foot = foot;
  }

  /** The asides about a reply: those at its index, and those at an earlier event of its turn
   * with no reply in view between (an aside about a turn's prompt belongs to its first reply). */
  function asidesOf(r: Reply): AsideRef[] {
    return (meta?.asides ?? []).filter((a) => {
      if (a.at > r.index) return false;
      for (let i = a.at; i < r.index; i++) if (replies.has(i) || (i > a.at && turns.has(i))) return false;
      return true;
    });
  }

  /** A reply's footer: its asides, and asking about or sharing it. */
  function renderReplyFoot(r: Reply) {
    const asides = asidesOf(r);
    const canAside = meta?.caps?.asides !== false && meta?.source === "transcript" && !meta.aside;
    const key = JSON.stringify([asides, canAside]);
    if (r.foot && key === r.key) return;
    r.key = key;
    const foot = h(
      "div",
      { class: "reply-foot" },
      h("div", { class: "reply-asides" }, ...asides.map(asideChip)),
      h(
        "div",
        { class: "turn-actions" },
        canAside
          ? (() => {
              const button = h("button", { class: "turn-btn icon-btn", title: "Aside: ask about this reply without steering the conversation (hold for modes)", "aria-label": "Aside", onclick: () => openAside(r, asides) }, asideIcon());
              onLongPress(button, () => chooseAsideMode((mode) => startAside(r, mode)));
              return button;
            })()
          : null,
        canReadAloud() ? readButton(r) : null,
        h("button", { class: "turn-btn icon-btn", title: "Share this reply and its prompt", "aria-label": "Share", onclick: () => shareReply(r) }, shareIcon()),
      ),
    );
    if (r.foot) r.foot.replaceWith(foot);
    else r.el.after(foot);
    r.foot = foot;
  }

  /** The reply being read aloud, if any. */
  let reading: Reply | null = null;
  let readSeq = 0;
  let activeReadId = 0;
  let activeReadPlayer: VoiceReadPlayer | null = null;
  let activeReadFallbackText = "";

  const localReadAvailable = () => Boolean(conn.online && !conn.locked && currentTree()?.voice?.ready && canPlayVoiceAudio());
  const canReadAloud = () => Boolean((currentTree()?.voice?.ready && canPlayVoiceAudio()) || canSpeak());

  function stopReading(notifyServer = true) {
    const hadLocal = activeReadId !== 0;
    activeReadId = 0;
    activeReadFallbackText = "";
    activeReadPlayer?.stop();
    activeReadPlayer = null;
    if (hadLocal && notifyServer) conn.send({ t: "voice_read_stop" });
    stopSpeaking();
    const prev = reading;
    reading = null;
    if (prev) refreshRead(prev);
  }

  function startBrowserRead(r: Reply, text: string) {
    speak(text, (problem) => {
      if (reading === r) reading = null;
      refreshRead(r);
      if (problem) toast(problem, "error");
    });
  }

  /** Reads a reply aloud using the local TTS model when plumbed, else browser speech. */
  function readButton(r: Reply): HTMLElement {
    const on = reading === r;
    return h(
      "button",
      {
        class: `turn-btn icon-btn read-btn${on ? " on" : ""}`,
        title: on ? "Stop reading" : "Read this reply aloud",
        "aria-label": on ? "Stop reading" : "Read aloud",
        onclick: () => {
          if (reading === r) return stopReading();
          const md = r.el.querySelector<HTMLElement>(".md");
          if (!md) return;
          const text = speakable(md);
          if (!text) return;
          if (hands.on) hands.pause();
          stopReading();
          reading = r;
          refreshRead(r);
          if (localReadAvailable()) {
            const spoken = pronounce(text);
            if (!spoken) {
              reading = null;
              refreshRead(r);
              return;
            }
            const id = ++readSeq;
            activeReadId = id;
            activeReadFallbackText = text;
            const player = new VoiceReadPlayer(() => {
              if (activeReadId !== id) return;
              activeReadId = 0;
              activeReadPlayer = null;
              activeReadFallbackText = "";
              if (reading === r) {
                reading = null;
                refreshRead(r);
              }
            });
            // Create and resume the AudioContext inside this click so mobile browsers allow playback.
            player.unlock();
            activeReadPlayer = player;
            conn.send({ t: "voice_read", id, text: spoken });
            return;
          }
          if (!canSpeak()) {
            reading = null;
            refreshRead(r);
            toast(conn.online ? "Cannot read aloud in this browser" : "Offline — local voice is unavailable", "error");
            return;
          }
          startBrowserRead(r, text);
        },
      },
      on ? stopIcon() : speakerIcon(),
    );
  }

  function refreshRead(r: Reply) {
    r.foot?.querySelector(".read-btn")?.replaceWith(readButton(r));
  }

  function asideChip(a: AsideRef): HTMLElement {
    const mark = a.state === "working" ? "…" : a.unread ? "●" : "✓";
    const note = a.state === "working" ? "thinking" : a.state === "asking" ? "needs you" : a.unread ? "new reply" : "read";
    return h(
      "a",
      { class: `aside-chip${a.unread ? " unread" : ""}${a.state === "working" ? " working" : ""}`, href: `#/chat/${a.pane}` },
      h("span", { class: "aside-mark" }, mark),
      h("span", { class: "aside-q" }, a.question),
      h("span", { class: "aside-note" }, note),
    );
  }

  /** Shares a reply with the prompt it answered, as rendered rather than as Markdown source; in a
   * turn with earlier replies, asks whether to share the turn up to this reply instead. */
  function shareReply(r: Reply) {
    const t = turnOf.get(r.el.closest(".turn") ?? r.el);
    const agent = agentName();
    const prompt = t?.prompt ?? "";
    const sendShare = (title: string, items: Reply[], fileName: string) => {
      // Keep the common path synchronous so mobile browsers preserve user activation for Web Share;
      // only await when Temml or its MathML stylesheet is not yet loaded for a shared reply.
      const needsMath = items.some((x) => x.el.querySelector(".math-pending, math"));
      if (needsMath && (!hasLoadedMath() || !mathExportCss())) {
        void ensureMathLoaded().then(() => shareRendered(title, sharedReply(agent, prompt, items), fileName));
        return;
      }
      void shareRendered(title, sharedReply(agent, prompt, items), fileName);
    };
    const one = () => sendShare("A reply from mobimux", [r], "reply.html");
    const turnEl = r.el.closest(".turn");
    const before = [...replies.values()].filter((x) => x.index <= r.index && x.el.closest(".turn") === turnEl).sort((x, y) => x.index - y.index);
    if (before.length < 2) {
      one();
      return;
    }
    menuSheet("Share", [
      { label: "This reply and its prompt", run: one },
      { label: `The turn up to here (${before.length} replies)`, run: () => sendShare("A turn from mobimux", before, "turn.html") },
    ]);
  }

  /** Opens the reply's aside thread: its latest aside, or a new one to ask the first question in. */
  function openAside(r: Reply, asides: AsideRef[]) {
    const latest = asides.at(-1);
    if (latest) location.hash = `#/chat/${latest.pane}`;
    else startAside(r);
  }

  /** Opens the page that asks a new aside's first question about reply `r`. */
  function startAside(r: Reply, mode: AsideMode = "turn") {
    const prompt = turnOf.get(r.el.closest(".turn") ?? r.el)?.prompt ?? "";
    sessionStorage.setItem(NEW_ASIDE_KEY, JSON.stringify({ pane, at: r.index, prompt, reply: r.text, session: meta?.session ?? "", mode }));
    location.hash = `#/aside/${pane}/${r.index}`;
  }


  // ---- the session page's quick controls and What to show popup ----

  function applyView() {
    scroller.classList.toggle("hide-thinking", !view.thinking);
    scroller.classList.toggle("hide-tools", !view.tools);
    scroller.classList.toggle("hide-notes", !view.notes);
    renderFooter();
  }

  function renderFooter() {
    const lines = !readOnly && !screenMode && view.footer ? (meta?.footer ?? []) : [];
    footerBox.hidden = !lines.length;
    footerBox.replaceChildren(...lines.map((l) => h("span", { class: "term-footer-line" }, l)));
  }

  /** Has the chat follow its session's view as it is now, after a change here or elsewhere. */
  function refreshView() {
    view = viewOf(viewKey);
    applyView();
    renderViewControls();
  }

  /** The popup's switches: the session's own view, or the defaults while it follows them. */
  function renderViewControls() {
    const key = viewKey;
    const defaults = viewDefaults();
    const own = key ? sessionViews().has(key) : false;
    const set = (k: keyof ChatView) => (v: boolean) => {
      const next = { ...view, [k]: v };
      if (key) setSessionView(key, next);
      else setViewDefaults(next);
      refreshView();
    };
    viewBox.replaceChildren(
      h("p", { class: "hint" }, !key ? "Not in tmux: these change the defaults in Settings." : own ? "This session has its own settings." : "This session follows the default from Settings."),
      h(
        "div",
        { class: "switch-list" },
        ...VIEW_ROWS.filter((r) => !r.typed || !readOnly).map((r) => switchRow(r.label, r.hint, view[r.key], false, set(r.key), !!key && view[r.key] !== defaults[r.key])),
      ),
    );
    viewBox.dispatchEvent(new Event("mobimux:session-settings"));
  }

  /** The session page's always-visible text-size and hands-free controls. */
  function quickControls(): Node[] {
    const size = h("span", { class: "font-size", "data-text-size": "" }, `${textPx()}px`);
    const setSize = (px: number) => {
      size.textContent = `${setTextPx(px)}px`;
      grow();
    };
    const hfHint = h("div", { class: "hint" });
    const hfBtn = h(
      "button",
      {
        type: "button",
        class: `hands-trigger${hands.on ? " on" : ""}`,
        "aria-label": hands.on ? "Turn off hands-free" : "Start hands-free",
        "aria-pressed": `${hands.on}`,
        title: hands.on ? "Turn off hands-free" : "Start hands-free",
      },
      micIcon(),
    ) as HTMLButtonElement;
    const syncHf = () => {
      const hfAvailable = handsFreeSupported();
      const localVoiceOn = Boolean(currentTree()?.voice?.ready);
      hfBtn.disabled = !hfAvailable;
      hfBtn.classList.toggle("on", hands.on);
      hfBtn.replaceChildren(hands.on ? stopIcon() : micIcon());
      hfBtn.setAttribute("aria-label", hands.on ? "Turn off hands-free" : "Start hands-free");
      hfBtn.setAttribute("aria-pressed", `${hands.on}`);
      hfBtn.title = hands.on ? "Turn off hands-free" : "Start hands-free";
      hfHint.textContent = !hfAvailable
        ? "This browser cannot speak or listen"
        : hands.on
          ? "Active — tap stop to turn off"
          : localVoiceOn
            ? "Uses your local voice concierge for low-latency conversation"
            : "Reads each new reply aloud, then listens for your answer and sends it";
    };
    syncHf();
    const triggerHandsFree = () => {
      if (!handsFreeSupported()) return;
      if (!hands.on) {
        const closeConfirm = openSheet(
          h("h2", null, "Start hands-free?"),
          h(
            "p",
            { class: "sheet-text" },
            "Hands-free listens continuously, sends spoken prompts after a pause, and reads replies aloud. Say “stop hands free” any time to turn it off.",
          ),
          h(
            "div",
            { class: "sheet-actions" },
            h("button", { onclick: () => closeConfirm() }, "Cancel"),
            h(
              "button",
              {
                class: "primary",
                onclick: () => {
                  // Start inside this tap so mobile browsers unlock microphone and speech immediately.
                  hands.set(true);
                  syncHf();
                  void closeConfirm().then(() => page.close());
                },
              },
              "Start",
            ),
          ),
        );
      } else {
        confirmSheet(
          "Turn off hands-free?",
          "Stop listening and return to the normal message composer?",
          "Turn off",
          () => {
            hands.set(false);
            syncHf();
          },
        );
      }
    };
    hfBtn.addEventListener("click", (e) => {
      e.stopPropagation();
      triggerHandsFree();
    });
    const hfRow = readOnly
      ? null
      : h(
          "div",
          {
            class: `switch-row hands-row${handsFreeSupported() ? "" : " off"}`,
            onclick: triggerHandsFree,
          },
          h("span", { class: "switch-text" }, h("div", null, "Hands-free"), hfHint),
          hfBtn,
        );
    return [
      h("h3", { class: "sheet-sub" }, "Text size"),
      h(
        "div",
        { class: "fontbar inline" },
        zoomControl(h("button", { title: "Smaller text", onclick: () => setSize(textPx() - 1) }, "A−")),
        size,
        zoomControl(h("button", { title: "Larger text", onclick: () => setSize(textPx() + 1) }, "A+")),
        zoomControl(h("button", { title: `Default size (${DEFAULT_TEXT}px)`, onclick: () => setSize(DEFAULT_TEXT) }, "Reset")),
      ),
      h("p", { class: "hint" }, "For this device, chat and every other page. Pinch a page with two fingers; the conversation has its own pinch."),
      hfRow ? h("div", { class: "switch-list" }, hfRow) : null,
    ].filter((x) => x !== null);
  }

  /** The What to show popup's session-specific switches. */
  function viewControls(): Node[] {
    refreshView();
    return [viewBox];
  }

  function currentViewSummary(): { text: string; differs: boolean } {
    const defaults = viewDefaults();
    const own = !!viewKey && sessionViews().has(viewKey);
    return {
      text: viewSummary(view),
      differs: own && VIEW_ROWS.some((row) => view[row.key] !== defaults[row.key]),
    };
  }

  // ---- this session's notifications: the phone's defaults, or settings of its own ----
  /** This phone's notification settings; null when notifications are off on it, undefined while
   * unknown. */
  let push: { endpoint: string; prefs: PushPrefs; sessions: Record<string, PushPrefs> } | null | undefined;
  let pushEndpoint: string | null = null;
  let notifySeq = 0;
  const notifyBox = h("div", { class: "notify-box" });

  async function loadNotify() {
    const seq = ++notifySeq;
    renderNotify();
    const sub = unsupported() ? null : await subscription().catch(() => null);
    if (seq !== notifySeq || filesClosed) return;
    pushEndpoint = sub?.endpoint ?? null;
    if (pushEndpoint) conn.send({ t: "push_get", endpoint: pushEndpoint });
    else {
      push = null;
      renderNotify();
    }
  }

  function notificationSummary(): string {
    if (push === undefined) return "Loading…";
    if (push === null) return "Off on this phone";
    const key = meta?.sub ? null : meta?.session_key;
    const own = key ? push.sessions[key] : null;
    return own ? `≠ default · ${prefsSummary(own, "agent")}` : prefsSummary(push.prefs, "agent");
  }

  function renderNotify() {
    const key = meta?.sub ? null : meta?.session_key;
    const head = h("h3", { class: "sheet-sub" }, "Notifications");
    if (!key) notifyBox.replaceChildren();
    else if (push === undefined) notifyBox.replaceChildren(head, h("p", { class: "hint" }, "Loading…"));
    else if (push === null) {
      notifyBox.replaceChildren(head, h("p", { class: "hint" }, "Notifications are off on this phone. ", h("a", { href: "#/settings" }, "Turn them on in Settings"), "."));
    } else {
      const { endpoint, prefs, sessions } = push;
      const own = sessions[key];
      const shown = own ?? prefs;
      const set = (k: keyof PushPrefs) => (v: boolean) => conn.send({ t: "push_session", endpoint, session: key, prefs: { ...shown, [k]: v } });
      notifyBox.replaceChildren(
        head,
        h("p", { class: "hint" }, own ? "This session has its own settings." : "This session follows the default from Settings."),
        h("div", { class: "switch-list" }, ...PREF_ROWS.map(([k, label, hint]) => switchRow(label, hint, shown[k], false, set(k), shown[k] !== prefs[k]))),
      );
    }
    notifyBox.dispatchEvent(new Event("mobimux:session-settings"));
  }

  // The session page, slid in by a swipe left or the ⚙ button.
  const page = sessionPage({
    pane,
    readOnly,
    outside,
    meta: () => meta,
    newAside: () => {
      const latest = [...replies.values()].reduce<Reply | null>((a, r) => (!a || r.index > a.index ? r : a), null);
      return latest ? (mode: AsideMode = "turn") => startAside(latest, mode) : null;
    },
    fillInstructions,
    typeCommand,
    shareConversation: () => conn.send({ t: "export" }),
    openFind,
    viewFile: () => askFile(pane),
    quickControls,
    viewControls,
    viewBox,
    viewSummary: currentViewSummary,
    notificationSummary,
    endSession,
    notifyBox,
    loadNotify: () => void loadNotify(),
  });

  /** Types one of the agent's own commands, as a prompt. */
  function typeCommand(command: string) {
    conn.prompt(pane, command, sentAfter());
    requestAnimationFrame(scrollToBottom);
  }

  // Find: highlights every match in what is loaded and visible, newest first.
  let found: Range[] = [];
  let foundAt = -1;
  let findTimer = 0;
  findInput.addEventListener("input", () => {
    clearTimeout(findTimer);
    findTimer = window.setTimeout(() => runFind(true), 150);
  });
  findInput.addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      e.preventDefault();
      stepFind(e.shiftKey ? 1 : -1);
    } else if (e.key === "Escape") closeFind();
  });

  function openFind() {
    findBar.hidden = false;
    findInput.focus();
    findInput.select();
    if (findInput.value) runFind(true);
  }

  function closeFind() {
    findBar.hidden = true;
    found = [];
    CSS.highlights?.delete("find");
    CSS.highlights?.delete("find-now");
  }

  /** Looks for the query again. `fresh`: start from the newest match; otherwise keep the place. */
  function runFind(fresh: boolean) {
    const q = findInput.value.trim().toLowerCase();
    const keep = found[foundAt];
    found = [];
    if (q) {
      const walk = document.createTreeWalker(list, NodeFilter.SHOW_TEXT);
      for (let n = walk.nextNode(); n; n = walk.nextNode()) {
        const text = (n.textContent ?? "").toLowerCase();
        if (!text.includes(q) || !n.parentElement?.checkVisibility()) continue;
        for (let i = text.indexOf(q); i >= 0; i = text.indexOf(q, i + q.length)) {
          const r = document.createRange();
          r.setStart(n, i);
          r.setEnd(n, i + q.length);
          found.push(r);
        }
      }
    }
    const kept = keep && !fresh ? found.findIndex((r) => r.compareBoundaryPoints(Range.START_TO_START, keep) === 0) : -1;
    foundAt = kept >= 0 ? kept : found.length - 1;
    findEarlier.hidden = !q || first === 0;
    showFind();
  }

  function stepFind(by: number) {
    if (!found.length) return;
    foundAt = (foundAt + by + found.length) % found.length;
    showFind();
  }

  function showFind() {
    const q = findInput.value.trim();
    findCount.textContent = q ? (found.length ? `${foundAt + 1}/${found.length}` : "none") : "";
    if (!CSS.highlights) return;
    CSS.highlights.set("find", new Highlight(...found));
    const now = found[foundAt];
    if (now) {
      CSS.highlights.set("find-now", new Highlight(now));
      now.startContainer.parentElement?.scrollIntoView({ block: "center" });
    } else CSS.highlights.delete("find-now");
  }

  const tail = new Renderer(list);

  /** Serializes hands-free reply narration if a first math chunk is still hydrating. */
  let pendingHands: Promise<void> | null = null;
  let resetGen = 0;
  /** The index the next appended event will have. */
  let next = 0;
  /** What the user said in the conversation by index, to tell a delivered prompt when it is there:
   * their messages, and their answers to the agent's questions (text typed while it asks one is
   * its answer). */
  const said = new Map<number, string>();
  const hear = (ev: Ev, index: number) => {
    if (ev.k === "user") said.set(index, ev.text);
    else if (ev.k === "answer") said.set(index, ev.answers.flatMap((a) => [a.answer, a.note ?? ""]).join("\n"));
  };
  /** Where a prompt sent now will show up: at the conversation's next index or later. Unknown
   * before the conversation has loaded, and in a subagent's (whose indices are its own). */
  const sentAfter = () => (loaded && !sub ? next : undefined);

  function reset(
    start: number,
    events: Ev[],
    lead: { index: number; text: string } | null,
    final: boolean,
  ) {
    const wasOpen = openMode !== null;
    const keep = wasOpen && !following() ? capturePosition() : null;
    pendingRestore = null;
    resetGen++;
    activity.onReset(events);
    disposeZoomBoxes(list);
    list.replaceChildren();
    cards.clear();
    orphanResults.clear();
    turns.clear();
    syntheticTurn = null;
    replies.clear();
    tail.turn = null;
    asideBegun = false;
    said.clear();
    printedCards.clear();
    lastPrinted = null;
    first = start;
    next = start;
    if (lead && events[0]?.k !== "user") tail.continueTurn(lead);
    for (const ev of events) {
      hear(ev, next);
      tail.add(ev, next++);
    }
    lastReply = events.at(-1)?.k === "assistant" ? (replies.get(next - 1) ?? null) : null;
    settleDelivered();
    // Footers were drawn as their turns began: the last one now knows how its turn went.
    if (!readOnly) for (const t of turns.values()) renderFoot(t);
    earlier.hidden = first === 0;
    toStart.classList.remove("busy");
    loaded = true;
    const latestReplyIdx = [...replies.values()].reduce((max, r) => Math.max(max, r.index), -1);
    hands.syncCursor(latestReplyIdx, !wasOpen);
    renderPrinted();
    showEmpty();
    if (!wasOpen) {
      // A hosted conversation arrives a page at a time: wait for its last page before deciding
      // where the reopened chat belongs.
      if (!final) {
        showEnd(false);
        renderTyping();
        if (!readOnly) markSeen();
        return;
      }
      const count = start + events.length;
      const tail = eventMark(events[events.length - 1]);
      const previous = chatSpots.get(spotKey);
      const isNew = !previous || count !== previous.count || tail !== previous.tail;
      chatSpots.set(spotKey, { count, tail, at: previous?.at ?? null });
      if (isNew || !previous?.at) {
        openMode = "latest";
        showEnd(false, () => (openSettled = true));
      } else {
        openMode = "restore";
        restorePosition(previous.at, () => (openSettled = true));
      }
    } else if (!final) {
      showEnd(false);
    } else if (keep) {
      // A reset while the chat is open (a branch or a reconnect): keep the reader's place unless
      // they were following the end.
      restorePosition(keep, () => (openSettled = true));
    } else {
      showEnd(false);
    }
    renderTyping();
    if (!readOnly) markSeen();
  }

  function append(events: Ev[]) {
    const stick = following();
    if (stick) hasNew = false;
    else if (events.length) hasNew = true;
    activity.onAppend(events);
    const base = next;
    for (const ev of events) {
      hear(ev, next);
      tail.add(ev, next++);
    }
    if (events.length) {
      lastReply = events.at(-1)?.k === "assistant" ? (replies.get(next - 1) ?? null) : null;
      lastPrinted = null;
    }
    settleDelivered();
    renderPrinted();
    showEmpty();
    if (tail.turn && !readOnly) renderFoot(tail.turn);
    renderTyping();
    if (stick) showEnd(true);
    else showJumps();
    if (!readOnly && events.length) {
      // Track turn/tool markers before handing replies to hands-free so a reply accompanied by a
      // tool call in the same batch never re-opens the mic early.
      for (const ev of events) {
        if (ev.k === "user") hands.onTurnStart();
        else if (ev.k === "tool") hands.onTool(ev.id);
        else if (ev.k === "result") hands.onToolResult(ev.id);
      }
      if (hands.on) {
        const gen = resetGen;
        const captured: Array<{ index: number; md: HTMLElement }> = [];
        const waits: Promise<void>[] = [];
        events.forEach((ev, i) => {
          if (ev.k !== "assistant") return;
          const r = replies.get(base + i);
          const md = r?.el.querySelector<HTMLElement>(".md");
          if (!r || !md) return;
          captured.push({ index: r.index, md });
          const wait = whenMathReady(md);
          if (wait) waits.push(wait);
        });
        const speakReplies = () => {
          if (!hands.on || gen !== resetGen) return;
          for (const item of captured) {
            if (item.md.isConnected) hands.onReply(item.index, speakable(item.md));
          }
        };
        if (waits.length || pendingHands) {
          const prev = pendingHands;
          const run = Promise.all([prev, ...waits])
            .then(speakReplies)
            .finally(() => {
              if (pendingHands === run) pendingHands = null;
            });
          pendingHands = run;
        } else {
          speakReplies();
        }
      }
    }
  }

  function prepend(start: number, events: Ev[]) {
    activity.onPrepend(events);
    const holder = h("div");
    const r = new Renderer(holder, true);
    events.forEach((ev, i) => {
      hear(ev, start + i);
      r.add(ev, start + i);
    });
    // The page ends inside the turn the list starts with: join them.
    const head = list.firstElementChild ? turnOf.get(list.firstElementChild) : undefined;
    if (r.turn && head && !head.own) {
      head.note?.remove();
      r.turn.body.append(...Array.from(head.body.childNodes));
      r.turn.events.push(...head.events);
      head.el.remove();
      if (tail.turn === head) tail.turn = r.turn;
      if (syntheticTurn === head) syntheticTurn = r.turn;
      if (head.index !== null && turns.get(head.index) === head) turns.set(head.index, r.turn);
    }
    const before = scroller.scrollHeight;
    list.prepend(...Array.from(holder.childNodes));
    const added = scroller.scrollHeight - before;
    scroller.scrollTop += added;
    // A jump under way keeps to the same place in the conversation.
    if (glide) {
      glide.from += added;
      glide.to += added;
    }
    first = start;
    earlier.hidden = first === 0;
    loadingOlder = false;
    renderPrinted();
    if (!findBar.hidden) runFind(false);
    // Replies now in view may own asides that a later reply showed until now.
    if (!readOnly) for (const rep of replies.values()) renderReplyFoot(rep);
    if (pendingRestore) {
      const pending = pendingRestore;
      const anchor = pending.pos.anchor;
      const el = anchor ? findTurn(anchor.index) : null;
      if (!anchor) {
        pendingRestore = null;
        if (pending.pos.bottom) scrollToBottom();
        else scroller.scrollTop = pending.pos.top;
        showJumps();
        pending.done();
      } else if (el) {
        pendingRestore = null;
        placeTurn(el, anchor.offset);
        pending.done();
      } else if (first === 0) {
        pendingRestore = null;
        if (pending.pos.bottom) scrollToBottom();
        else scroller.scrollTop = pending.pos.top;
        showJumps();
        pending.done();
      } else {
        loadOlder();
      }
    }
    if (seek === "prompt") jumpToPrompt();
    else if (seek === "start") jumpToStart();
    else showJumps();
  }

  let loadingOlder = false;
  function loadOlder() {
    if (loadingOlder || first === 0) return;
    loadingOlder = true;
    conn.send({ t: "older", before: first });
  }
  const olderObserver = new IntersectionObserver((entries) => {
    if (entries.some((e) => e.isIntersecting)) loadOlder();
  }, { root: scroller });
  olderObserver.observe(earlier);

  function showScreen(blocks: Block[]) {
    const stick = atBottom();
    if (stick) hasNew = false;
    else if (blocks.length) hasNew = true;
    disposeZoomBoxes(screenBox);
    screenBox.replaceChildren(
      h("div", { class: "screen-note" }, "Showing the agent's screen: its conversation file could not be identified."),
    );
    for (const b of blocks) {
      if (b.k === "text") {
        screenBox.append(zoomBox(h("pre", { class: "screen-text" }, b.text), scrollerOf));
      } else {
        const table = h("table");
        b.rows.forEach((row, i) => {
          const tr = h("tr");
          for (const cell of row) tr.append(h(i === 0 ? "th" : "td", null, cell));
          table.append(tr);
        });
        screenBox.append(zoomBox(table, scrollerOf));
      }
    }
    if (stick) requestAnimationFrame(scrollToBottom);
    else showJumps();
  }

  function renderUsage() {
    const u = usage;
    ctxBtn.hidden = screenMode || !u || u.requests === 0;
    if (!u) return;
    const share = fullness(u);
    ctxText.textContent = share !== null ? `${Math.round(share * 100)}%` : u.context !== null ? compact(u.context) : "–";
    ctxFill.style.width = `${Math.round((share ?? 0) * 100)}%`;
    ctxBtn.classList.toggle("warn", share !== null && share >= 0.5 && share < 0.8);
    ctxBtn.classList.toggle("bad", share !== null && share >= 0.8);
    const label = share !== null ? `Context ${Math.round(share * 100)}% full` : "Context";
    ctxBtn.title = `${label}: tokens used`;
    ctxBtn.setAttribute("aria-label", ctxBtn.title);
  }

  function setScreenMode(on: boolean) {
    if (on === screenMode) return;
    screenMode = on;
    renderPanel();
    renderUsage();
    renderFooter();
    renderQuick();
    screenBox.hidden = !on;
    list.hidden = on;
    earlier.hidden = on || first === 0;
    showEmpty();
    if (!on) {
      disposeZoomBoxes(screenBox);
      screenBox.replaceChildren();
    }
  }

  function updateMeta(m: ChatMeta) {
    expireDelivered(m);
    if (m.session_key) syncSessionFollowups(m.session_key, m.followups);
    const subagentsChanged = JSON.stringify(m.agent?.subagents) !== JSON.stringify(meta?.agent?.subagents);
    const tasksChanged = JSON.stringify(m.agent?.tasks) !== JSON.stringify(meta?.agent?.tasks);
    const usageMetaChanged =
      meta?.state !== m.state ||
      modelLabel(meta?.agent) !== modelLabel(m.agent) ||
      meta?.caps?.model !== m.caps?.model;
    meta = m;
    activity.onMeta(m.state, m.agent?.thinking ?? null);
    terminalLink.hidden = !(m.caps?.terminal ?? !m.outside);
    if (usageMetaChanged && usageSheet && usage && !usageSheet.update(usage, meta)) usageSheet = null;
    if (m.session_key !== viewKey) {
      viewKey = m.session_key;
      refreshView();
    }
    const agent = m.agent;
    const subInfo = sub ? agent?.subagents.find((s) => s.id === sub) : undefined;
    title.textContent = subInfo ? `${subInfo.kind}: ${subInfo.description}` : m.aside ? `Aside: ${m.aside.question}` : m.session;
    // The agent's own name for the conversation, when it has one of its own.
    const own = agent?.title && agent.title !== m.session && !sub && !m.aside ? `${agent.title} · ` : "";
    const alert = agent?.alert ?? null;
    subtitle.replaceChildren(
      agent ? agentIcon(agent.kind) : "",
      h(
        "span",
        { class: `state ${alert ? "alert" : m.state}` },
        alert ? alert.kind : m.state === "asking" ? "needs you" : m.state,
      ),
      ` · ${sub || m.aside ? `${m.session} · ` : own}`,
      h("span", { class: `source ${m.source}` }, m.source === "transcript" ? "transcript" : "screen"),
    );
    titles.classList.toggle("tappable", !readOnly);
    const working = sub ? !!subInfo && !subInfo.done : m.state === "working";
    if (working && typing.hidden) {
      // The agent is on to more: the conversation's end, not a reply's start, is what to see.
      const stick = following();
      typing.hidden = false;
      if (stick) requestAnimationFrame(scrollToBottom);
    } else if (!working) {
      // Done: a long last reply is shown from its start.
      if (!typing.hidden && following()) {
        typing.hidden = true;
        showEnd(true);
      }
      typing.hidden = true;
      typingOpen = false;
      stopReady();
    }
    renderTyping();
    setScreenMode(m.source === "screen");
    if (subagentsChanged) for (const [id, card] of cards) card.setSubagent(pane, subagentFor(id));
    if (tasksChanged) for (const [id, card] of cards) card.setTask(pane, taskFor(id), readOnly);
    for (const t of turns.values()) renderFoot(t);
    if (!readOnly) for (const r of replies.values()) renderReplyFoot(r);
    renderAsideBar();
    renderQueue();
    renderFooter();
    input.placeholder = !readOnly && m.agent && m.state !== "idle" ? "Hold ➤ to queue" : " ";
    if (!readOnly && m.state !== "working") markSeen();
    const dialogNotified = renderDialog();
    renderAlert();
    automationBox.hidden = !agent?.usage_limit && !agent?.idle?.enabled;
    automationBox.replaceChildren(...(automationBox.hidden || sub ? [] : [automationBanner(pane, agent!, sessionOf(pane) ?? undefined)].filter((el): el is HTMLElement => el !== null)));
    refreshAutomation(automationBox);
    renderPanel();
    renderPrinted();
    flashForState(m.state, dialogNotified);
    page.changed();
  }

  // ---- what the agent printed on its screen for a command and kept nowhere ----
  /** Their cards, by id. */
  const printedCards = new Map<number, HTMLElement>();

  /** Puts each printout in the conversation after the events it came after: at the end of the turn
   * holding the last of them. One after events not loaded yet waits for them. */
  function renderPrinted() {
    if (sub || !meta || !loaded) return;
    const stick = following();
    let placed = false;
    for (const p of meta.printed) {
      if (printedCards.get(p.id)?.isConnected) continue;
      if (p.after < next && p.after - 1 < first) continue;
      const card = printedCard(p);
      printedCards.set(p.id, card);
      (printedTurn(p.after)?.body ?? list).append(card);
      if (p.after >= next) lastPrinted = card;
      placed = true;
      // The command itself, sent from here, is in the conversation now, as far as it goes.
      const typed = conn.delivered().filter((d) => d.pane === pane && sameText(d.text) === sameText(p.command));
      if (typed.length) conn.dropDelivered(typed.map((d) => d.seq));
    }
    if (placed && stick) showEnd(true);
  }

  /** The turn holding the conversation's event `after - 1`: the last one when it is the latest. */
  function printedTurn(after: number): Turn | null {
    if (after >= next) return tail.turn;
    let found: Turn | null = null;
    for (const [i, t] of turns) if (i <= after - 1 && (!found || i > (found.index ?? -1))) found = t;
    return found;
  }

  function printedCard(p: Printed): HTMLElement {
    const who = agentName();
    return h(
      "div",
      { class: "printed" },
      h(
        "div",
        { class: "printed-head" },
        h("code", { class: "printed-command" }, p.command),
        h("span", { class: "printed-what" }, p.screen ? `${who} saved no reply; its screen after it:` : `${who} showed this on its screen only`),
        h("a", { class: "button", href: `#/term/${pane}` }, "Terminal"),
      ),
      zoomBox(h("pre", { class: "panel-text" }, p.lines.join("\n")), scrollerOf),
    );
  }

  // ---- asides: read-only context, asked about one turn ----
  let asideBarKey = "";
  function renderAsideBar() {
    const a = meta?.aside;
    asideBar.hidden = !a;
    if (!a) return;
    const key = JSON.stringify(a);
    if (key === asideBarKey) return;
    asideBarKey = key;
    asideBar.replaceChildren(
      h("span", { class: "aside-bar-text" }, "Aside · the main conversation does not see this"),
      a.main ? h("button", { class: "turn-btn", onclick: () => sendBack(a.main!) }, "Send to main ▾") : h("span", { class: "hint" }, "main conversation closed"),
    );
  }

  /** The aside's own part of its conversation: from its first question on. */
  function asideTurns(): Turn[] {
    const all = [...turns.values()].sort((x, y) => (x.index ?? 0) - (y.index ?? 0));
    const start = all.findIndex((t) => t.prompt.startsWith(ASIDE_PREFIX));
    return start < 0 ? all : all.slice(start);
  }

  function sendBack(main: string) {
    const draft = (text: string) => {
      if (!text.trim()) {
        toast("Nothing to send yet", "error");
        return;
      }
      fillDraft(main, `From an aside about an earlier reply:\n\n${text.trim()}`);
      location.hash = `#/chat/${main}`;
    };
    menuSheet("Send to the main conversation", [
      { label: "The last answer", run: () => draft(asideTurns().at(-1)?.answers() ?? "") },
      { label: "The whole aside", run: () => draft(asideTurns().map((t) => t.text(agentName())).join("\n\n")) },
      {
        label: "Ask for a summary first",
        run: () => {
          conn.prompt(pane, SUMMARY_PROMPT, sentAfter());
          toast("Asked for a summary: send its answer when it arrives");
        },
      },
    ]);
  }

  let seenSent = "";
  function markSeen() {
    const mark = `${next}:${meta?.state}`;
    if (mark === seenSent || document.visibilityState !== "visible") return;
    seenSent = mark;
    conn.send({ t: "seen", pane });
  }

  /** Flashes an element gently, once, to draw the eye to it. */
  function flash(el: Element | null | undefined) {
    if (!el) return;
    el.classList.remove("flash");
    void (el as HTMLElement).offsetWidth; // restart the animation if it is running
    el.classList.add("flash");
    el.addEventListener("animationend", () => el.classList.remove("flash"), { once: true });
  }
  /** The agent's latest bubble on screen. */
  const lastAgentBubble = () => [...list.querySelectorAll(".msg.agent:not(.typing) .bubble")].pop();
  /** The state the page last showed, so a change in it (not the first view) can flash. */
  let shownState: string | null = null;
  let flashTimer = 0;
  /** Flashes on a change of the agent's state to waiting on the user: asking for input (its
   * question, else its latest bubble) or finished (its latest bubble). The bubble is looked up a
   * moment later: the reply that ends a turn can arrive just after the change. */
  function flashForState(state: string, dialogNotified = false) {
    const was = shownState;
    shownState = state;
    if (readOnly || was === null || was === state) return;
    if (!dialogNotified) hands.changed(state);
    clearTimeout(flashTimer);
    if (state === "asking" && !dialogBox.hidden) return; // the new question flashes itself
    if (state === "asking" || state === "idle") flashTimer = window.setTimeout(() => flash(lastAgentBubble()), 800);
  }

  /** When the question last went from view. */
  let questionGone = 0;

  /** Puts the labels' instructions in the message box, before what is typed there, to send. */
  function fillInstructions(text: string) {
    const typed = input.value.trim();
    input.value = typed ? `${text}\n\n${typed}` : text;
    dictation?.syncUserEdit(input.value);
    setDraft(pane, input.value);
    grow();
    input.focus();
  }

  // ---- what the agent shows in place of its input box, which no transcript records ----
  let panelTimer = 0;
  /** Whether the agent has shown a panel for PANEL_DELAY_MS. */
  let panelShown = false;
  let panelText = "";
  function renderPanel() {
    const lines = readOnly || screenMode || sub ? null : (meta?.panel ?? null);
    if (!lines) {
      clearTimeout(panelTimer);
      panelTimer = 0;
      panelShown = false;
      panelText = "";
      panelBox.hidden = true;
      return;
    }
    if (!panelShown) {
      panelTimer ||= window.setTimeout(() => {
        panelTimer = 0;
        panelShown = true;
        renderPanel();
      }, PANEL_DELAY_MS);
      return;
    }
    const text = lines.join("\n");
    if (text === panelText) return;
    panelText = text;
    panelBox.hidden = false;
    const body = h("div", { class: "panel-body" });
    body.append(zoomBox(h("pre", { class: "panel-text" }, text), () => body));
    disposeZoomBoxes(panelBox);
    panelBox.replaceChildren(
      h(
        "div",
        { class: "panel-head" },
        h("span", { class: "panel-title" }, `${agentName()} is showing this on its screen`),
        h("button", { title: "Close it (Esc)", onclick: () => conn.send({ t: "keys", pane, data: "\x1b" }) }, "Esc"),
        h("a", { class: "button", href: `#/term/${pane}` }, "Terminal"),
      ),
      body,
    );
  }

  /** The stuck/loop warning above the composer, with the fix the setting allows. */
  function renderAlert() {
    const alert = sub ? null : meta?.agent?.alert ?? null;
    alertBox.hidden = !alert;
    if (!alert) {
      alertBox.replaceChildren();
      return;
    }
    const mode = currentTree()?.settings.auto_fix ?? "prompt";
    alertBox.replaceChildren(
      h("span", { class: "alert-text" }, `${alert.kind === "loop" ? "Loop" : "Stuck"}: ${alert.detail}`),
      ...(!readOnly && mode !== "off"
        ? [
            h(
              "button",
              {
                onclick: () => {
                  conn.send({ t: "fix", pane });
                  alertBox.hidden = true;
                },
              },
              "Fix",
            ),
          ]
        : []),
      ...(readOnly
        ? []
        : [
            h(
              "button",
              {
                onclick: () => {
                  conn.send({ t: "dismiss_alert", pane });
                  alertBox.hidden = true;
                },
              },
              "Dismiss",
            ),
          ]),
    );
  }

  function renderDialog(): boolean {
    const d = readOnly ? null : openDialog(pane, meta?.dialog);
    const wasShown = !dialogBox.hidden;
    dialogBox.hidden = !d;
    if (!d) {
      if (wasShown) questionGone = Date.now();
      return false;
    }
    // The same question back within moments is the agent redrawing its screen, not a new one.
    if (d.sig === dialogBox.dataset.sig && (wasShown || Date.now() - questionGone < REDRAW_MS)) return false;
    // A new question: flashed unless it was there when the chat opened.
    if (shownState !== null) flash(dialogBox);
    dialogBox.dataset.sig = d.sig;
    dialogBox.replaceChildren(...dialogView(pane, d, renderDialog));
    hands.changed(meta?.state ?? "idle");
    return true;
  }

  // ---- prompts: shown with their files, and a long press to edit and send again ----
  function bubbleOf(prompt: string, when?: number): HTMLElement {
    const { text: whole, files: named } = splitAttachments(prompt);
    const { text: body, replaces } = splitEdit(whole);
    const { text, handsFree: voiced } = splitHandsFreePrompt(body);
    return bubbleWrap(
    when,
    h(
      "div",
      { class: "bubble" },
      replaces ? h("div", { class: "edited-mark", title: `Replaces: ${replaces}` }, "✎ Edited") : null,
      voiced ? h("div", { class: "edited-mark" }, "Hands-free") : null,
      text || null,
      named.length ? h("div", { class: "sent-files" }, ...named.map((f) => sentFileChip(pane, f.path, f.name))) : null,
    ),
  );
  }

  /** The user's answers to the agent's questions: each question small, above its answer. */
  function answerBubble(answers: Answered[], when?: number): HTMLElement {
    const el = h(
      "div",
      { class: "msg user answer" },
      bubbleWrap(
        when,
        h("div", { class: "bubble" }, ...answers.map((a) => h("div", { class: "answered" }, h("div", { class: "answered-q" }, a.question), h("div", null, a.answer), a.note ? h("div", { class: "answered-note" }, a.note) : null))),
      ),
    );
    onLongPress(el, () => menuSheet("Your answer", [{ label: "Copy", run: () => copyText(answers.map((a) => [a.answer, a.note].filter(Boolean).join("\n")).join("\n\n"), "Answer copied") }]));
    return el;
  }

  function promptBubble(prompt: string, when?: number): HTMLElement {
    const el = h("div", { class: "msg user" }, bubbleOf(prompt, when));
    if (!readOnly) {
      onLongPress(el, () =>
        menuSheet("Your message", [
          { label: "Edit and send again", run: () => editPrompt(prompt, { reached: true }) },
          { label: "Copy", run: () => copyText(splitHandsFreePrompt(splitEdit(splitAttachments(prompt).text).text).text, "Message copied") },
        ]),
      );
    }
    return el;
  }

  /** Puts a prompt back in the composer, files and all, after asking before replacing a draft.
   * `reached`: the agent has it, so what is sent replaces it (see edits.ts); an edit of an edit
   * replaces the same message. `taken` runs once it is there (to take back a prompt on its way). */
  function editPrompt(prompt: string, { reached = false, taken }: { reached?: boolean; taken?: () => void } = {}) {
    const fill = () => {
      taken?.();
      const { text: whole, files: named } = splitAttachments(prompt);
      const { text: body, replaces } = splitEdit(whole);
      const { text } = splitHandsFreePrompt(body);
      input.value = text;
      dictation?.syncUserEdit(text);
      setDraft(pane, text);
      setEditing(replaces ?? (reached ? quoteOf(text) : null));
      setFiles(named.map(fromPath));
      grow();
      input.focus();
    };
    if (input.value.trim() || files.length) {
      confirmSheet("Replace your draft?", "What you have typed is replaced by the message to edit.", "Replace", fill);
    } else fill();
  }

  /** The quoted start of the sent message the composer's text replaces, or null. */
  let editing: string | null = null;

  function setEditing(quote: string | null) {
    editing = quote;
    if (!readOnly) setDraftEdit(pane, quote);
    editBar.hidden = !quote;
    editBar.replaceChildren(
      ...(quote
        ? [
            h("span", { class: "edit-bar-text" }, "✎ Replaces your message ", h("q", null, quote)),
            h("button", { class: "icon", title: "Send as a new message instead", "aria-label": "Send as a new message instead", onclick: () => setEditing(null) }, "✕"),
          ]
        : []),
    );
  }

  // ---- files attached to the next prompt ----
  interface Pick {
    /** IndexedDB key while the bytes are on this device; empty for a server path. */
    id: string;
    name: string;
    type: string;
    size: number;
    /** Where the server saved it, once uploaded (on send, or a sent message being edited). */
    path: string | null;
    /** The bytes while they are on this device. */
    blob: Blob | null;
    /** A picture of it, for images. */
    thumb: string | null;
    job: Promise<void> | null;
    jobKind: "save" | "upload" | null;
    error: string;
    errorStage: "save" | "upload" | null;
    /** Images have been re-encoded, or the user accepted an image that could not be stripped. */
    stripped: boolean;
  }
  let files: Pick[] = [];
  let filesClosed = false;

  /** A file already on the server, as a sent message names it. */
  function fromPath(a: Attachment): Pick {
    return {
      id: "",
      name: a.name,
      type: "",
      size: 0,
      path: a.path,
      blob: null,
      thumb: null,
      job: null,
      jobKind: null,
      error: "",
      errorStage: null,
      stripped: true,
    };
  }

  function setFiles(next: Pick[]) {
    for (const f of files) {
      if (next.includes(f)) continue;
      if (f.thumb) URL.revokeObjectURL(f.thumb);
      if (f.id) void deleteFile(f.id).catch(() => {});
    }
    files = next;
    saveFiles();
    renderFiles();
  }

  function saveFiles() {
    if (readOnly) return;
    setDraftFiles(
      pane,
      files
        .filter((f) => (f.id || f.path) && f.errorStage !== "save")
        .map((f) => ({ id: f.id, name: f.name, type: f.type, size: f.size, path: f.path, stripped: f.stripped })),
    );
  }

  function renderFiles() {
    filesBox.hidden = !files.length;
    renderQuick();
    filesBox.replaceChildren(
      ...files.map((f) =>
        h(
          "div",
          { class: `attachment${f.error ? " failed" : ""}` },
          f.thumb ? h("img", { src: f.thumb, alt: "" }) : fileIcon(),
          h(
            "span",
            { class: "attachment-name" },
            h("div", null, f.name),
            h(
              "div",
              { class: "hint" },
              f.error || (f.jobKind === "save" ? "Saving…" : f.jobKind === "upload" ? "Uploading…" : "Ready"),
            ),
          ),
          h("button", { class: "icon", title: `Remove ${f.name}`, "aria-label": `Remove ${f.name}`, onclick: () => setFiles(files.filter((x) => x !== f)) }, "✕"),
        ),
      ),
    );
  }

  function keepUnstripped(name: string): Promise<boolean> {
    return new Promise((resolve) => {
      let accepted = false;
      const close = openSheet(
        h("h2", null, "Strip image location data?"),
        h("p", { class: "sheet-text" }, `${name} could not be stripped in this browser. It may still contain location data and other image metadata. Cancel drops this file.`),
        h(
          "div",
          { class: "sheet-actions" },
          h("button", { onclick: () => close() }, "Cancel"),
          h("button", { class: "danger-btn", onclick: () => { accepted = true; void close(); } }, "Attach without stripping"),
        ),
      );
      void close.done.then(() => resolve(accepted));
    });
  }

  async function addFiles(list: File[]) {
    for (const original of list) {
      const originalName = original.name || `screenshot.${original.type.split("/")[1] || "png"}`;
      if (original.size > MAX_BYTES) {
        toast(`${originalName} is larger than ${MAX_BYTES / 1024 / 1024} MB`, "error");
        continue;
      }
      // Every entry into a draft passes through here: picker, paste and PWA Share alike.
      const file = await stripImageMetadata(new File([original], originalName, { type: original.type, lastModified: original.lastModified }), keepUnstripped);
      if (!file) continue;
      if (file.size > MAX_BYTES) {
        toast(`${file.name} is larger than ${MAX_BYTES / 1024 / 1024} MB after stripping`, "error");
        continue;
      }
      const id = typeof crypto.randomUUID === "function" ? crypto.randomUUID() : `${Date.now()}-${Math.random()}`;
      const f: Pick = {
        id,
        name: file.name,
        type: file.type,
        size: file.size,
        path: null,
        blob: file,
        thumb: isImageFile(file.name, file.type) ? URL.createObjectURL(file) : null,
        job: null,
        jobKind: "save",
        error: "",
        errorStage: null,
        stripped: true,
      };
      files.push(f);
      saveFiles();
      f.job = putFile({ id, pane, name: file.name, type: file.type, size: file.size, blob: file, stripped: true, createdAt: Date.now() })
        .catch((e: unknown) => {
          f.error = `Not saved: ${e instanceof Error ? e.message : String(e)}`;
          f.errorStage = "save";
        })
        .finally(() => {
          f.job = null;
          f.jobKind = null;
          saveFiles();
          renderFiles();
        });
    }
    renderFiles();
  }

  /** The draft's files: bytes from IndexedDB for the ones not uploaded yet, and a fresh preview
   * for images. A file saved by an earlier page is read once, then shown. */
  async function loadFiles() {
    const loaded = await Promise.all(
      getDraftFiles(pane).map(async (m): Promise<Pick | null> => {
        const base: Pick = {
          id: m.path ? "" : m.id,
          name: m.name,
          type: m.type,
          size: m.size,
          path: m.path,
          blob: null,
          thumb: null,
          job: null,
          jobKind: null,
          error: "",
          errorStage: null,
          stripped: m.stripped,
        };
        if (m.path) {
          if (m.id) void deleteFile(m.id).catch(() => {});
          return base;
        }
        if (!m.id) return { ...base, error: "File is no longer on this device", errorStage: "save" };
        try {
          const stored = await getFile(m.id);
          if (!stored) return { ...base, error: "File is no longer on this device", errorStage: "save" };
          if (!stored.stripped) {
            const file = await stripImageMetadata(new File([stored.blob], stored.name, { type: stored.type }), keepUnstripped);
            if (!file) {
              await deleteFile(m.id);
              return null;
            }
            await putFile({ ...stored, name: file.name, type: file.type, size: file.size, blob: file, stripped: true });
            return { ...base, name: file.name, type: file.type, size: file.size, blob: file, stripped: true, thumb: isImageFile(file.name, file.type) ? URL.createObjectURL(file) : null };
          }
          return {
            ...base,
            type: stored.type,
            size: stored.size,
            blob: stored.blob,
            thumb: isImageFile(stored.name, stored.type) ? URL.createObjectURL(stored.blob) : null,
          };
        } catch {
          return { ...base, error: "Could not read the file on this device", errorStage: "save" };
        }
      }),
    );
    const picks = loaded.filter((f): f is Pick => f !== null);
    if (filesClosed) {
      for (const f of picks) if (f.thumb) URL.revokeObjectURL(f.thumb);
      return;
    }
    // Files added while IndexedDB was read stay; a loaded copy of the same file does not repeat it.
    const key = (f: Pick) => (f.id ? `id:${f.id}` : `path:${f.path}`);
    const have = new Set(files.map(key));
    for (const f of picks) if (have.has(key(f)) && f.thumb) URL.revokeObjectURL(f.thumb);
    setFiles([...picks.filter((f) => !have.has(key(f))), ...files]);
  }

  // ---- speaking a prompt: what is said weaves with manual edits in the composer ----
  let listening: { stop(): void; cancel(): void } | null = null;
  let dictation: DictationSession | null = null;
  let composing = false;
  let pendingSpeech: SpeechSegment[] | null = null;
  let draftTimer: number | undefined;
  let beforeEdit: { start: number; end: number; prevLen: number; type: string; data: string | null } | null = null;

  function flushDraft() {
    if (draftTimer !== undefined) {
      clearTimeout(draftTimer);
      draftTimer = undefined;
    }
    if (!readOnly) setDraft(pane, input.value);
  }

  function scheduleDraft() {
    if (readOnly || draftTimer !== undefined) return;
    draftTimer = window.setTimeout(() => {
      draftTimer = undefined;
      setDraft(pane, input.value);
    }, 300);
  }

  function applyDictation(segments: readonly SpeechSegment[]) {
    if (!dictation) return;
    if (composing) {
      pendingSpeech = segments.slice();
      return;
    }
    const patch = dictation.applySpeech(input.value, segments);
    if (!patch) return;
    const focused = document.activeElement === input;
    const selStart = input.selectionStart;
    const selEnd = input.selectionEnd;
    input.setRangeText(patch.insert, patch.start, patch.oldEnd, focused ? "preserve" : "end");
    if (focused) {
      input.setSelectionRange(
        shiftCaret(selStart, patch.start, patch.oldEnd, patch.newEnd),
        shiftCaret(selEnd, patch.start, patch.oldEnd, patch.newEnd),
      );
    }
    if (patch.committed) flushDraft();
    else scheduleDraft();
    grow();
  }

  function cancelDictation() {
    if (draftTimer !== undefined) {
      clearTimeout(draftTimer);
      draftTimer = undefined;
    }
    beforeEdit = null;
    pendingSpeech = null;
    dictation = null;
    listening?.cancel();
  }

  function toggleMic() {
    if (listening) {
      listening.stop();
      return;
    }
    dictation = new DictationSession(input.value);
    pendingSpeech = null;
    beforeEdit = null;
    micBtn.classList.add("on");
    micBtn.setAttribute("aria-pressed", "true");
    micBtn.title = "Stop listening";
    listening = listen(
      (_said, _latest, segments) => applyDictation(segments),
      (problem) => {
        listening = null;
        if (!composing) {
          pendingSpeech = null;
          dictation = null;
        }
        flushDraft();
        micBtn.classList.remove("on");
        micBtn.setAttribute("aria-pressed", "false");
        micBtn.title = "Speak";
        if (problem) toast(problem, "error");
      },
      { segmentsOnly: true },
    );
  }

  for (const inputEl of [picker, photoPicker, cameraPicker]) {
    inputEl.addEventListener("change", () => {
      addFiles([...(inputEl.files ?? [])]);
      inputEl.value = "";
    });
  }
  input.addEventListener("paste", (e) => {
    const pasted = [...(e.clipboardData?.files ?? [])];
    if (!pasted.length) return;
    e.preventDefault();
    addFiles(pasted);
  });

  // ---- composer ----
  /** Fits the message box to its text, up to 160px. Its height includes its borders and
   * scrollHeight does not: without them the box is always 2px short and shows a scrollbar.
   * Setting the height back resets the textarea's scroll, so put the caret back in view:
   * at the end (typing, dictation) that means the latest text, not the top of a long draft. */
  const grow = () => {
    if (input.offsetParent === null) {
      input.style.height = "";
      renderQuick();
      return;
    }
    const start = input.selectionStart;
    const end = input.selectionEnd;
    const atEnd = end === input.value.length;
    input.style.height = "auto";
    const borders = input.offsetHeight - input.clientHeight;
    // At most the box's own max-height, which follows the text size.
    input.style.height = `${Math.min(input.scrollHeight + borders, parseFloat(getComputedStyle(input).maxHeight) || Infinity)}px`;
    if (atEnd) input.scrollTop = input.scrollHeight;
    else if (document.activeElement === input) input.setSelectionRange(start, end);
    renderQuick();
  };
  const textSizeChanged = () => {
    grow();
    for (const el of document.querySelectorAll<HTMLElement>("[data-text-size]")) el.textContent = `${textPx()}px`;
  };
  window.addEventListener("mobimux:textsize", textSizeChanged);

  // ---- saved and suggested prompts: a tap puts one in the composer to review, change or send ----
  let quickKey = "";
  /** Suggested next prompts for the latest turn. */
  let suggestions: string[] = [];
  function renderQuick() {
    const prompts = readOnly ? [] : (currentTree()?.settings.prompts ?? []);
    const suggested = readOnly || screenMode ? [] : suggestions;
    quickBox.hidden = (!prompts.length && !suggested.length) || input.value.trim() !== "" || files.length > 0;
    const key = JSON.stringify([suggested, prompts]);
    if (key === quickKey) return;
    quickKey = key;
    /** Puts `p` in the message box, to change or send. */
    const fill = (p: string) => () => {
      input.value = p;
      dictation?.syncUserEdit(p);
      setDraft(pane, p);
      grow();
      renderQuick();
      input.focus();
      input.setSelectionRange(p.length, p.length);
    };
    quickBox.replaceChildren(
      // Suggestions are model output: a tap puts one in the box, to change or send.
      ...suggested.map((p) =>
        h(
          "button",
          { class: "quick-prompt suggested", title: `Suggested: put "${p}" in the message box`, onclick: fill(p) },
          h("span", { class: "suggested-mark", "aria-label": "Suggested" }, "✦"),
          p,
        ),
      ),
      ...prompts.map((p) =>
        h(
          "button",
          {
            class: "quick-prompt",
            title: `Put "${p}" in the message box`,
            onclick: fill(p),
          },
          p,
        ),
      ),
    );
  }
  input.addEventListener("compositionstart", () => {
    composing = true;
    beforeEdit = null;
  });
  input.addEventListener("compositionend", () => {
    composing = false;
    beforeEdit = null;
    dictation?.syncUserEdit(input.value);
    const pending = pendingSpeech;
    pendingSpeech = null;
    if (pending) applyDictation(pending);
    if (!listening) {
      dictation = null;
      flushDraft();
    }
  });
  input.addEventListener("beforeinput", (e) => {
    if (!dictation || composing) {
      beforeEdit = null;
      return;
    }
    beforeEdit = {
      start: input.selectionStart,
      end: input.selectionEnd,
      prevLen: input.value.length,
      type: e.inputType,
      data: e.data,
    };
  });
  input.addEventListener("input", () => {
    const hint = beforeEdit;
    beforeEdit = null;
    if (dictation && !composing) {
      const val = input.value;
      if (hint && (hint.type === "insertText" || hint.type === "insertLineBreak")) {
        const ins = hint.type === "insertLineBreak" ? "\n" : (hint.data ?? "");
        if (hint.prevLen - (hint.end - hint.start) + ins.length === val.length && val.slice(hint.start, hint.start + ins.length) === ins) {
          dictation.syncUserRange(val, hint.start, hint.end, hint.start + ins.length);
        } else {
          dictation.syncUserEdit(val);
        }
      } else if (hint && hint.type === "deleteContentBackward" && val.length <= hint.prevLen) {
        const delStart = hint.start === hint.end ? Math.max(0, hint.start - (hint.prevLen - val.length)) : hint.start;
        if (hint.prevLen - (hint.end - delStart) === val.length) {
          dictation.syncUserRange(val, delStart, hint.end, delStart);
        } else {
          dictation.syncUserEdit(val);
        }
      } else if (hint && hint.type === "deleteContentForward" && val.length <= hint.prevLen) {
        const delEnd = hint.start === hint.end ? Math.min(hint.prevLen, hint.start + (hint.prevLen - val.length)) : hint.end;
        if (hint.prevLen - (delEnd - hint.start) === val.length) {
          dictation.syncUserRange(val, hint.start, delEnd, hint.start);
        } else {
          dictation.syncUserEdit(val);
        }
      } else {
        dictation.syncUserEdit(val);
      }
    }
    grow();
    if (!readOnly) flushDraft();
  });
  input.addEventListener("keydown", (e) => {
    if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      void send();
    }
  });
  /** Sends the composer's prompt now, or queues it for when the agent finishes its turn. Files
   * are uploaded here, not when they are attached, so an unsent draft's bytes stay on this device. */
  let sending = false;
  async function send(later = false) {
    if (sending) return;
    sending = true;
    sendBtn.disabled = true;
    try {
      cancelDictation();
      completion?.hide();
      if (later && !conn.online) {
        toast("Not connected: nothing was queued", "error");
        return;
      }
      // An upload can be retried by sending again; a file that could not be saved cannot.
      for (const f of files) {
        if (f.errorStage === "upload") {
          f.error = "";
          f.errorStage = null;
        }
      }
      if (files.some((f) => f.job)) await Promise.all(files.map((f) => f.job));
      if (files.some((f) => f.error)) {
        toast(
          files.some((f) => f.errorStage === "save")
            ? "Remove the files that could not be saved, then send"
            : "Remove the files that did not upload, then send",
          "error",
        );
        return;
      }
      const local = files.filter((f) => !f.path);
      if (local.length) {
        await Promise.all(
          local.map(async (f) => {
            if (!f.blob) {
              f.error = "Not uploaded: the file is missing";
              f.errorStage = "upload";
              return;
            }
            f.jobKind = "upload";
            f.job = upload(f.blob, f.name)
              .then(
                (path) => {
                  f.path = path;
                  if (f.id) {
                    const id = f.id;
                    void deleteFile(id).then(
                      () => {
                        f.id = "";
                        saveFiles();
                      },
                      () => {},
                    );
                  }
                },
                (e: unknown) => {
                  f.error = `Not uploaded: ${e instanceof Error ? e.message : String(e)}`;
                  f.errorStage = "upload";
                },
              )
              .finally(() => {
                f.job = null;
                f.jobKind = null;
                saveFiles();
                renderFiles();
              });
            await f.job;
          }),
        );
      }
      if (files.some((f) => f.error)) {
        toast("Some files did not upload. Send again to retry, or remove them.", "error");
        return;
      }
      if (files.some((f) => !f.path)) {
        toast("A file is not ready; try again", "error");
        return;
      }
      if (!input.value.trim() && !files.length) return;
      const typed = editing ? asEdit(editing, input.value) : input.value;
      const text = withAttachments(typed, files.map((f) => ({ name: f.name, path: f.path! })));
      if (later) conn.send({ t: "queue_add", pane, text });
      else conn.prompt(pane, text, sentAfter());
      input.value = "";
      setDraft(pane, "");
      setEditing(null);
      setFiles([]);
      grow();
      renderQuick();
      requestAnimationFrame(scrollToBottom);
    } finally {
      sending = false;
      sendBtn.disabled = false;
    }
  }

  /** Holding ➤: send now; while the agent works, send when it finishes; or save the text as a
   * saved prompt. */
  function sendChoice() {
    if (readOnly) return void send();
    const text = input.value.trim();
    if (!text && !files.length) return toast("Type a message first");
    const busy = !!meta?.agent && meta.state !== "idle";
    const name = meta?.session ?? "the agent";
    menuSheet("Send", [
      { label: busy ? `Send now: ${name} sees it at its next step` : "Send now", run: () => void send() },
      ...(busy ? [{ label: `Send when ${name} finishes`, run: () => void send(true) }] : []),
      ...(text ? [{ label: "Add to saved prompts", run: () => addSavedPrompt(text) }] : []),
    ]);
  }

  /** Adds `text` to the saved prompts, the chips above the composer. Files are not saved. */
  function addSavedPrompt(text: string) {
    const saved = currentTree()?.settings.prompts ?? [];
    const defaults = currentTree()?.default_prompts ?? [];
    const own = saved.filter((p) => !defaults.includes(p)).length;
    if (saved.includes(text)) return toast("That prompt is in your saved prompts already");
    if (own >= 12) return toast("At most 12 saved prompts of your own: remove one in Settings first", "error");
    conn.send({ t: "prompts", prompts: [...saved, text] });
    toast(files.length ? "Added, without the files: it shows as a chip when the box is empty" : "Added: it shows as a chip when the box is empty");
  }

  /** What `queue_take` was asked for each queued prompt: to edit it, or to drop it. */
  const taking = new Map<number, "edit" | "remove">();

  function renderQueue() {
    const q = !readOnly ? meta?.queue : null;
    queueBox.hidden = !q;
    if (!q) return queueBox.replaceChildren();
    const name = meta?.session ?? "the agent";
    const take = (item: Queued, why: "edit" | "remove") => {
      taking.set(item.id, why);
      conn.send({ t: "queue_take", pane, id: item.id });
    };
    queueBox.replaceChildren(
      ...(q.held
        ? [h(
            "div",
            { class: "queue-held", role: "status" },
            h("span", null, `Queue held: ${q.held}.`),
            h("button", { class: "pending-btn", onclick: () => conn.send({ t: "queue_resume", pane }) }, "Resume"),
          )]
        : []),
      ...q.items.map((item) =>
        h(
          "div",
          { class: "msg user pending queued" },
          bubbleOf(item.text, item.at || undefined),
          h(
            "div",
            { class: "pending-note" },
            h("span", null, q.held ? "Queued, held" : `Queued: sends when ${name} finishes`),
          ),
          h(
            "div",
            { class: "pending-note" },
            h("button", { class: "pending-btn", onclick: () => conn.send({ t: "queue_send", pane, id: item.id }) }, "Send now"),
            h("button", { class: "pending-btn", onclick: () => take(item, "edit") }, "Edit"),
            h("button", { class: "pending-btn", onclick: () => take(item, "remove") }, "Remove"),
          ),
        ),
      ),
    );
  }

  /** The prompt taken back to edit, until the server says whether the agent had it already. */
  let withdrawing: Pending | null = null;

  function withdraw(p: Pending) {
    withdrawing = p;
    conn.withdraw(p.seq);
  }

  /** A prompt as the conversation shows it, to tell a delivered one when it arrives there. */
  const sameText = (t: string) => t.replace(/\s+/g, " ").trim();

  /** Stops showing delivered prompts the conversation has: a user message where the prompt shows
   * up, whether it came before or after the server confirmed typing it. One sent from elsewhere
   * (where it shows up is not known) is looked for in the latest user message. */
  function settleDelivered() {
    if (sub || !said.size) return;
    const waiting = conn.delivered().filter((d) => d.pane === pane);
    if (!waiting.length) return;
    const latest = Math.max(...said.keys());
    const done = waiting
      .filter((d) =>
        // An agent may put prompts that came in together into one message.
        [...said].some(([i, text]) => (d.after === undefined ? i === latest : i >= d.after) && sameText(text).includes(sameText(d.text))),
      )
      .map((d) => d.seq);
    conn.dropDelivered(done);
  }

  /** Stops showing delivered prompts the conversation will not show: the agent shows only its
   * screen, or it has been idle a while since (it took them in, written some other way). */
  function expireDelivered(m: ChatMeta) {
    const stale = conn
      .delivered()
      .filter((d) => d.pane === pane && (m.source === "screen" || (m.state === "idle" && Date.now() - d.at > DELIVERED_IDLE_MS)));
    conn.dropDelivered(stale.map((d) => d.seq));
  }

  function renderPending(items: Pending[]) {
    // Just confirmed: the conversation may have shown it already.
    settleDelivered();
    // Typed into the agent and waiting for it to take them in: as sent, opaque, with no actions.
    const delivered = sub
      ? []
      : conn
          .delivered()
          .filter((d) => d.pane === pane)
          .sort((a, b) => a.seq - b.seq)
          .map((d) => h("div", { class: "msg user delivered" }, bubbleOf(d.text, d.at)));
    pendingBox.replaceChildren(
      ...delivered,
      ...items
        .filter((p) => p.pane === pane && !p.withdrawn)
        .map((p) =>
          h(
            "div",
            { class: `msg user pending${p.error ? " failed" : ""}` },
            bubbleOf(p.text, p.at),
            h(
              "div",
              { class: "pending-note" },
              h("span", null, p.error ? `Not sent: ${p.error}` : conn.online ? "Sending…" : "Waiting for connection…"),
              p.error ? h("button", { class: "pending-btn", onclick: () => conn.resend(p.seq) }, "Retry") : null,
              h("button", { class: "pending-btn", onclick: () => editPrompt(p.text, { taken: () => withdraw(p) }) }, "Edit"),
            ),
          ),
        ),
    );
  }

  // ---- text size: the A−/A+ bar, or a pinch outside zoomable boxes ----
  const dist = (e: TouchEvent) =>
    Math.hypot(e.touches[0].clientX - e.touches[1].clientX, e.touches[0].clientY - e.touches[1].clientY) || 1;
  const midpoint = (e: TouchEvent) => ({
    x: (e.touches[0].clientX + e.touches[1].clientX) / 2,
    y: (e.touches[0].clientY + e.touches[1].clientY) / 2,
  });
  /** Ends the text-size pinch, keeping the text under its midpoint there through the last reflow. */
  function endFontPinch(save: boolean) {
    const p = fontPinch;
    if (!p) return;
    if (save && !zoomLocked()) {
      setTextPx(textPx());
      keepFocal(scroller, p.anchor, p.mid.y);
    }
    scroller.style.touchAction = p.touchAction;
    scroller.style.overflowAnchor = p.overflowAnchor;
    fontPinch = null;
    pinned = atBottom();
  }
  scroller.addEventListener("touchstart", (e) => {
    if (zoomLocked()) {
      endFontPinch(false);
      return;
    }
    const onZoomBox = [...e.touches].some((t) => (t.target as Element).closest(".zbox"));
    if (e.touches.length === 2 && !onZoomBox) {
      const mid = midpoint(e);
      fontPinch = {
        d0: dist(e),
        f0: textPx(),
        anchor: captureFocal(scroller, mid.x, mid.y),
        mid,
        touchAction: scroller.style.touchAction,
        overflowAnchor: scroller.style.overflowAnchor,
      };
      // The second touch claims the gesture: the browser must not scroll or anchor underneath the
      // text-size change, and the scroller must not follow the bottom while it reflows.
      scroller.style.touchAction = "none";
      scroller.style.overflowAnchor = "none";
      pinned = false;
      parked = null;
      stopGlide();
    }
  }, { passive: true });
  scroller.addEventListener("touchmove", (e) => {
    if (zoomLocked()) {
      endFontPinch(false);
      return;
    }
    if (!fontPinch || e.touches.length < 2) return;
    if (e.cancelable) e.preventDefault();
    fontPinch.mid = midpoint(e);
    previewTextPx(fontPinch.f0 * (dist(e) / fontPinch.d0));
    grow();
    if (!keepFocal(scroller, fontPinch.anchor, fontPinch.mid.y)) {
      fontPinch.anchor = captureFocal(scroller, fontPinch.mid.x, fontPinch.mid.y);
    }
  }, { passive: false });
  scroller.addEventListener("touchend", (e) => {
    if (fontPinch && e.touches.length < 2) endFontPinch(true);
  });
  scroller.addEventListener("touchcancel", () => endFontPinch(true));

  // ---- swipes over the conversation: right to the home page, left to the session page ----
  // The chat follows the finger a little, and springs back if let go short. Left alone: a swipe from
  // the screen's edge (the phone's back gesture), one in a table or code box that pans sideways
  // (it is the box's), two fingers, and one while text is being selected.
  const wrap = scroller.parentElement as HTMLElement;
  let swipe: { x0: number; y0: number; dx: number; axis: "x" | "y" | null } | null = null;
  const pans = (t: Element) => !!t.closest(".zbox.more-left, .zbox.more-right, .zbox.zoomed");
  const followFinger = (dx: number) => {
    wrap.style.transform = dx ? `translateX(${dx * 0.5}px)` : "";
    wrap.style.opacity = dx ? String(1 - Math.min(0.4, Math.abs(dx) / 400)) : "";
  };
  scroller.addEventListener("touchstart", (e) => {
    const t = e.touches[0];
    const edge = t.clientX < SWIPE_EDGE || t.clientX > innerWidth - SWIPE_EDGE;
    const selecting = !(getSelection()?.isCollapsed ?? true);
    swipe = e.touches.length === 1 && !edge && !selecting && !pans(e.target as Element) ? { x0: t.clientX, y0: t.clientY, dx: 0, axis: null } : null;
  }, { passive: true });
  scroller.addEventListener("touchmove", (e) => {
    if (!swipe) return;
    if (e.touches.length !== 1) {
      swipe = null;
      followFinger(0);
      return;
    }
    const dx = e.touches[0].clientX - swipe.x0;
    const dy = e.touches[0].clientY - swipe.y0;
    if (!swipe.axis && Math.hypot(dx, dy) > SWIPE_SLOP) swipe.axis = Math.abs(dx) > Math.abs(dy) * 1.5 ? "x" : "y";
    if (swipe.axis !== "x") return;
    if (e.cancelable) e.preventDefault();
    stopGlide();
    swipe.dx = dx;
    wrap.style.transition = "none";
    followFinger(dx);
  }, { passive: false });
  const endSwipe = () => {
    const dx = swipe?.axis === "x" ? swipe.dx : 0;
    swipe = null;
    wrap.style.transition = "";
    followFinger(0);
    if (dx >= SWIPE_GO) location.hash = "#/";
    else if (dx <= -SWIPE_GO) page.show();
  };
  scroller.addEventListener("touchend", endSwipe);
  scroller.addEventListener("touchcancel", endSwipe);

  // ---- actions ----
  function goBack() {
    const main = meta?.aside?.main;
    location.hash = sub ? `#/chat/${pane}` : main ? `#/chat/${main}` : "#/";
  }
  function endSession() {
    const s = sessionOf(pane);
    const p = s ? sessionPanes(s).all.find((x) => x.pane.key === pane)?.pane : null;
    const whole = !s || endsWholeSession(s, p);
    const what = meta?.aside
      ? "End this aside? Its subprocess stops and its conversation is discarded."
      : whole
        ? `End the tmux session "${meta?.session}"? The agent, its subprocesses and any asides stop.`
        : `End this agent pane in "${meta?.session}"? Its subprocesses and asides stop; other panes in the session keep running.`;
    if (confirm(what)) {
      conn.send({ t: "kill", pane });
      goBack();
    }
  }

  async function shareAll(text: string) {
    const name = (meta?.agent?.title || meta?.session || "conversation").replace(/[^\w.-]+/g, "-").slice(0, 60);
    await shareText(meta?.agent?.title || meta?.session || "Conversation", text, `${name}.md`);
  }

  // ---- wiring ----
  // A view task sends only for its own pane and subagent: a message already on its way when the
  // user opened another conversation must not replace this one.
  const forThisView = (m: { pane: string; sub: string | null }) => m.pane === pane && (m.sub ?? null) === sub;
  const off = conn.on((m: ServerMsg) => {
    switch (m.t) {
      case "chat.meta":
        if (forThisView(m)) updateMeta(m);
        break;
      case "chat.reset":
        if (!forThisView(m)) break;
        setScreenMode(false);
        reset(m.start, m.events, m.lead, m.next === undefined || m.next === null);
        break;
      case "chat.append":
        if (!forThisView(m)) break;
        append(m.events);
        break;
      case "chat.older":
        if (!forThisView(m)) break;
        prepend(m.start, m.events);
        break;
      case "chat.export":
        if (!forThisView(m)) break;
        shareAll(m.text);
        break;
      case "queue.failed":
        if (m.pane !== pane) break;
        toast(m.error, "error");
        // Back in the composer, unless something new was typed there meanwhile.
        if (m.text && !input.value.trim() && !files.length) editPrompt(m.text);
        break;
      case "withdrawn":
        // It reached the agent before it could be taken back: the edit replaces it.
        if (m.client === conn.client && m.seq === withdrawing?.seq && m.typed && !editing && input.value.trim()) {
          setEditing(quoteOf(splitHandsFreePrompt(splitEdit(splitAttachments(withdrawing.text).text).text).text));
        }
        if (m.seq === withdrawing?.seq) withdrawing = null;
        break;
      case "queue.taken":
        if (m.pane !== pane) break;
        if (taking.get(m.id) === "edit") editPrompt(m.text);
        else toast("Removed from the queue");
        taking.delete(m.id);
        break;
      case "push_state":
        if (m.endpoint === pushEndpoint) {
          push = m.prefs ? { endpoint: m.endpoint, prefs: m.prefs, sessions: m.sessions ?? {} } : null;
          renderNotify();
        }
        break;
      case "chat.suggest":
        if (!forThisView(m)) break;
        suggestions = m.items;
        renderQuick();
        break;
      case "chat.usage":
        if (!forThisView(m)) break;
        usage = m.usage;
        renderUsage();
        if (usageSheet && !usageSheet.update(usage, meta)) usageSheet = null;
        page.changed();
        break;
      case "chat.screen":
        if (!forThisView(m)) break;
        setScreenMode(true);
        showScreen(m.blocks);
        break;
      case "voice.read_audio":
        if (m.id === activeReadId) activeReadPlayer?.enqueue(m.pcm16, m.sample_rate);
        break;
      case "voice.read_end":
        if (m.id === activeReadId) activeReadPlayer?.markEnded();
        break;
      case "voice.read_error": {
        if (m.id !== activeReadId) break;
        const hadAudio = Boolean(activeReadPlayer?.receivedAny);
        const fallbackText = activeReadFallbackText;
        const target = reading;
        activeReadId = 0;
        activeReadFallbackText = "";
        activeReadPlayer?.stop();
        activeReadPlayer = null;
        if (!hadAudio && target && canSpeak() && fallbackText) {
          startBrowserRead(target, fallbackText);
        } else {
          reading = null;
          if (target) refreshRead(target);
          toast(m.text, "error");
        }
        break;
      }
      case "tree":
        renderQuick();
        page.changed();
        break;
      case "gone":
        if (m.pane === pane) {
          toast("That pane has closed", "error");
          location.hash = "#/";
        }
        break;
    }
  });
  const offOutbox = conn.onOutbox(renderPending);
  const offStatus = conn.onStatus((online) => {
    renderPending(conn.outbox());
    renderTyping();
    if (!online && activeReadId) stopReading(false);
  });
  const offLocked = conn.onLocked(() => {
    if (activeReadId || reading) stopReading(false);
  });
  const offSub = onSubscriptionChange((ep) => {
    if (filesClosed) return;
    ++notifySeq;
    pushEndpoint = ep;
    if (!ep) {
      push = null;
      renderNotify();
    }
  });
  const automationTicker = window.setInterval(() => refreshAutomation(automationBox), 1000);
  conn.open({ t: "chat", pane, sub });
  if (!readOnly) hands.restore();
  if (!sub) clearNotifications(pane);
  if (!readOnly) {
    void loadFiles();
    input.value = getDraft(pane);
    setEditing(getDraftEdit(pane));
    if (input.value) requestAnimationFrame(grow);
    if (takeFilled(pane)) toast("Review the text, then send it");
    // Opened to reply from the home page: the keyboard comes up at once.
    // Shared from another app: its text after what was typed, its files attached.
    const shared = takeShared(pane);
    if (shared) {
      if (shared.text) input.value = input.value.trim() ? `${input.value.trimEnd()}\n\n${shared.text}` : shared.text;
      setDraft(pane, input.value);
      requestAnimationFrame(grow);
      addFiles(shared.files);
      toast("Review what was shared, then send it");
    }
  }
  // A reply that arrived while the page was hidden is seen when the user comes back to it.
  const onVisible = () => {
    if (document.visibilityState !== "visible") {
      if (activeReadId) stopReading();
      return;
    }
    if (!readOnly && meta && meta.state !== "working") markSeen();
  };
  document.addEventListener("visibilitychange", onVisible);

  return () => {
    filesClosed = true;
    for (const f of files) if (f.thumb) URL.revokeObjectURL(f.thumb);
    if (openSettled) {
      const spot = chatSpots.get(spotKey);
      if (spot) spot.at = capturePosition();
    }
    clearTimeout(flashTimer);
    clearTimeout(panelTimer);
    clearTimeout(scrollJumps);
    clearInterval(automationTicker);
    document.removeEventListener("visibilitychange", onVisible);
    off();
    offOutbox();
    offStatus();
    offLocked();
    offSub();
    olderObserver.disconnect();
    sizes.disconnect();
    flushDraft();
    cancelDictation();
    completion?.stop();
    hands.close();
    disposeZoomBoxes(root);
    page.remove();
    stopGlide();
    if (reading || activeReadId) stopReading();
    window.removeEventListener("mobimux:textsize", textSizeChanged);
    conn.open(null);
  };
}
