export const DELIVERED_IDLE_MS = 15000;

export const sameText = (t: string): string => t.replace(/\s+/g, " ").trim();

export interface DeliveredItem {
  pane: string;
  seq: number;
  text: string;
  at: number;
  after?: number;
  conversation?: string;
  ackSeq?: number;
}

export interface DeliveredContext {
  /** Entries to search for text matches: pre-normalized `[index, sameText(text)]` pairs.
   * Callers may pass only newly appended entries on `append`, an empty iterable on
   * metadata-only ticks, or the full pre-normalized map on `reset`/`outbox`. */
  said: Iterable<readonly [number, string]>;
  /** Latest user/answer event index in the conversation, or null when none. */
  latestSaid: number | null;
  /** Pre-normalized text at `latestSaid`, or null when none. */
  latestSaidText: string | null;
  /** Whether the conversation has received its full current end (`final` reset). */
  loaded: boolean;
  /** The conversation's next event index (total event count once loaded). */
  next: number;
  /** Incoming message sequence number of `meta` (`Infinity` when omitted). */
  metaSeq?: number;
  /** Incoming message sequence number of the last `reset` (`Infinity` when omitted). */
  resetSeq?: number;
  meta: {
    source: "transcript" | "screen";
    state: "working" | "idle" | "asking";
    conversation: string | null;
    idleAt: number | null;
  } | null;
  now: number;
}

export function settledDelivered(
  waiting: readonly DeliveredItem[],
  ctx: DeliveredContext,
): { drop: number[]; nextExpireMs: number | null } {
  if (waiting.length === 0) return { drop: [], nextExpireMs: null };
  const metaSeq = ctx.metaSeq ?? Number.POSITIVE_INFINITY;
  const resetSeq = ctx.resetSeq ?? Number.POSITIVE_INFINITY;
  const saidEntries = Array.isArray(ctx.said) ? ctx.said : [...ctx.said];
  const matched = new Set<number>();
  let lastVerifiedIdx = -1;
  let unanchoredSupersede: { k: number; latest: number } | null = null;

  for (let k = 0; k < waiting.length; k++) {
    const d = waiting[k];
    if (d.conversation && ctx.meta?.conversation && d.conversation !== ctx.meta.conversation) continue;
    const norm = sameText(d.text);
    if (!norm) continue;
    if (d.after === undefined) {
      if (
        saidEntries.length > 0 &&
        ctx.latestSaid !== null &&
        ctx.latestSaidText !== null &&
        ctx.latestSaidText.includes(norm)
      ) {
        matched.add(k);
        unanchoredSupersede = { k, latest: ctx.latestSaid };
      }
      continue;
    }
    for (const [i, text] of saidEntries) {
      if (i < d.after || !text.includes(norm)) continue;
      matched.add(k);
      lastVerifiedIdx = k;
      break;
    }
  }

  const dropping = new Set<number>();
  for (const k of matched) dropping.add(waiting[k].seq);
  // Delivery order is authoritative: a later verified prompt proves every earlier one was taken in.
  for (let k = 0; k <= lastVerifiedIdx; k++) dropping.add(waiting[k].seq);
  if (unanchoredSupersede !== null) {
    for (let j = 0; j < unanchoredSupersede.k; j++) {
      const earlier = waiting[j];
      if (earlier.after !== undefined && unanchoredSupersede.latest >= earlier.after) dropping.add(earlier.seq);
    }
  }

  let nextExpireMs: number | null = null;
  for (const d of waiting) {
    if (dropping.has(d.seq)) continue;
    const ackSeq = d.ackSeq ?? 0;
    const metaFresh = metaSeq > ackSeq;
    const resetFresh = resetSeq > ackSeq;
    if (ctx.meta?.source === "screen") {
      dropping.add(d.seq);
      continue;
    }
    if (metaFresh && ctx.meta?.conversation && d.conversation && d.conversation !== ctx.meta.conversation) {
      dropping.add(d.seq);
      continue;
    }
    if (resetFresh && ctx.loaded && d.after !== undefined && ctx.next < d.after) {
      dropping.add(d.seq);
      continue;
    }
    if (ctx.meta?.state !== "idle") continue;
    const clampedAt = Math.min(d.at, ctx.now);
    const idleAt = ctx.meta.idleAt !== null ? Math.min(ctx.meta.idleAt, ctx.now) : clampedAt;
    const expireAt = Math.max(clampedAt, idleAt) + DELIVERED_IDLE_MS;
    if (ctx.now >= expireAt) {
      dropping.add(d.seq);
    } else {
      const remaining = expireAt - ctx.now;
      nextExpireMs = nextExpireMs === null ? remaining : Math.min(nextExpireMs, remaining);
    }
  }

  return { drop: [...new Set(waiting.filter((d) => dropping.has(d.seq)).map((d) => d.seq))], nextExpireMs };
}
