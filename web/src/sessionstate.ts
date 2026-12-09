// Per-session client state shared by every surface that edits a session's follow-ups: the
// Follow-ups sheet, the chat title's session sheet, and the session settings pane. The server
// remains authoritative; its tree and chat.meta updates refresh these objects in place.

import { conn } from "./conn";
import type { SessionFollowups } from "./types";

/** A complete, independent copy of a session's follow-up choices. */
export function normalizeFollowups(s?: SessionFollowups | null): SessionFollowups {
  const a = s?.actions;
  const options = <T,>(o: T | null | undefined): T | null => (o ? { ...o } : null);
  return {
    // Independent objects, so editing the store never mutates the tree's copy.
    reviewers: Object.fromEntries(
      Object.entries(s?.reviewers ?? {}).map(([id, r]) => [id, { ...r }]),
    ),
    files_changed: s?.files_changed ?? true,
    project_dir: s?.project_dir ?? "",
    actions: {
      branch: { enabled: a?.branch?.enabled ?? false, options: options(a?.branch?.options) },
      ai: { enabled: a?.ai?.enabled ?? false, options: options(a?.ai?.options) },
      add: { enabled: a?.add?.enabled ?? false, options: options(a?.add?.options) },
      commit: { enabled: a?.commit?.enabled ?? false, options: options(a?.commit?.options) },
      push: { enabled: a?.push?.enabled ?? false, options: options(a?.push?.options) },
      shell: { enabled: a?.shell?.enabled ?? false, options: options(a?.shell?.options) },
    },
  };
}

interface Entry {
  value: SessionFollowups;
  listeners: Set<() => void>;
}

const entries = new Map<string, Entry>();

function entry(key: string): Entry {
  let e = entries.get(key);
  if (!e) {
    e = { value: normalizeFollowups(), listeners: new Set() };
    entries.set(key, e);
  }
  return e;
}

/** The one client-side object for `key`, seeded from the server the first time it is used. */
export function sessionFollowups(
  key: string,
  initial?: SessionFollowups | null,
): SessionFollowups {
  let e = entries.get(key);
  if (!e) {
    e = { value: normalizeFollowups(initial), listeners: new Set() };
    entries.set(key, e);
  }
  return e.value;
}

/** Updates a session's object in place when the server sends its version. */
export function syncSessionFollowups(
  key: string,
  server?: SessionFollowups | null,
): void {
  if (!key || !server) return;
  const e = entries.get(key);
  if (!e) return;
  const next = normalizeFollowups(server);
  if (JSON.stringify(e.value) === JSON.stringify(next)) return;
  e.value.reviewers = next.reviewers;
  e.value.files_changed = next.files_changed;
  e.value.project_dir = next.project_dir;
  e.value.actions = next.actions;
  for (const l of e.listeners) l();
}

/** Calls `listener` whenever the session's shared object changes, here or from the server. */
export function subscribeSessionFollowups(key: string, listener: () => void): () => void {
  const e = entry(key);
  e.listeners.add(listener);
  return () => e.listeners.delete(listener);
}

/** Saves the session's shared object through `pane`, and tells every open surface first. */
export function saveSessionFollowups(pane: string, key: string): void {
  const e = entries.get(key);
  if (!e) return;
  for (const l of e.listeners) l();
  conn.send({ t: "followup_session_save", pane, config: e.value });
}

/** Mutates the shared object, updates every surface, and saves it (last write wins). */
export function updateSessionFollowups(
  pane: string,
  key: string,
  change: (config: SessionFollowups) => void,
): void {
  const e = entry(key);
  change(e.value);
  saveSessionFollowups(pane, key);
}

/** Moves a session's state when a rename changes its key. */
export function renameSessionFollowups(from: string, to: string): void {
  if (from === to) return;
  const e = entries.get(from);
  if (!e) return;
  entries.delete(from);
  const existing = entries.get(to);
  if (existing) {
    existing.value.reviewers = e.value.reviewers;
    existing.value.files_changed = e.value.files_changed;
    existing.value.project_dir = e.value.project_dir;
    existing.value.actions = e.value.actions;
    for (const l of e.listeners) existing.listeners.add(l);
    for (const l of existing.listeners) l();
    return;
  }
  entries.set(to, e);
}

/** Drops state for sessions that no longer exist and no open surface is using. An open editor
 * keeps its object even if a tmux listing briefly misses the session, so a save cannot replace
 * the session's real choices with defaults. */
export function pruneSessionFollowups(keys: Set<string>): void {
  for (const [key, e] of entries) {
    if (!keys.has(key) && e.listeners.size === 0) entries.delete(key);
  }
}