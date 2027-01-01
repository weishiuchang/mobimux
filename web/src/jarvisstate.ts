// Pure state, banner, orb-geometry, and merged Settings -> Jarvis helpers.

import type { Agent, JarvisSettings, Pane, Session, Tree } from "./types.js";
import { activeServiceVoice, formatVoiceName, voiceStatus } from "./voicestatus.js";

export type JarvisViewMode = "paused" | "muted" | "standby" | "engaged";

export type JarvisAudioReleaseReason = "muted" | "ended";

const RELEASE_NOTIFY_KEY = "mobimux.jarvis.releaseNotify";
export const JARVIS_RELEASE_NOTIFY_TAG = "mobimux-jarvis-release";
export const JARVIS_RELEASE_NOTIFY_TITLE = "Jarvis audio released";
export const JARVIS_RELEASE_NOTIFY_DISMISS_MS = 2000;

export function jarvisReleaseNotifyBody(reason: JarvisAudioReleaseReason): string {
  return reason === "muted" ? "Jarvis muted" : "Jarvis ended";
}

export function jarvisReleaseNotifyEnabled(): boolean {
  try {
    return localStorage.getItem(RELEASE_NOTIFY_KEY) === "1";
  } catch {
    return false;
  }
}

export function setJarvisReleaseNotifyEnabled(enabled: boolean): boolean {
  try {
    if (enabled) localStorage.setItem(RELEASE_NOTIFY_KEY, "1");
    else localStorage.removeItem(RELEASE_NOTIFY_KEY);
  } catch {
    // Storage unavailable (private browsing); keep current session non-throwing.
  }
  return enabled;
}

export interface OrbPos {
  x: number;
  y: number;
}

export const ORB_EDGE_MARGIN = 12;
export const ORB_COMPOSER_GAP = 16;
export const ORB_FALLBACK_BOTTOM = 88;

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
  history: false,
  speaker_gate_enabled: true,
  speaker_gate_threshold: 60,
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
    history: raw.history ?? false,
    speaker_gate_enabled: raw.speaker_gate_enabled ?? DEFAULT_JARVIS_SETTINGS.speaker_gate_enabled,
    speaker_gate_threshold: raw.speaker_gate_threshold ?? DEFAULT_JARVIS_SETTINGS.speaker_gate_threshold,
  };
}

/** Formats the configured activation phrase for the manual-wake action button (e.g. "Computer"). */
export function formatWakeButtonLabel(firstWakePhrase: string): string {
  const clean = firstWakePhrase.trim();
  if (!clean) return "Computer";
  return clean[0].toUpperCase() + clean.slice(1);
}

/** Warning banner label shown when tapping the Jarvis icon on a chat not attached to Jarvis. */
export function switchSessionPromptLabel(sessionName: string): string {
  const clean = sessionName.trim();
  return clean ? `Switch to ${clean}?` : "Switch to this session?";
}

