import type { Pane, Session } from "./types.js";

interface PlacedPane {
  window: Session["windows"][number];
  pane: Pane;
}

interface SessionPanes {
  /** Every pane in tmux window/pane order. */
  all: PlacedPane[];
  /** The session's first agent pane, which represents the whole session at the top level. */
  primary: PlacedPane | null;
  /** Every other pane when the session has an agent; empty for a shell-only session. */
  nested: PlacedPane[];
}

export function sessionPanes(session: Session): SessionPanes {
  const all = session.windows.flatMap((window) => window.panes.map((pane) => ({ window, pane })));
  const primary = all.find(({ pane }) => pane.agent) ?? null;
  return { all, primary, nested: primary ? all.filter(({ pane }) => pane.key !== primary.pane.key) : [] };
}

/** Whether this shell is nested in an agent session, so Free can make it a top-level session.
 * A shell-only session already is one and keeps its Rename action; auxiliary sessions have no
 * free action. */
export function freeableShell(session: Session, pane: Pane): boolean {
  if (pane.agent || session.aside || session.parent || session.reviewer) return false;
  const { all, primary } = sessionPanes(session);
  return primary !== null && all.some(({ pane: p }) => p.key === pane.key);
}

/** Whether this pane's whole window can move to another session: a shell-only session (whose
 * windows all hold shells), or a secondary window that does not hold its session's primary
 * agent. Every process in the window moves with it. Auxiliary sessions cannot move this way. */
export function movableScreen(session: Session, pane: Pane): boolean {
  if (session.aside || session.parent || session.reviewer) return false;
  const { all, primary } = sessionPanes(session);
  const placed = all.find(({ pane: p }) => p.key === pane.key);
  if (!placed) return false;
  return !primary || placed.window.index !== primary.window.index;
}
