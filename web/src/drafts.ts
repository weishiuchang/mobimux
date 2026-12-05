// What the user has typed (and the files attached) but not sent, per pane, kept on this device so
// it is still there after leaving the chat or closing the app. Drafts of panes that are gone are
// dropped.

import type { Attachment } from "./attach";

const PREFIX = "mobimux.draft.";
const FILES = "mobimux.draftFiles.";
/** The start of the sent message a draft replaces, when it is an edit of one. */
const EDIT = "mobimux.draftEdit.";
/** The pane whose draft an aside just filled, so its chat asks the user to review it. */
const FILLED = "mobimux.draftFilled";
/** The pane the user swiped to reply to from the home page, so its chat opens ready to type. */
const REPLY = "mobimux.reply";

export function getDraft(pane: string): string {
  return localStorage.getItem(PREFIX + pane) ?? "";
}

export function setDraft(pane: string, text: string) {
  if (text.trim()) localStorage.setItem(PREFIX + pane, text);
  else localStorage.removeItem(PREFIX + pane);
}

/** Adds text from an aside to a pane's draft, to be reviewed before it is sent. */
export function fillDraft(pane: string, text: string) {
  const now = getDraft(pane).trimEnd();
  setDraft(pane, now ? `${now}\n\n${text}` : text);
  sessionStorage.setItem(FILLED, pane);
}

/** Whether an aside filled this pane's draft since the chat was last opened; asking clears it. */
export function takeFilled(pane: string): boolean {
  if (sessionStorage.getItem(FILLED) !== pane) return false;
  sessionStorage.removeItem(FILLED);
  return true;
}

/** Opens a pane's chat ready to type a reply. */
export function replyTo(pane: string) {
  sessionStorage.setItem(REPLY, pane);
  location.hash = `#/chat/${pane}`;
}

/** Whether the chat of this pane was opened to reply; asking clears it. */
export function takeReply(pane: string): boolean {
  if (sessionStorage.getItem(REPLY) !== pane) return false;
  sessionStorage.removeItem(REPLY);
  return true;
}

/** Files uploaded for a pane's draft, not yet sent. */
export function getDraftFiles(pane: string): Attachment[] {
  try {
    return JSON.parse(localStorage.getItem(FILES + pane) ?? "[]") as Attachment[];
  } catch {
    return [];
  }
}

export function setDraftFiles(pane: string, files: Attachment[]) {
  if (files.length) localStorage.setItem(FILES + pane, JSON.stringify(files));
  else localStorage.removeItem(FILES + pane);
}

/** The quoted start of the message a pane's draft replaces, or null when it is not an edit. */
export function getDraftEdit(pane: string): string | null {
  return localStorage.getItem(EDIT + pane);
}

export function setDraftEdit(pane: string, quote: string | null) {
  if (quote) localStorage.setItem(EDIT + pane, quote);
  else localStorage.removeItem(EDIT + pane);
}

/** Drops the drafts of panes not in `panes`. */
export function pruneDrafts(panes: Set<string>) {
  for (let i = localStorage.length - 1; i >= 0; i--) {
    const key = localStorage.key(i);
    const prefix = [PREFIX, FILES, EDIT].find((p) => key?.startsWith(p));
    if (key && prefix && !panes.has(key.slice(prefix.length))) localStorage.removeItem(key);
  }
}