/** Formats the main state banner text for the Jarvis hoverover sheet. */
export function jarvisBannerText(
  mode: JarvisViewMode,
  phase: string,
  firstWakePhrase: string,
  awaitingSleep = false,
): string {
  if (mode === "muted") return "Mic muted · Tap to unmute";
  if (mode === "paused") return "Paused · Tap Resume";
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

/** Pure transition on tap-only Mute/Unmute (or Resume) toggle. */
export function nextJarvisModeOnMuteToggle(mode: JarvisViewMode): "mute" | "unmute" {
  return mode === "muted" || mode === "paused" ? "unmute" : "mute";
}

/** Pure transition when mobimux locks or the page hides: always drops mic and pauses. */
export function nextJarvisModeOnTeardown(): JarvisViewMode {
  return "paused";
}

export function jarvisHidePauseTarget(
  active: boolean,
  locked: boolean,
  mode: JarvisViewMode,
  starting: boolean,
  requestedEngaged: boolean,
  wantListening = false,
): { shouldAutoResume: boolean; resumeEngaged: boolean } {
  if (!active || locked || mode === "muted" || (mode === "paused" && !starting && !wantListening)) {
    return { shouldAutoResume: false, resumeEngaged: false };
  }
  return {
    shouldAutoResume: true,
    resumeEngaged: starting || mode === "paused" ? requestedEngaged : mode === "engaged",
  };
}

/** One-line summary shown on the merged Settings -> Jarvis row. */
export function jarvisRowSummary(
  tree: Tree | null | undefined,
  browserAvailable: boolean,
  rate: number,
): string {
  const voice = tree?.voice;
  const st = voiceStatus(voice);
  if (st) {
    const c = activeJarvisSettings(tree);
    const wake = c.wake_phrases[0] ?? "computer";
    const voiceprint = voice?.speaker?.corrupt
      ? " · Voiceprint corrupt"
      : voice?.speaker?.model_mismatch
        ? " · Voice model mismatch"
        : "";
    if (st.healthy) {
      const picked = activeServiceVoice(voice, tree?.settings.voice);
      const voicePart = picked ? `${st.source} · ${formatVoiceName(picked)}` : `${st.source} · Healthy`;
      return `${voicePart}${voiceprint} · Wake: "${wake}"`;
    }
    return `${st.source} · Offline${voiceprint} · Wake: "${wake}"`;
  }
  return browserAvailable ? `Read aloud · ${rate.toFixed(1)}×` : "Not available in this browser";
}

/** Search index items for the merged Settings -> Jarvis row. */
export function jarvisSettingsSearchItems(
  tree: Tree | null | undefined,
  rate: number,
): Array<{ label: string; text: string }> {
  const voice = tree?.voice;
  const st = voiceStatus(voice);
  const voices = voice?.voices ?? [];
  const c = activeJarvisSettings(tree);
  return [
    ...(st
      ? [{ label: "Service status", text: `Jarvis Voice read aloud ${st.label} ${st.source} status health llm models` }]
      : []),
    ...(voices.length
      ? [{ label: "Voice", text: `Jarvis Voice read aloud concierge speaker ${voices.join(" ")}` }]
      : []),
    ...(voice
      ? [
          {
            label: "Jarvis",
            text: `Jarvis wake phrase ${c.wake_phrases.join(" ")} sleep phrase ${c.sleep_phrases.join(" ")} chime Star Trek sound standby check-in chatter cap start profile speaker audio output normal sound call sound Bluetooth echo cancelled notify audio released routine automation music resume connections alarms timers mcp history went wrong recording debug`,
          },
          {
            label: "Voice recognition",
            text: `Voice recognition voiceprint speaker verification enroll record sample test my voice MCP gate minimum confidence threshold ${c.speaker_gate_threshold}`,
          },
        ]
      : []),
    { label: "Speed", text: `Jarvis Voice read aloud Speed rate ${rate.toFixed(1)} slider 0.6 1.6` },
    { label: "Test voice", text: "Jarvis Voice read aloud Test voice per browser only device text-to-speech" },
  ];
}

/** Which audio mode Android should be in. With `auto` it is a call from Jarvis's first answer, so that
 * no word of the request is lost to the change, until he is silent in Standby again. */
export function wantedAudioMode(
  route: "media" | "call" | "auto",
  now: { engaged: boolean; answering: boolean; playing: boolean; current: "media" | "call" },
): "media" | "call" {
  if (route !== "auto") return route;
  if (now.engaged) return now.answering ? "call" : "media";
  return now.playing ? now.current : "media";
}

/** Clamps a floating orb's top-left coordinates cleanly inside the visible viewport. */
export function clampOrbPos(
  pos: OrbPos,
  vw: number,
  vh: number,
  orbSize: number,
  safeTop = 0,
  safeBottom = 0,
): OrbPos {
  const minX = ORB_EDGE_MARGIN;
  const maxX = Math.max(minX, vw - orbSize - ORB_EDGE_MARGIN);
  const minY = ORB_EDGE_MARGIN + safeTop;
  const maxY = Math.max(minY, vh - orbSize - ORB_EDGE_MARGIN - safeBottom);
  return {
    x: Math.round(Math.min(maxX, Math.max(minX, pos.x))),
    y: Math.round(Math.min(maxY, Math.max(minY, pos.y))),
  };
}

/** Starting position for the floating Jarvis orb: horizontally centered just above the chat
 * composer bar (or a sensible lower-center offset when no composer is visible). */
export function defaultOrbPos(
  vw: number,
  vh: number,
  orbSize: number,
  composerTop: number | null,
  safeTop = 0,
  safeBottom = 0,
): OrbPos {
  const x = (vw - orbSize) / 2;
  const rawY =
    composerTop !== null && Number.isFinite(composerTop) && composerTop > orbSize + ORB_EDGE_MARGIN
      ? composerTop - orbSize - ORB_COMPOSER_GAP
      : vh - orbSize - ORB_FALLBACK_BOTTOM - safeBottom;
  return clampOrbPos({ x, y: rawY }, vw, vh, orbSize, safeTop, safeBottom);
}

/** Returns true when `location.hash` is currently showing `paneKey`'s main chat view. */
export function isViewingPane(hash: string, paneKey: string | null): boolean {
  if (!paneKey) return false;
  const [, mode, pane, sub] = hash.replace(/^#/, "").split("/");
  if (mode !== "chat" || !pane || sub) return false;
  try {
    return decodeURIComponent(pane) === paneKey;
  } catch {
    return pane === paneKey;
  }
}

/** A live, unarchived agent pane that Jarvis mode can attach to. */
export interface LiveAgentTarget {
  pane: Pane;
  session: Session;
  agent: Agent;
}

/** The name of the switch for Jarvis attaching on open, on a session's page and in the label editor. */
export const JARVIS_ON_OPEN = "Always attach Jarvis to this session on open";

/** The session's labels that have Jarvis attach to it when it is opened. */
export function jarvisOpenLabels(tree: Tree, session: Session): string[] {
  return session.labels.filter((l) => tree.label_jarvis.includes(l));
}

/** Whether Jarvis attaches to a session when the user opens it: its own choice, else its labels'. */
export function jarvisOnOpen(tree: Tree, session: Session): boolean {
  return session.jarvis_open ?? jarvisOpenLabels(tree, session).length > 0;
}

/** Whether a session's name carries the microphone: opening its chat attaches Jarvis. */
export function jarvisMarked(tree: Tree, session: Session): boolean {
  return !!tree.voice && !session.aside && !session.reviewer && !session.archived && jarvisOnOpen(tree, session);
}

/** Finds a live unarchived agent pane by key in `tree`. */
export function findLiveAgentPane(tree: Tree | null | undefined, paneKey: string | null): LiveAgentTarget | null {
  if (!tree || !paneKey) return null;
  for (const srv of tree.servers) {
    for (const s of srv.sessions) {
      if (s.archived || s.aside || s.reviewer) continue;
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
