import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { DELIVERED_IDLE_MS, sameText, settledDelivered, type DeliveredContext, type DeliveredItem } from "./delivered.ts";

const item = (seq: number, text: string, extra: Partial<DeliveredItem> = {}): DeliveredItem => ({
  pane: "p",
  seq,
  text,
  at: 1000,
  ...extra,
});

interface ContextOptions {
  said?: readonly (readonly [number, string])[];
  latestSaid?: number | null;
  latestSaidText?: string | null;
  loaded?: boolean;
  next?: number;
  metaSeq?: number;
  resetSeq?: number;
  source?: "transcript" | "screen";
  state?: "working" | "idle" | "asking";
  conversation?: string | null;
  idleAt?: number | null;
  now?: number;
}

const context = (options: ContextOptions = {}): DeliveredContext => {
  const said = (options.said ?? []).map(([index, text]) => [index, sameText(text)] as const);
  const latestSaid = options.latestSaid === undefined
    ? (said.length ? Math.max(...said.map(([index]) => index)) : null)
    : options.latestSaid;
  const latestSaidText = options.latestSaidText === undefined
    ? (latestSaid === null ? null : (said.find(([index]) => index === latestSaid)?.[1] ?? null))
    : (options.latestSaidText === null ? null : sameText(options.latestSaidText));
  return {
    said,
    latestSaid,
    latestSaidText,
    loaded: options.loaded ?? true,
    next: options.next ?? 100,
    metaSeq: options.metaSeq,
    resetSeq: options.resetSeq,
    meta: {
      source: options.source ?? "transcript",
      state: options.state ?? "working",
      conversation: options.conversation === undefined ? "one" : options.conversation,
      idleAt: options.idleAt ?? null,
    },
    now: options.now ?? 2000,
  };
};

describe("delivered prompts in the transcript", () => {
  it("normalizes whitespace for matching", () => {
    assert.equal(sameText("  one\n\ttwo   three \r\n"), "one two three");
  });

  it("returns immediately without reading transcript entries when nothing is waiting", () => {
    const said: Iterable<readonly [number, string]> = {
      [Symbol.iterator]() {
        throw new Error("transcript scanned");
      },
    };
    assert.deepEqual(settledDelivered([], { ...context(), said }), { drop: [], nextExpireMs: null });
  });

  it("matches anchored prompts at or after their event index, including combined prompts", () => {
    const waiting = [
      item(1, "/clear", { after: 4 }),
      item(2, "please   fix this", { after: 4 }),
      item(3, "too early", { after: 9 }),
    ];
    const result = settledDelivered(waiting, context({
      said: [[3, "too early"], [7, "/clear\nplease fix\nthis"]],
    }));
    assert.deepEqual(result, { drop: [1, 2], nextExpireMs: null });
  });

  it("matches an answer with its note as delivered text", () => {
    const waiting = [item(1, "Yes\nShip it\n\nWith tests", { after: 5 })];
    const result = settledDelivered(waiting, context({ said: [[5, "Yes  Ship it\n\nWith tests"]] }));
    assert.deepEqual(result.drop, [1]);
  });

  it("matches an unanchored prompt against only the latest thing said", () => {
    const waiting = [item(1, "yes")];
    assert.deepEqual(
      settledDelivered(waiting, context({ said: [[2, "yes"], [4, "the latest answer"]] })).drop,
      [],
    );
    assert.deepEqual(
      settledDelivered(waiting, context({ said: [[2, "yes"], [4, "answer: yes"]] })).drop,
      [1],
    );
  });

  it("lets a later unanchored match supersede an anchored command it follows", () => {
    const waiting = [item(1, "/compact", { after: 4 }), item(2, "yes")];
    const result = settledDelivered(waiting, context({ said: [[8, "yes"]] }));
    assert.deepEqual(result.drop, [1, 2]);
  });

  it("does not let an unanchored match against older text supersede a later anchored prompt", () => {
    const waiting = [item(1, "still waiting", { after: 10 }), item(2, "yes")];
    const result = settledDelivered(waiting, context({ said: [[8, "yes"]] }));
    assert.deepEqual(result.drop, [2]);
  });

  it("drops commands before a real prompt as soon as that later prompt settles", () => {
    const waiting = [
      item(1, "/clear", { after: 4 }),
      item(2, "/compact", { after: 4 }),
      item(3, "/model sonnet", { after: 4 }),
      item(4, "implement the feature", { after: 4 }),
    ];
    const result = settledDelivered(waiting, context({ said: [[8, "implement the feature"]] }));
    assert.deepEqual(result.drop, [1, 2, 3, 4]);
  });

  it("uses delivery order rather than sequence order for FIFO superseding", () => {
    // Sequence 10 failed and was retried after sequence 90 had already been delivered.
    const waiting = [item(90, "/clear", { after: 4 }), item(10, "real prompt", { after: 4 })];
    const result = settledDelivered(waiting, context({ said: [[7, "real prompt"]] }));
    assert.deepEqual(result.drop, [90, 10]);
  });

  it("does not use duplicate sequence numbers when a match also supersedes its prefix", () => {
    const waiting = [item(1, "/clear", { after: 4 }), item(2, "real prompt", { after: 4 })];
    const result = settledDelivered(waiting, context({ said: [[5, "/clear real prompt"]] }));
    assert.deepEqual(result.drop, [1, 2]);
  });
});

