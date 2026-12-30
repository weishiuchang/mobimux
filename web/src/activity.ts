// Client-side typing-bubble activity for the current turn: keeps the newest non-empty thinking
// cached across empty/absent thinking steps, falling back to tool calls or interim messages only
// while the current turn has neither current nor cached thinking.

import type { Ev } from "./types.js";

const MESSAGE_MAX = 300;

function sameThinkingPrefix(full: string, summary: string): boolean {
  const first = full.split(/\r?\n/).find((l) => l.trim())?.trim() ?? "";
  const trimmed = summary.trim();
  const prefix = trimmed.endsWith("…") ? trimmed.slice(0, -1) : trimmed;
  return Boolean(prefix) && first.startsWith(prefix);
}

function excerpt(markdown: string): string {
  const line = (markdown.trim().split(/\n\s*\n/, 1)[0] ?? "")
    .replace(/^#+\s+/, "")
    .replace(/\*\*|`/g, "")
    .replace(/\s+/g, " ");
  return line.length > MESSAGE_MAX ? `${line.slice(0, MESSAGE_MAX).trimEnd()}…` : line;
}

function fallbackActivityOf(ev: Ev): string | null {
  switch (ev.k) {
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
  private thought: string | null = null;
  private live: string | null = null;
  private fallback: string | null = null;
  private seenTurnBoundary = false;
  private loaded = false;
  private prevState: string | null = null;
  private prevMetaThinking: string | null = null;
  // Set on idle -> working until meta.thinking changes so the previous turn's excerpt never leaks
  // into a new turn before its prompt lands in the transcript.
  private metaInvalidated = false;
  private promptSinceIdle = false;

  constructor(private readonly sub: boolean) {}

  private clear(): void {
    this.thought = null;
    this.live = null;
    this.fallback = null;
  }

  private add(ev: Ev): void {
    if (startsTurn(ev)) {
      this.clear();
      this.seenTurnBoundary = true;
      return;
    }
    if (ev.k === "thinking") {
      if (ev.text.trim()) {
        this.thought = ev.text;
        this.live = null;
      }
      return;
    }
    if (this.thought !== null) return;
    const activity = fallbackActivityOf(ev);
    if (activity !== null) this.fallback = activity;
  }

  onReset(events: readonly Ev[]): void {
    const live = this.live;
    this.loaded = true;
    this.clear();
    this.seenTurnBoundary = false;
    for (const ev of events) this.add(ev);
    if (this.seenTurnBoundary || this.sub) return;
    if (this.metaInvalidated) {
      // The turn has just started, and its prompt is not here yet: these events belong to the last turn.
      this.clear();
    } else if (this.thought === null) {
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
    if (this.seenTurnBoundary || this.thought !== null) return;
    for (let i = events.length - 1; i >= 0; i--) {
      const ev = events[i];
      if (startsTurn(ev)) {
        this.seenTurnBoundary = true;
        return;
      }
      if (ev.k === "thinking") {
        if (ev.text.trim()) {
          this.thought = ev.text;
          if (this.live !== null && sameThinkingPrefix(ev.text, this.live)) {
            this.live = null;
          }
          return;
        }
        continue;
      }
      if (this.fallback === null) {
        const activity = fallbackActivityOf(ev);
        if (activity !== null) this.fallback = activity;
      }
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
      if (trimmed === null) {
        // Streaming asides clear meta.thinking on toolcall_start/text_start before Ev::Thinking
        // finalizes; retain the cached live excerpt while this turn is still working.
        if (!this.loaded || state !== "working") this.live = null;
      } else {
        // Ignore a one-line server excerpt of thinking already received so full multi-line text stays.
        const known = this.thought !== null && sameThinkingPrefix(this.thought, trimmed);
        if (!known) this.live = trimmed;
      }
    }
    this.prevState = state;
    this.prevMetaThinking = trimmed;
  }

  current(): string | null {
    if (this.sub) return this.thought ?? this.fallback;
    const metaFallback = !this.loaded && !this.metaInvalidated ? this.prevMetaThinking : null;
    return this.live ?? this.thought ?? metaFallback ?? this.fallback;
  }
}

export type TypingBubbleMode = "offline" | "dots" | "activity";

/** While disconnected from the mobimux backend, the working bubble routes to Connection status
 * instead of toggling dots or activity. */
export function typingBubbleMode(online: boolean, open: boolean): TypingBubbleMode {
  if (!online) return "offline";
  return open ? "activity" : "dots";
}
