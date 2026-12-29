// Pure state, banner, and settings-summary helpers for always-listening Jarvis mode.

import type { Agent, JarvisSettings, Pane, Session, Tree } from "./types.ts";

export type JarvisViewMode = "unstarted" | "muted" | "standby" | "engaged";

export const DEFAULT_JARVIS_SETTINGS: JarvisSettings = {
  wake_phrases: ["computer"],
  sleep_phrases: [
    "thank you",
    "thanks",
    "thanks computer",
    "thank you computer",
    "that's all",
    "that is all",
    "stand by",
    "standby",
    "never mind",
  ],
  checkin_secs: 45,
  chatter_cap_secs: 240,
  start: null,
};

/** Returns active Jarvis settings with defaults filled in when omitted. */
export function activeJarvisSettings(tree: Tree | null | undefined): JarvisSettings {
  const raw = tree?.settings.jarvis;
  if (!raw) return DEFAULT_JARVIS_SETTINGS;
  return {
    wake_phrases: raw.wake_phrases?.length ? raw.wake_phrases : DEFAULT_JARVIS_SETTINGS.wake_phrases,
    sleep_phrases: raw.sleep_phrases ?? DEFAULT_JARVIS_SETTINGS.sleep_phrases,
    checkin_secs: raw.checkin_secs ?? DEFAULT_JARVIS_SETTINGS.checkin_secs,
    chatter_cap_secs: raw.chatter_cap_secs ?? DEFAULT_JARVIS_SETTINGS.chatter_cap_secs,
    start: raw.start ?? null,
  };
}

/** Formats the main state banner text for #/jarvis. */
export function jarvisBannerText(
  mode: JarvisViewMode,
  phase: string,
  firstWakePhrase: string,
  awaitingSleep = false,
): string {
  if (mode === "muted") return "Mic muted · Tap to unmute";
  if (mode === "unstarted") return "Paused · Tap Start listening";
  if (mode === "standby") {
    const phrase = firstWakePhrase.trim() || "Computer";
    return `Standby · Say "${phrase}"`;
  }
  const labels: Record<string, string> = {
    listening: "Listening",
    hearing: "Hearing…",
    thinking: "Thinking…",
    speaking: "Speaking",
    waiting_agent: "Agent working…",
    check_in: "Anything else?",
  };
  const base = labels[phase] ?? "Listening";
  return awaitingSleep ? `${base} · Standby next` : base;
}

/** Pure transition on tap-only Mute/Unmute toggle. */
export function nextJarvisModeOnMuteToggle(mode: JarvisViewMode): "mute" | "unmute" {
  return mode === "muted" || mode === "unstarted" ? "unmute" : "mute";
}

/** Pure transition when mobimux locks or the page hides/leaves: always tears down listening. */
export function nextJarvisModeOnTeardown(reason: "locked" | "hidden" | "left"): JarvisViewMode {
  void reason;
  return "unstarted";
}

/** One-line summary shown on Settings -> Jarvis row. */
export function jarvisSettingsSummary(tree: Tree | null | undefined): string {
  const c = activeJarvisSettings(tree);
  const wake = c.wake_phrases[0] ?? "computer";
  const checkin = c.checkin_secs > 0 ? `Check-in ${c.checkin_secs}s` : "No check-in";
  return `Wake: "${wake}" · ${checkin}`;
}

/** Search index terms for Settings -> Jarvis. */
export function jarvisSettingsSearchText(tree: Tree | null | undefined): string {
  const c = activeJarvisSettings(tree);
  return `Jarvis wake phrase ${c.wake_phrases.join(" ")} sleep phrase ${c.sleep_phrases.join(" ")} chime Star Trek sound standby check-in chatter cap start profile speaker echo cancelled`;
}

/** A live, unarchived agent pane that Jarvis mode can attach to. */
export interface LiveAgentTarget {
  pane: Pane;
  session: Session;
  agent: Agent;
}

/** Finds a live unarchived agent pane by key in `tree`. */
export function findLiveAgentPane(tree: Tree | null | undefined, paneKey: string | null): LiveAgentTarget | null {
  if (!tree || !paneKey) return null;
  for (const srv of tree.servers) {
    for (const s of srv.sessions) {
      if (s.archived) continue;
      for (const w of s.windows) {
        for (const p of w.panes) {
          if (p.key === paneKey && p.agent) {
            return { pane: p, session: s, agent: p.agent };
          }
        }
      }
    }
  }
  return null;
}

/** Outcome of resolving a client-remembered Jarvis pane against the current tree snapshot.
 * While `tree` is still `null` (before WebSocket connect/unlock), returns `"defer"` so
 * `localStorage` is never wiped before the first snapshot arrives. */
export type RememberedPaneResolution =
  | { status: "none" }
  | { status: "defer"; paneKey: string }
  | { status: "found"; target: LiveAgentTarget }
  | { status: "gone" };

export function resolveRememberedPane(
  tree: Tree | null | undefined,
  rememberedPaneKey: string | null,
): RememberedPaneResolution {
  const key = rememberedPaneKey?.trim() ?? "";
  if (!key) return { status: "none" };
  if (!tree) return { status: "defer", paneKey: key };
  const target = findLiveAgentPane(tree, key);
  return target ? { status: "found", target } : { status: "gone" };
}

/** One-shot handoff when launching Jarvis mode from a session action (e.g. swipe right). */
export interface PendingJarvisLaunch {
  pane: string;
  autoStart: boolean;
  at: number;
  audioCtx?: AudioContext | null;
}

const LAUNCH_TTL_MS = 10_000;
let pendingLaunch: PendingJarvisLaunch | null = null;

function closeUnusedCtx(ctx?: AudioContext | null) {
  if (ctx && ctx.state !== "closed") void ctx.close().catch(() => {});
}

export function armJarvisLaunch(
  pane: string,
  autoStart = true,
  now = Date.now(),
  audioCtx?: AudioContext | null,
): void {
  const key = pane.trim();
  if (!key) {
    closeUnusedCtx(audioCtx);
    return;
  }
  if (pendingLaunch?.audioCtx && pendingLaunch.audioCtx !== audioCtx) {
    closeUnusedCtx(pendingLaunch.audioCtx);
  }
  pendingLaunch = { pane: key, autoStart, at: now, ...(audioCtx ? { audioCtx } : {}) };
}

export function consumeJarvisLaunch(now = Date.now()): PendingJarvisLaunch | null {
  const cur = pendingLaunch;
  pendingLaunch = null;
  if (!cur) return null;
  if (now - cur.at > LAUNCH_TTL_MS) {
    closeUnusedCtx(cur.audioCtx);
    return null;
  }
  return cur;
}