describe("delivered prompts across conversation changes", () => {
  it("drops a previous conversation's prompt while working with no transcript events", () => {
    const waiting = [item(1, "/clear", { after: 4, conversation: "old" })];
    const result = settledDelivered(waiting, context({ conversation: "new", said: [] }));
    assert.deepEqual(result, { drop: [1], nextExpireMs: null });
  });

  it("keeps pre-conversation-tracking prompts on matching or unknown conversations", () => {
    const waiting = [item(1, "still waiting", { after: 4 })];
    assert.deepEqual(settledDelivered(waiting, context({ conversation: "new", said: [] })).drop, []);
    assert.deepEqual(settledDelivered(waiting, context({ conversation: null, said: [] })).drop, []);
    const matched = settledDelivered([item(2, "still waiting", { after: 4 })], context({
      conversation: null,
      said: [[4, "still waiting"]],
    }));
    assert.deepEqual(matched.drop, [2]);
  });

  it("drops every prompt when chat falls back to the screen", () => {
    const waiting = [item(1, "one", { conversation: "same" }), item(2, "two")];
    const result = settledDelivered(waiting, context({ source: "screen", conversation: "same", said: [] }));
    assert.deepEqual(result.drop, [1, 2]);
  });

  it("drops a prompt when a fully loaded conversation shrank before its anchor", () => {
    const waiting = [item(1, "/clear", { after: 8 })];
    const result = settledDelivered(waiting, context({ loaded: true, next: 3, conversation: "new", said: [] }));
    assert.deepEqual(result.drop, [1]);
  });

  it("does not treat a partial page as a shrunk conversation", () => {
    const waiting = [item(1, "/clear", { after: 8 })];
    const result = settledDelivered(waiting, context({ loaded: false, next: 3, conversation: "new", said: [] }));
    assert.deepEqual(result, { drop: [], nextExpireMs: null });
  });

  it("never lets an old conversation's matching text supersede a new conversation's prompt", () => {
    const waiting = [
      item(1, "new prompt", { after: 9, conversation: "new" }),
      item(2, "/clear", { after: 4, conversation: "old" }),
    ];
    const result = settledDelivered(waiting, context({ conversation: "new", said: [[4, "/clear"]] }));
    assert.deepEqual(result.drop, [2]);
  });

  it("does not drop a fresh acknowledgement against stale conversation metadata", () => {
    const waiting = [item(1, "yes", { after: 4, conversation: "B", ackSeq: 6 })];
    assert.deepEqual(settledDelivered(waiting, context({ conversation: "A", metaSeq: 5, said: [] })).drop, []);
    assert.deepEqual(settledDelivered(waiting, context({ conversation: "B", metaSeq: 7, said: [] })).drop, []);
    assert.deepEqual(settledDelivered(waiting, context({ conversation: "C", metaSeq: 8, said: [] })).drop, [1]);
  });

  it("does not drop a fresh acknowledgement against a stale shrunk reset", () => {
    const waiting = [item(1, "yes", { after: 8, conversation: "B", ackSeq: 6 })];
    const stale = settledDelivered(waiting, context({ conversation: "B", resetSeq: 5, loaded: true, next: 2, said: [] }));
    assert.deepEqual(stale.drop, []);
    const fresh = settledDelivered(waiting, context({ conversation: "B", resetSeq: 7, loaded: true, next: 2, said: [] }));
    assert.deepEqual(fresh.drop, [1]);
  });

  it("does not match an offline switched prompt against an earlier identical message", () => {
    const waiting = [item(1, "yes", { conversation: "B", ackSeq: 6 })];
    const result = settledDelivered(waiting, context({ conversation: "B", said: [[2, "yes"], [10, "other"]] }));
    assert.deepEqual(result.drop, []);
  });

  it("expires and switches conversations on metadata-only ticks without matching transcript text", () => {
    const unanchored = [item(1, "yes", { conversation: "two" })];
    const metadataOnly = context({
      conversation: "two",
      said: [],
      latestSaid: 8,
      latestSaidText: "yes",
    });
    assert.deepEqual(settledDelivered(unanchored, metadataOnly).drop, []);

    const expired = [item(2, "waiting", { at: 1000, conversation: "two" })];
    const idle = context({ conversation: "two", state: "idle", idleAt: 1000, now: 20000, said: [] });
    assert.deepEqual(settledDelivered(expired, idle), { drop: [2], nextExpireMs: null });

    const switched = [item(3, "yes", { conversation: "B", ackSeq: 6 })];
    const otherConversation = context({ conversation: "C", metaSeq: 7, said: [] });
    assert.deepEqual(settledDelivered(switched, otherConversation).drop, [3]);
  });
});

