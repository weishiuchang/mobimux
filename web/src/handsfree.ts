// Hands-free: in an open chat, each new reply (or question) is read aloud, then the microphone
// listens for the user's answer and sends it, so the phone can be used without looking or
// tapping. The screen stays on meanwhile. It lasts until turned off or the chat is left.

import { h, toast } from "./dom";
import { crossIcon, micIcon } from "./icons";
import { speak, speakable, stopSpeaking } from "./speak";
import { listen } from "./speech";
import type { Dialog } from "./types";

/** How long after the agent stops before its reply is read: its last words may still be on the
 * way. */
const READ_AFTER_MS = 800;

const NUMBERS = ["zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine"];
const ORDINALS = ["", "first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth"];

const words = (s: string) =>
  s
    .toLowerCase()
    .replace(/[^\p{L}\p{N}\s]/gu, " ")
    .split(/\s+/)
    .filter(Boolean);

/** The option an answer names: by its number ("two", "2", "the second"), else by its label's
 * start ("yes" picks "Yes", the first option starting so). Null when it names none. */
function optionSaid(said: string, options: Dialog["options"]): number | null {
  const heard = words(said);
  for (const w of heard) {
    const n = /^\d+$/.test(w) ? Number(w) : Math.max(NUMBERS.indexOf(w), ORDINALS.indexOf(w));
    if (n > 0 && options.some((o) => o.n === n)) return n;
  }
  const phrase = heard.join(" ");
  if (!phrase) return null;
  const hit = options.find((o) => {
    const label = words(o.label).join(" ");
    return label === phrase || label.startsWith(`${phrase} `) || phrase.startsWith(`${label} `);
  });
  return hit?.n ?? null;
}

interface HandsFreeChat {
  /** The agent's state (`working`, `idle`, `asking`), and the question it waits on, if any. */
  state(): { state: string; dialog: Dialog | null };
  /** The rendered text of the agent's latest reply. */
  lastReply(): HTMLElement | null;
  /** Whether the user is having a reply read with its own button. */
  reading(): boolean;
  send(text: string): void;
  answer(n: number): void;
}

/** Hands-free for one chat: a bar to show above the composer while it is on, and the hooks the
 * chat calls. */
export function handsFree(chat: HandsFreeChat) {
  let on = false;
  let wake: { release(): Promise<void> } | null = null;
  let hearing: { stop(): void } | null = null;
  let timer = 0;
  /** Counts what hands-free reads, so the end of something stopped part way is not taken for the
   * end of what it reads now. */
  let said = 0;

  const status = h("span", { class: "hands-status", "aria-live": "polite" });
  const talk = h("button", { class: "hands-talk", hidden: true, onclick: () => hear() }, "Talk");
  const bar = h(
    "div",
    { class: "hands-bar", hidden: true },
    h("span", { class: "hands-icon" }, micIcon()),
    h("span", { class: "hands-text" }, h("b", null, "Hands-free"), status),
    talk,
    h("button", { class: "icon", title: "Turn hands-free off", "aria-label": "Turn hands-free off", onclick: () => set(false) }, crossIcon()),
  );

  const show = (text: string, canTalk = false) => {
    status.textContent = text;
    talk.hidden = !canTalk;
  };

  function quiet() {
    clearTimeout(timer);
    hearing?.stop();
    hearing = null;
    said++;
    stopSpeaking();
  }

  function set(next: boolean) {
    if (next === on) return;
    on = next;
    bar.hidden = !on;
    quiet();
    if (!on) {
      void wake?.release();
      wake = null;
      return;
    }
    // The screen stays on: a phone that sleeps stops the page, and with it the listening.
    const nav = navigator as Navigator & { wakeLock?: { request(type: "screen"): Promise<{ release(): Promise<void> }> } };
    nav.wakeLock?.request("screen").then(
      (lock) => (on ? (wake = lock) : void lock.release()),
      () => {},
    );
    next_(false);
  }

  /** Reads `text` aloud, then runs `then`, unless something else was read or said meanwhile. */
  function say(text: string, then: () => void) {
    const mine = ++said;
    show("Reading aloud…");
    speak(text, (problem) => {
      if (!on || mine !== said || chat.reading()) return;
      // Not read aloud: say why, and leave Talk to go on.
      if (problem) show(problem, true);
      else then();
    });
  }

  /** What comes next, from the agent's state: its question read and answered; its reply read
   * (when `read`) and a prompt heard; or, while it works, nothing yet. */
  function next_(read: boolean) {
    if (!on) return;
    const { state, dialog } = chat.state();
    if (dialog) {
      const options = dialog.options.map((o) => `${o.n}: ${o.label}.`).join(" ");
      return say(`${dialog.question || "The agent is asking"}. ${options}`, hear);
    }
    if (state === "working") {
      quiet();
      return show("Waiting for the agent…");
    }
    const reply = read ? chat.lastReply() : null;
    if (reply) say(speakable(reply), hear);
    else hear();
  }

  /** Listens for one answer: a pause ends it. */
  function hear() {
    if (!on || hearing) return;
    show("Listening…");
    let text = "";
    hearing = listen(
      (s) => {
        text = s;
        show(`Heard: ${s}`);
      },
      (problem) => {
        hearing = null;
        if (!on) return;
        if (problem) toast(problem, "error");
        if (problem || !text.trim()) return show(problem ? "Tap Talk to try again" : "Heard nothing. Tap Talk to speak", true);
        answer(text.trim());
      },
      { once: true },
    );
  }

  function answer(text: string) {
    const { dialog } = chat.state();
    if (dialog) {
      const n = optionSaid(text, dialog.options);
      if (n === null) return say(`"${text}" is not one of the answers. Say its number.`, hear);
      chat.answer(n);
    } else chat.send(text);
    show("Sent. Waiting for the agent…");
  }

  return {
    bar,
    get on() {
      return on;
    },
    set,
    /** The agent's state changed: read what is new, or wait while it works. */
    changed(state: string) {
      if (!on) return;
      clearTimeout(timer);
      if (state === "working") next_(false);
      else timer = window.setTimeout(() => next_(true), READ_AFTER_MS);
    },
    /** The chat is closing. */
    close() {
      set(false);
    },
  };
}
