// Completing file and folder names as they are typed. In a pane's fields (the composer, an aside's
// question, an answer to the agent, View file) the word at the cursor, when it looks like a path
// (has a "/", or starts with "~" or ".") or is three letters or more, is completed from the agent's
// working folder on the server. In a field for several agents, which have no one folder, only a
// word that starts with "~/" or is a path from the root ("/a/…") is completed. In the start sheet's
// folder the whole field is the path, completed from the home folder with folders only, together
// with the folders the page already knows that match it (shown at once, before the server
// answers). Matches show in a list by the field; a tap (or Tab, for the first) puts one in. A
// folder keeps the list open on its contents.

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

/** Where a field's names are completed from. */
export type Scope =
  /** Words, from the pane's folder. */
  | { pane: string }
  /** Words naming a place on their own ("~/…", "/a/…"), for a field that reaches several agents. */
  | { rooted: true }
  /** The whole field, one folder, from the home folder. */
  | { folder: FolderMode };

/** A field that holds one folder and nothing else. */
interface FolderMode {
  /** Folders the page knows (those of running agents, the home folder) that complete `typed`,
   * written the way it is (with "~/" when it starts so): shown at once, then merged with the
   * server's. */
  known(typed: string): string[];
}

/** Whether a word is worth completing. */
function wanted(word: string, rooted: boolean): boolean {
  if (word.includes("://")) return false;
  // "/compact" is a command, not a path: from the root, only once a second "/" is typed.
  if (rooted) return word.startsWith("~") || (word.startsWith("/") && word.indexOf("/", 1) > 0);
  if (word.includes("/") || word.startsWith("~") || word.startsWith(".")) return word.length >= 1;
  return word.length >= 3;
}

/** Adds completion to `input`, from `scope`. `changed` runs after a completion is put in. Returns
 * the list's element (to place by the field), and a function that ends it all. */
export function pathCompletion(
  input: HTMLTextAreaElement | HTMLInputElement,
  scope: Scope,
  changed: () => void,
): { box: HTMLElement; hide: () => void; stop: () => void } {
  const pane = "pane" in scope ? scope.pane : null;
  const folder = "folder" in scope ? scope.folder : null;
  const rooted = "rooted" in scope;
  const box = h("div", { class: "completions", role: "listbox", "aria-label": folder ? "Folders" : "Files and folders", hidden: true });
  let items: Item[] = [];
  let timer = 0;
  /** A word the user dismissed with Escape: no list for it again. */
  let dismissed: string | null = null;
  /** In folder mode, the whole field; else the word at the cursor. */
  const current = () => (folder ? { start: 0, text: input.value } : wordAt(input));
  const request = (text: string) => conn.send({ t: "complete", pane, text, folders: !!folder });
  /** The known folders for `text`, shown at once while the server is asked for the rest. */
  const knownFor = (text: string): Item[] => (folder ? folder.known(text).map((f) => ({ text: f, dir: true })) : []);

  function hide() {
    clearTimeout(timer);
    items = [];
    box.hidden = true;
    box.replaceChildren();
  }

  function ask() {
    clearTimeout(timer);
    const word = current();
    if (!word || (!folder && !wanted(word.text, rooted)) || word.text === dismissed) {
      hide();
      return;
    }
    if (folder) show(knownFor(word.text));
    // An empty folder field has only the known folders to offer.
    if (word.text) timer = window.setTimeout(() => request(word.text), WAIT_MS);
  }

  function choose(item: Item) {
    const word = current();
    if (!word) return hide();
    const tail = item.dir ? "" : " ";
    const before = input.value.slice(0, word.start) + item.text + tail;
    input.value = before + input.value.slice(word.start + word.text.length);
    input.setSelectionRange(before.length, before.length);
    input.focus();
    changed();
    if (item.dir) request(item.text);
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
      dismissed = current()?.text ?? null;
      hide();
    }
  };
  // Let a tap on the list land before it goes.
  const onBlur = () => window.setTimeout(() => document.activeElement !== input && hide(), 200);
  // A folder field offers the known folders as soon as it is focused.
  const onFocus = () => folder && ask();
  input.addEventListener("input", onInput);
  (input as HTMLElement).addEventListener("keydown", onKey);
  input.addEventListener("blur", onBlur);
  input.addEventListener("focus", onFocus);
  const off = conn.on((m: ServerMsg) => {
    if (m.t !== "completions" || m.pane !== pane) return;
    // Its sheet closed without stopping it (the back gesture): it ends here.
    if (!input.isConnected) return stop();
    // Only for the word still at the cursor; a slower answer for an older one is dropped.
    if (current()?.text !== m.text || document.activeElement !== input) return;
    // The known folders join the server's, in one order, so a folder comes before those inside it.
    const known = knownFor(m.text);
    const merged = [...known, ...m.items.filter((i) => !known.some((k) => k.text === i.text))];
    show(folder ? merged.sort((x, y) => x.text.localeCompare(y.text)) : merged);
  });
  function stop() {
    hide();
    off();
    input.removeEventListener("input", onInput);
    (input as HTMLElement).removeEventListener("keydown", onKey);
    input.removeEventListener("blur", onBlur);
    input.removeEventListener("focus", onFocus);
  }
  return { box, hide, stop };
}
