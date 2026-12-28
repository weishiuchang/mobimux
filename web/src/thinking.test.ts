import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { ThinkingState, typingBubbleMode } from "./thinking.ts";
import type { Ev } from "./types.ts";

const user = (text: string): Ev => ({ k: "user", text });
const answer = (): Ev => ({ k: "answer", answers: [{ question: "Q", answer: "A" }] });
const thinking = (text: string): Ev => ({ k: "thinking", text });
const tool = (): Ev => ({ k: "tool", id: "t1", name: "Bash", summary: "ls" });

describe("ThinkingState", () => {
  it("clears stale thinking from earlier turns on reset, append, and idle->working", () => {
    const t = new ThinkingState(false);
    t.onMeta("working", null);
    t.onReset([
      user("turn 1"),
      thinking("old thought from turn 1"),
      user("turn 2"),
      tool(),
    ]);
    assert.equal(t.current(), null);

    // Prepending older history never resurrects turn 1's thinking once a turn boundary was seen.
    t.onPrepend([thinking("ancient thought")]);
    assert.equal(t.current(), null);

    // New thinking in turn 2 appears and updates live as newer thinking arrives.
    t.onAppend([thinking("turn 2 step 1\nmore detail")]);
    assert.equal(t.current(), "turn 2 step 1\nmore detail");
    // Matching one-line meta summary does not downgrade full multi-line thinking.
    t.onMeta("working", "turn 2 step 1");
    assert.equal(t.current(), "turn 2 step 1\nmore detail");

    t.onAppend([tool(), thinking("turn 2 step 2")]);
    assert.equal(t.current(), "turn 2 step 2");

    // Answering a dialog resets pre-question thinking.
    t.onAppend([answer()]);
    assert.equal(t.current(), null);

    // Transitioning idle -> working clears previous turn thinking even before Ev::User arrives.
    t.onAppend([thinking("finished turn thought")]);
    t.onMeta("idle", "finished turn thought");
    t.onMeta("working", "finished turn thought");
    assert.equal(t.current(), null);
  });

  it("excludes invalidated pre-turn meta thinking before initial reset and on no-boundary reset", () => {
    const t = new ThinkingState(false);
    t.onMeta("idle", "old");
    t.onMeta("working", "old");
    assert.equal(t.current(), null);
    t.onReset([tool(), tool()]);
    assert.equal(t.current(), null);
    // Once metadata publishes genuinely new thinking, it becomes visible again.
    t.onMeta("working", "fresh thought");
    assert.equal(t.current(), "fresh thought");
  });

  it("shows live streaming meta.thinking over an earlier finalized thinking block", () => {
    const t = new ThinkingState(false);
    t.onReset([user("ask"), thinking("block 1 full text")]);
    assert.equal(t.current(), "block 1 full text");

    // Streaming delta for block 2 arrives via meta before Ev::Thinking is appended.
    t.onMeta("working", "block 2 streaming...");
    assert.equal(t.current(), "block 2 streaming...");

    // Finalized block 2 arrives via append and replaces the streaming excerpt.
    t.onAppend([thinking("block 2 streaming...\nfull paragraph")]);
    assert.equal(t.current(), "block 2 streaming...\nfull paragraph");
  });

  it("keeps current-turn thinking above the loaded page on long turns without crossing turns", () => {
    const t = new ThinkingState(false);
    t.onMeta("working", "long turn thought");
    t.onReset([tool(), tool()]);
    assert.equal(t.current(), "long turn thought");

    // Prepending the rest of the same turn upgrades to the full multi-line thinking.
    t.onPrepend([user("start"), thinking("long turn thought\nsecond line"), tool()]);
    assert.equal(t.current(), "long turn thought\nsecond line");
  });

  it("ignores parent state transitions and meta.thinking for subagents", () => {
    const t = new ThinkingState(true);
    t.onMeta("idle", "parent thought");
    t.onReset([tool()]);
    assert.equal(t.current(), null);
    t.onAppend([thinking("subagent thought")]);
    assert.equal(t.current(), "subagent thought");
    // Parent idle -> working must never wipe a running subagent's thinking.
    t.onMeta("working", "parent thought");
    assert.equal(t.current(), "subagent thought");
  });
});

describe("typingBubbleMode", () => {
  it("switches to offline whenever the backend connection is down, regardless of expanded state", () => {
    assert.equal(typingBubbleMode(false, false), "offline");
    assert.equal(typingBubbleMode(false, true), "offline");
  });

  it("shows dots or thinking according to expanded state once online", () => {
    assert.equal(typingBubbleMode(true, false), "dots");
    assert.equal(typingBubbleMode(true, true), "thinking");
  });
});
