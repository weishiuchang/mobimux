// What the agent is doing now, for the chat's typing bubble: the newest thinking, message or tool
// call of the current turn. Agents can keep their reasoning to themselves (its text is then empty),
// so thinking alone can be missing for minutes. Nothing of an earlier turn is ever shown.

import type { Ev } from "./types.js";

/** The most characters of a message shown: the whole of it is in the chat, just above. */
const MESSAGE_MAX = 300;

function sameThinkingPrefix(full: string, summary: string): boolean {
  const first = full.split(/\r?\n/).find((l) => l.trim())?.trim() ?? "";
  const trimmed = summary.trim();
  const prefix = trimmed.endsWith("…") ? trimmed.slice(0, -1) : trimmed;
  return Boolean(prefix) && first.startsWith(prefix);
}

/** A message's first paragraph on one line, without the commonest Markdown marks. */
function excerpt(markdown: string): string {
  const line = (markdown.trim().split(/\n\s*\n/, 1)[0] ?? "")
    .replace(/^#+\s+/, "")
    .replace(/\*\*|`/g, "")
    .replace(/\s+/g, " ");
  return line.length > MESSAGE_MAX ? `${line.slice(0, MESSAGE_MAX).trimEnd()}…` : line;
}

/** What an event says the agent is doing; null when it says nothing. */
function activityOf(ev: Ev): string | null {
  switch (ev.k) {
    case "thinking":
      return ev.text.trim() ? ev.text : null;
    case "assistant":
      return excerpt(ev.text) || null;
    case "tool":
      return `${ev.name} ${ev.summary}`.trim() || null;
    default:
      return null;
  }
}

const startsTurn = (ev: Ev) => ev.k === "user" || ev.k === "answer";

export class ActivityState {
  /** What the newest telling event of the turn says. */
  private latest: string | null = null;
  /** The turn's newest thinking among the events, to know the server's excerpt of it. */
  private thought: string | null = null;
  /** Thinking the server tells of before its event arrives. */
  private live: string | null = null;
  private seenTurnBoundary = false;
  private loaded = false;
  private prevState: string | null = null;
  private prevMetaThinking: string | null = null;
  /** Set when a turn starts until the server's excerpt changes: it is the last turn's until then. */
  private metaInvalidated = false;
  /** A prompt has arrived since the agent was last idle: the events are the new turn's already. */
  private promptSinceIdle = false;

  constructor(private readonly sub: boolean) {}

  private clear(): void {
    this.latest = null;
    this.thought = null;
    this.live = null;
  }

  /** Takes in one event, newer than all before it. */
  private add(ev: Ev): void {
    if (startsTurn(ev)) {
      this.clear();
      this.seenTurnBoundary = true;
      return;
    }
    const activity = activityOf(ev);
    if (activity === null) return;
    this.latest = activity;
    this.live = null;
    if (ev.k === "thinking") this.thought = ev.text;
  }

  onReset(events: readonly Ev[]): void {
    const live = this.live;
    this.loaded = true;
    this.clear();
    this.seenTurnBoundary = false;
    for (const ev of events) this.add(ev);
    if (this.seenTurnBoundary || this.sub) return;
    if (this.metaInvalidated) {
      // The turn has just started, and its prompt is not here yet: these are the last one's.
      this.latest = null;
      this.thought = null;
    } else if (this.latest === null) {
      this.live = live ?? this.prevMetaThinking;
    }
  }

  onAppend(events: readonly Ev[]): void {
    for (const ev of events) {
      this.add(ev);
      if (startsTurn(ev)) this.promptSinceIdle = true;
    }
  }

  onPrepend(events: readonly Ev[]): void {
    if (this.seenTurnBoundary) return;
    for (let i = events.length - 1; i >= 0; i--) {
      const ev = events[i];
      if (startsTurn(ev)) {
        this.seenTurnBoundary = true;
        return;
      }
      if (this.latest === null) {
        this.latest = activityOf(ev);
        if (this.latest !== null) this.live = null;
      }
      if (this.thought === null && ev.k === "thinking" && ev.text.trim()) this.thought = ev.text;
    }
  }

  onMeta(state: string | null, metaThinking: string | null): void {
    if (this.sub) return;
    const trimmed = metaThinking?.trim() ? metaThinking : null;
    if (this.prevState === "idle" && state === "working") {
      if (!this.promptSinceIdle) this.clear();
      this.seenTurnBoundary = true;
      this.metaInvalidated = true;
    }
    if (state === "idle" && this.prevState !== "idle") this.promptSinceIdle = false;
    if (trimmed !== this.prevMetaThinking) {
      this.metaInvalidated = false;
      // An excerpt of thinking that came as an event already is no news: something newer may show.
      const known = trimmed !== null && this.thought !== null && sameThinkingPrefix(this.thought, trimmed);
      if (!known) this.live = trimmed;
    }
    this.prevState = state;
    this.prevMetaThinking = trimmed;
  }

  current(): string | null {
    if (this.sub) return this.latest;
    const fallback = !this.loaded && !this.metaInvalidated ? this.prevMetaThinking : null;
    return this.live ?? this.latest ?? fallback;
  }
}

export type TypingBubbleMode = "offline" | "dots" | "activity";

/** What the chat's working bubble displays and does when tapped: while disconnected from the
 * mobimux backend, it becomes a button to Connection status instead of pulsing dots or activity. */
export function typingBubbleMode(online: boolean, open: boolean): TypingBubbleMode {
  if (!online) return "offline";
  return open ? "activity" : "dots";
}