describe("delivered prompt idle expiration", () => {
  it("returns the exact delay until the next expiration", () => {
    const waiting = [item(1, "waiting", { at: 1000 })];
    const result = settledDelivered(waiting, context({ state: "idle", idleAt: 1000, now: 2000 }));
    assert.deepEqual(result, { drop: [], nextExpireMs: DELIVERED_IDLE_MS - 1000 });
  });

  it("waits the full idle period after work finishes instead of expiring at the turn boundary", () => {
    const waiting = [item(1, "waiting", { at: 1000 })];
    const duringIdle = settledDelivered(waiting, context({ state: "idle", idleAt: 9000, now: 16000 }));
    assert.deepEqual(duringIdle, { drop: [], nextExpireMs: 8000 });
    const expired = settledDelivered(waiting, context({ state: "idle", idleAt: 9000, now: 24000 }));
    assert.deepEqual(expired, { drop: [1], nextExpireMs: null });
  });

  it("expires immediately when the agent was already idle past the limit", () => {
    const waiting = [item(1, "waiting", { at: 1000 })];
    const result = settledDelivered(waiting, context({ state: "idle", idleAt: 500, now: 20000 }));
    assert.deepEqual(result, { drop: [1], nextExpireMs: null });
  });

  it("clamps a future delivery timestamp to the current clock", () => {
    const waiting = [item(1, "waiting", { at: 12000 })];
    const result = settledDelivered(waiting, context({ state: "idle", now: 10000 }));
    assert.deepEqual(result, { drop: [], nextExpireMs: DELIVERED_IDLE_MS });
  });

  it("clamps a future idle timestamp to the current clock", () => {
    const waiting = [item(1, "waiting", { at: 2000 })];
    const result = settledDelivered(waiting, context({ state: "idle", idleAt: 14000, now: 10000 }));
    assert.deepEqual(result, { drop: [], nextExpireMs: DELIVERED_IDLE_MS });
  });

  it("uses the soonest expiration among several waiting prompts", () => {
    const waiting = [item(1, "first", { at: 1000 }), item(2, "second", { at: 4000 })];
    const result = settledDelivered(waiting, context({ state: "idle", idleAt: null, now: 5000 }));
    assert.deepEqual(result, { drop: [], nextExpireMs: 11000 });
  });
});
