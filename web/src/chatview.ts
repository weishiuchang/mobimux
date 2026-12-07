// What chats show on this device: thinking, tool calls, extensions' notes and the terminal's
// footer. The Settings page holds this device's defaults; a session may have its own, from its
// session page. Both are kept in local storage, never on the server.

/** The things a chat can show or hide. */
export type ViewKey = "thinking" | "tools" | "notes" | "footer";
export type ChatView = Record<ViewKey, boolean>;

export const DEFAULT_VIEW: ChatView = { thinking: true, tools: false, notes: false, footer: true };

/** Each switch: what it shows, its label and its hint. `typed`: only for chats that can be typed
 * into (the footer). */
export const VIEW_ROWS: { key: ViewKey; label: string; hint: string; typed: boolean }[] = [
  { key: "thinking", label: "Show thinking", hint: "", typed: false },
  { key: "tools", label: "Show tool calls", hint: "", typed: false },
  { key: "notes", label: "Show notes from extensions", hint: "What the agent's extensions show in the conversation, under their name in brackets", typed: false },
  { key: "footer", label: "Show the terminal's footer", hint: "What the agent shows below its input box", typed: true },
];

/** This device's defaults, when changed from DEFAULT_VIEW. */
const DEFAULTS_KEY = "mobimux.chatView";
/** Sessions with their own, by session key, oldest change first. */
const SESSIONS_KEY = "mobimux.chatViewSessions";
/** Past this many sessions with their own, the oldest change is forgotten. */
const MAX_SESSIONS = 200;

/** A stored view, whatever was kept, with anything missing or not a switch from DEFAULT_VIEW. */
function parse(v: unknown): ChatView {
  const o = (v && typeof v === "object" ? v : {}) as Partial<Record<ViewKey, unknown>>;
  const view = { ...DEFAULT_VIEW };
  for (const k of Object.keys(view) as ViewKey[]) if (typeof o[k] === "boolean") view[k] = o[k];
  return view;
}

function read(key: string): unknown {
  try {
    return JSON.parse(localStorage.getItem(key) ?? "null");
  } catch {
    return null;
  }
}

function sameView(a: ChatView, b: ChatView): boolean {
  return (Object.keys(a) as ViewKey[]).every((k) => a[k] === b[k]);
}

/** What chats show on this device unless their session has its own. */
export function viewDefaults(): ChatView {
  return parse(read(DEFAULTS_KEY));
}

export function setViewDefaults(view: ChatView) {
  if (sameView(view, DEFAULT_VIEW)) localStorage.removeItem(DEFAULTS_KEY);
  else localStorage.setItem(DEFAULTS_KEY, JSON.stringify(view));
}

/** The sessions with their own, by session key. */
export function sessionViews(): Map<string, ChatView> {
  const stored = read(SESSIONS_KEY);
  const out = new Map<string, ChatView>();
  if (stored && typeof stored === "object") for (const [k, v] of Object.entries(stored)) out.set(k, parse(v));
  return out;
}

function saveSessions(views: Map<string, ChatView>) {
  if (!views.size) localStorage.removeItem(SESSIONS_KEY);
  else localStorage.setItem(SESSIONS_KEY, JSON.stringify(Object.fromEntries(views)));
}

/** Gives a session its own view, or with null has it follow the defaults again. */
export function setSessionView(key: string, view: ChatView | null) {
  const views = sessionViews();
  views.delete(key);
  if (view) views.set(key, view);
  for (const old of views.keys()) {
    if (views.size <= MAX_SESSIONS) break;
    views.delete(old);
  }
  saveSessions(views);
}

/** A renamed session keeps its own view. */
export function renameSessionView(from: string, to: string) {
  const views = sessionViews();
  const view = views.get(from);
  if (!view) return;
  views.delete(from);
  views.set(to, view);
  saveSessions(views);
}

/** What a session's chats show: its own view, or the defaults. */
export function viewOf(key: string | null): ChatView {
  return (key && sessionViews().get(key)) || viewDefaults();
}

/** What a view shows, in a few words. */
export function viewSummary(view: ChatView): string {
  const on = VIEW_ROWS.filter((r) => view[r.key]).map((r) => r.label.replace(/^Show (the )?/, ""));
  return on.length ? on.join(", ") : "only the conversation";
}
