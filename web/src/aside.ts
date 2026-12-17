// A new aside: the selected reply and prompt, the chosen context mode, and a composer for its
// first question. Sending starts the read-only session and replaces this page with its chat.

import { NEW_ASIDE_KEY } from "./chat";
import { ASIDE_MODES, type AsideMode } from "./asidemode";
import { conn } from "./conn";
import { clearable, h } from "./dom";
import { renderMarkdown } from "./markdown";
import { pathCompletion } from "./pathcomplete";
import type { ServerMsg } from "./types";

interface NewAside {
  pane: string;
  /** The reply's index among the conversation's events. */
  at: number;
  prompt: string;
  reply: string;
  session: string;
  mode: AsideMode;
}

export function newAsideView(root: HTMLElement, pane: string, at: number): () => void {
  let about: NewAside | null = null;
  try {
    const saved = JSON.parse(sessionStorage.getItem(NEW_ASIDE_KEY) ?? "null") as NewAside | null;
    if (saved && saved.pane === pane && saved.at === at) about = { ...saved, mode: saved.mode ?? "turn" };
  } catch {
    about = null;
  }
  const back = () => (location.hash = `#/chat/${pane}`);
  const header = h(
    "header",
    null,
    h("button", { class: "icon back", title: "Back", onclick: back }, "‹"),
    h("div", { class: "titles" }, h("div", { class: "title" }, "New aside"), h("div", { class: "subtitle" }, about?.session ?? "")),
  );
  const bar = h("div", { class: "aside-bar" }, h("span", { class: "aside-bar-text" }, "Ask about this reply · the main conversation does not see this"));
  const scroller = h("div", { class: "chat" });
  const scrollerOf = () => scroller;
  const turnBox = h("div", { class: "turn forked" });
  if (about) {
    if (about.prompt) turnBox.append(h("div", { class: "msg user" }, h("div", { class: "bubble" }, about.prompt)));
    turnBox.append(h("div", { class: "msg agent" }, h("div", { class: "bubble" }, renderMarkdown(about.reply, scrollerOf))));
  } else {
    turnBox.append(h("div", { class: "status" }, `Reply ${at} of the conversation`));
  }
  const sent = h("div");
  const typing = h(
    "div",
    { class: "msg agent typing", hidden: true },
    h("div", { class: "bubble" }, h("span", { class: "tdot" }), h("span", { class: "tdot" }), h("span", { class: "tdot" })),
  );
  const mode = h(
    "select",
    { class: "aside-mode", "aria-label": "Aside mode", onchange: () => { if (about) about.mode = mode.value as AsideMode; } },
    ...ASIDE_MODES.map((m) => h("option", { value: m.id, selected: (about?.mode ?? "turn") === m.id }, m.name)),
  );
  scroller.append(
    turnBox,
    h("div", { class: "aside-mode-row" }, h("label", null, "Context ", mode), h("div", { class: "status" }, "The aside can read files but not change them.")),
    sent,
    typing,
  );
  const input = h("textarea", { rows: 1, placeholder: "Ask about this reply", enterkeyhint: "enter", autofocus: true });
  const sendBtn = h("button", { class: "send", title: "Ask", onclick: () => ask() }, "➤");
  const composer = h("div", { class: "composer" }, clearable(input), sendBtn);
  // The aside reads files in the conversation's folder: their names complete from there.
  const completion = pathCompletion(input, { pane }, () => grow());
  root.append(header, bar, h("div", { class: "chat-wrap" }, scroller), completion.box, composer);
  requestAnimationFrame(() => (scroller.scrollTop = scroller.scrollHeight));
  input.focus();

  const grow = () => {
    input.style.height = "auto";
    input.style.height = `${Math.min(input.scrollHeight, 160)}px`;
  };
  input.addEventListener("input", grow);
  input.addEventListener("keydown", (e) => {
    if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      ask();
    }
  });

  let asking = false;
  function ask() {
    const question = input.value.trim();
    if (!question || asking) return;
    asking = true;
    completion.hide();
    input.disabled = sendBtn.disabled = true;
    const note = h("div", { class: "pending-note" }, mode.value === "summary" ? "Summarizing the conversation…" : "Starting the aside…");
    sent.replaceChildren(h("div", { class: "msg user pending" }, h("div", { class: "bubble" }, question), note));
    typing.hidden = false;
    scroller.scrollTop = scroller.scrollHeight;
    conn.send({ t: "aside", pane, at, mode: mode.value as AsideMode, question });
  }

  // `created` opens the aside (main.ts); an error lets the user try again.
  const off = conn.on((m: ServerMsg) => {
    if (m.t === "aside_progress" && asking && m.pane === pane) {
      const note = sent.querySelector(".pending-note");
      if (note) note.textContent = m.stage === "summarizing" ? "Summarizing the conversation…" : "Starting the aside…";
    }
    if (m.t === "error" && asking) {
      asking = false;
      input.disabled = sendBtn.disabled = false;
      sent.replaceChildren();
      typing.hidden = true;
    }
  });
  return () => {
    off();
    completion.stop();
  };
}
