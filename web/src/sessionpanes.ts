import { modelLabel } from "./modelsearch.js";
import type { Pane, Session, Template } from "./types.js";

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

/** Whether ending `pane` closes the whole tmux session (its primary agent row or its sole pane)
 * rather than just that pane. Mirrors `src/actions.rs` (`tmux_close_scope`). */
export function endsWholeSession(session: Session, pane: Pane | null | undefined): boolean {
  if (!pane) return false;
  let count = 0;
  let found = false;
  let primaryKey: string | null = null;
  for (const w of session.windows) {
    for (const p of w.panes) {
      count++;
      if (p.key === pane.key) found = true;
      if (primaryKey === null && p.agent) primaryKey = p.key;
    }
  }
  return found && (count <= 1 || primaryKey === pane.key);
}

/** Panes to send `kill` for when ending selected rows of `session`: if any selected pane closes
 * the whole session, send only that pane; otherwise send each selected nested/shell pane. */
export function endTargetsForSession(session: Session, selected: ReadonlySet<string>): Pane[] {
  let count = 0;
  let primaryKey: string | null = null;
  const chosen: Pane[] = [];
  for (const w of session.windows) {
    for (const p of w.panes) {
      count++;
      if (primaryKey === null && p.agent) primaryKey = p.key;
      if (selected.has(p.key)) chosen.push(p);
    }
  }
  const whole = chosen.find((p) => count <= 1 || primaryKey === p.key);
  return whole ? [whole] : chosen;
}

/** Pre-populated start request built from an existing row's settings: its agent (or shell), model,
 * project path (falling back to the pane's current folder) and labels, with name and prompt blank. */
export function startReqFromPane(pane: Pane, session: Session): Omit<Template, "name"> {
  const agent = pane.agent?.kind ?? "shell";
  const dir = pane.agent ? session.followups?.project_dir?.trim() || pane.cwd : pane.cwd;
  return {
    agent,
    dir,
    session: "",
    labels: [...(session.labels ?? [])],
    prompt: "",
    model: pane.agent ? modelLabel(pane.agent) : "",
  };
}

/** Whether this shell is nested in an agent session, so Free can make it a top-level session.
 * A shell-only session already is one and keeps its Rename action; auxiliary sessions have no
 * free action. */
export function freeableShell(session: Session, pane: Pane): boolean {
  if (pane.agent || session.aside || session.parent || session.reviewer) return false;
  const { all, primary } = sessionPanes(session);
  return primary !== null && all.some(({ pane: p }) => p.key === pane.key);
}

/** When swiping left → New on `pane` in `session` and starting a shell, returns the parent
 * session to nest that new shell window inside, or null when a shell starts as its own session. */
export function nestShellTarget(
  session: Session,
  pane: Pane,
): { pane: string; session: string } | null {
  if (session.aside || session.parent || session.reviewer) return null;
  if (pane.caps?.start === false || pane.caps?.terminal === false) return null;
  const { all, primary } = sessionPanes(session);
  if (!primary) return null;
  if (!all.some(({ pane: p }) => p.key === pane.key)) return null;
  return { pane: pane.key, session: session.name };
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
