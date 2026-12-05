// Completing file and folder names in the composer: the word at the cursor, when it looks like a
// path (has a "/", or starts with "~" or ".") or is three letters or more, is completed from the
// agent's working folder on the server. Matches show in a list above the composer; a tap (or Tab,
// for the first) puts one in. A folder keeps the list open on its contents.

import { conn } from "./conn";
import { h } from "./dom";
import { fileIcon, folderIcon } from "./icons";
import type { ServerMsg } from "./types";

/** How long typing must pause before the server is asked. */
const WAIT_MS = 120;

interface Item {
  text: string;
  dir: boolean;
}

/** The word at the cursor: where it starts, and its text. Null when the cursor is inside a word,
 * or there is a selection. */
function wordAt(input: HTMLTextAreaElement | HTMLInputElement): { start: number; text: string } | null {
  const end = input.selectionStart ?? 0;
  if (end !== input.selectionEnd) return null;
  const after = input.value.charAt(end);
  if (after && !/\s/.test(after)) return null;
  const before = input.value.slice(0, end);
  const start = before.search(/\S*$/);
  return { start, text: before.slice(start) };
}

/** Whether a word is worth completing. */
function wanted(word: string): boolean {
  if (word.includes("://")) return false;
  if (word.includes("/") || word.startsWith("~") || word.startsWith(".")) return word.length >= 1;
  return word.length >= 3;
}

/** Adds completion to `input`, a pane's composer (or a field asking for a path). `changed` runs after a completion is put in.
 * Returns the list's element (to place above the composer), and a function that ends it all. */
export function pathCompletion(input: HTMLTextAreaElement | HTMLInputElement, pane: string, changed: () => void): { box: HTMLElement; hide: () => void; stop: () => void } {
  const box = h("div", { class: "completions", role: "listbox", "aria-label": "Files and folders", hidden: true });
  let items: Item[] = [];
  let timer = 0;
  /** A word the user dismissed with Escape: no list for it again. */
  let dismissed: string | null = null;

  function hide() {
    clearTimeout(timer);
    items = [];
    box.hidden = true;
    box.replaceChildren();
  }

  function ask() {
    clearTimeout(timer);
    const word = wordAt(input);
    if (!word || !wanted(word.text) || word.text === dismissed) {
      hide();
      return;
    }
    timer = window.setTimeout(() => conn.send({ t: "complete", pane, text: word.text }), WAIT_MS);
  }

  function choose(item: Item) {
    const word = wordAt(input);
    if (!word) return hide();
    const tail = item.dir ? "" : " ";
    const before = input.value.slice(0, word.start) + item.text + tail;
    input.value = before + input.value.slice(word.start + word.text.length);
    input.setSelectionRange(before.length, before.length);
    input.focus();
    changed();
    if (item.dir) conn.send({ t: "complete", pane, text: item.text });
    else hide();
  }

  function show(list: Item[]) {
    items = list;
    if (!list.length) return hide();
    box.replaceChildren(
      ...list.map((item) => {
        const cut = item.text.replace(/\/$/, "").lastIndexOf("/") + 1;
        const row = h(
          "button",
          { class: "completion", role: "option", type: "button" },
          item.dir ? folderIcon() : fileIcon(),
          h("span", { class: "completion-text" }, h("span", { class: "completion-dir" }, item.text.slice(0, cut)), item.text.slice(cut)),
        );
        // Keeps the keyboard up: the tap must not take the focus from the message box.
        row.addEventListener("pointerdown", (e) => e.preventDefault());
        row.addEventListener("mousedown", (e) => e.preventDefault());
        row.onclick = () => choose(item);
        return row;
      }),
    );
    box.hidden = false;
    box.scrollTop = 0;
  }

  const onInput = () => {
    dismissed = null;
    ask();
  };
  const onKey = (e: KeyboardEvent) => {
    if (box.hidden) return;
    if (e.key === "Tab" && items.length) {
      e.preventDefault();
      choose(items[0]);
    } else if (e.key === "Escape") {
      e.preventDefault();
      dismissed = wordAt(input)?.text ?? null;
      hide();
    }
  };
  // Let a tap on the list land before it goes.
  const onBlur = () => window.setTimeout(() => document.activeElement !== input && hide(), 200);
  input.addEventListener("input", onInput);
  (input as HTMLElement).addEventListener("keydown", onKey);
  input.addEventListener("blur", onBlur);
  const off = conn.on((m: ServerMsg) => {
    if (m.t !== "completions" || m.pane !== pane) return;
    // Only for the word still at the cursor; a slower answer for an older one is dropped.
    if (wordAt(input)?.text === m.text && document.activeElement === input) show(m.items);
  });
  return {
    box,
    hide,
    stop() {
      hide();
      off();
      input.removeEventListener("input", onInput);
      (input as HTMLElement).removeEventListener("keydown", onKey);
      input.removeEventListener("blur", onBlur);
    },
  };
}
