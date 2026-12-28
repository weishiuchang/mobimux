// Tracks the current turn's thinking for the chat typing bubble so a new turn never inherits
// stale thinking from an earlier turn, while newer live streaming excerpts still update immediately.

import type { Ev } from "./types.js";

function sameThinkingPrefix(full: string, summary: string): boolean {
  const first = full.split(/\r?\n/).find((l) => l.trim())?.trim() ?? "";
  const trimmed = summary.trim();
  const prefix = trimmed.endsWith("…") ? trimmed.slice(0, -1) : trimmed;
  return Boolean(prefix) && first.startsWith(prefix);
}

export class ThinkingState {
  private latest: string | null = null;
  private live: string | null = null;
  private seenTurnBoundary = false;
  private loaded = false;
  private prevState: string | null = null;
  private prevMetaThinking: string | null = null;
  // Set on idle -> working until metadata publishes a different excerpt, so stale pre-turn
  // meta.thinking never leaks through before the first reset or on a no-boundary reset.
  private metaInvalidated = false;

  constructor(private readonly sub: boolean) {}

  onReset(events: readonly Ev[]): void {
    this.loaded = true;
    this.latest = null;
    this.seenTurnBoundary = false;
    for (const ev of events) {
      if (ev.k === "user" || ev.k === "answer") {
        this.latest = null;
        this.seenTurnBoundary = true;
      } else if (ev.k === "thinking" && ev.text.trim()) {
        this.latest = ev.text;
      }
    }
    if (this.seenTurnBoundary || this.latest !== null) {
      this.live = null;
    } else if (this.live === null && !this.sub && !this.metaInvalidated && this.prevMetaThinking) {
      this.live = this.prevMetaThinking;
    }
  }

  onAppend(events: readonly Ev[]): void {
    for (const ev of events) {
      if (ev.k === "user" || ev.k === "answer") {
        this.latest = null;
        this.live = null;
        this.seenTurnBoundary = true;
      } else if (ev.k === "thinking" && ev.text.trim()) {
        this.latest = ev.text;
        this.live = null;
      }
    }
  }

  onPrepend(events: readonly Ev[]): void {
    if (this.latest !== null || this.seenTurnBoundary) return;
    for (let i = events.length - 1; i >= 0; i--) {
      const ev = events[i];
      if (ev.k === "user" || ev.k === "answer") {
        this.seenTurnBoundary = true;
        break;
      }
      if (ev.k === "thinking" && ev.text.trim()) {
        this.latest = ev.text;
        this.live = null;
        break;
      }
    }
  }

  onMeta(state: string | null, metaThinking: string | null): void {
    if (this.sub) return;
    const trimmed = metaThinking?.trim() ? metaThinking : null;
    if (this.prevState === "idle" && state === "working") {
      this.latest = null;
      this.live = null;
      this.seenTurnBoundary = true;
      this.metaInvalidated = true;
    }
    if (trimmed !== this.prevMetaThinking) {
      this.metaInvalidated = false;
      if (trimmed && (!this.latest || !sameThinkingPrefix(this.latest, trimmed))) {
        this.live = trimmed;
      } else if (!trimmed) {
        this.live = null;
      }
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

export type TypingBubbleMode = "offline" | "dots" | "thinking";

/** What the chat's working bubble displays and does when tapped: while disconnected from the
 * mobimux backend, it becomes a button to Connection status instead of pulsing dots or thinking. */
export function typingBubbleMode(online: boolean, open: boolean): TypingBubbleMode {
  if (!online) return "offline";
  return open ? "thinking" : "dots";
}
