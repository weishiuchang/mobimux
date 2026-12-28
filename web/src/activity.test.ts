import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { ActivityState, typingBubbleMode } from "./activity.ts";
import type { Ev } from "./types.ts";

const user = (text: string): Ev => ({ k: "user", text });
const answer = (): Ev => ({ k: "answer", answers: [{ question: "Q", answer: "A" }] });
const thinking = (text: string): Ev => ({ k: "thinking", text });
const tool = (summary = "ls"): Ev => ({ k: "tool", id: "t1", name: "Bash", summary });
const says = (text: string): Ev => ({ k: "assistant", text });
const result = (): Ev => ({ k: "result", id: "t1", text: "a\nb", error: false });

describe("ActivityState", () => {
  it("clears what earlier turns did on reset, append, and idle->working", () => {
    const t = new ActivityState(false);
    t.onMeta("working", null);
    t.onReset([
      user("turn 1"),
      thinking("old thought from turn 1"),
      user("turn 2"),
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
    const t = new ActivityState(false);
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
    const t = new ActivityState(false);
    t.onReset([user("ask"), thinking("block 1 full text")]);
    assert.equal(t.current(), "block 1 full text");

    // Streaming delta for block 2 arrives via meta before Ev::Thinking is appended.
    t.onMeta("working", "block 2 streaming...");
    assert.equal(t.current(), "block 2 streaming...");

    // Finalized block 2 arrives via append and replaces the streaming excerpt.
    t.onAppend([thinking("block 2 streaming...\nfull paragraph")]);
    assert.equal(t.current(), "block 2 streaming...\nfull paragraph");
  });

  it("shows the newest of thinking, messages and tool calls", () => {
    const t = new ActivityState(false);
    t.onMeta("working", null);
    // Reasoning the agent keeps to itself has no text.
    t.onReset([user("ask"), thinking(""), tool("cargo test")]);
    assert.equal(t.current(), "Bash cargo test");
    t.onAppend([result(), thinking("")]);
    assert.equal(t.current(), "Bash cargo test");
    t.onAppend([says("## Reading the **docs** on `foo`\nnow:\n\nMore below.")]);
    assert.equal(t.current(), "Reading the docs on foo now:");
    t.onAppend([thinking("Two causes left")]);
    assert.equal(t.current(), "Two causes left");
    t.onAppend([says("x".repeat(400))]);
    assert.equal(t.current(), `${"x".repeat(300)}…`);
  });

  it("keeps a newer tool call when the server's excerpt of earlier thinking comes late", () => {
    const t = new ActivityState(false);
    t.onMeta("working", null);
    t.onReset([user("ask")]);
    t.onAppend([thinking("Checking the limit\nin detail"), tool("grep limit")]);
    t.onMeta("working", "Checking the limit");
    assert.equal(t.current(), "Bash grep limit");
    // The excerpt first, then its event with what followed.
    t.onMeta("working", "Next, the labels");
    assert.equal(t.current(), "Next, the labels");
    t.onAppend([thinking("Next, the labels"), tool("grep label")]);
    assert.equal(t.current(), "Bash grep label");
  });

  it("keeps what a new turn did before the server said it is working", () => {
    const t = new ActivityState(false);
    t.onMeta("working", null);
    t.onReset([user("one"), tool("first")]);
    t.onMeta("idle", null);
    t.onAppend([user("two"), tool("second")]);
    t.onMeta("working", null);
    assert.equal(t.current(), "Bash second");
    // The next turn's start clears it, with no prompt seen yet.
    t.onMeta("idle", null);
    t.onMeta("working", null);
    assert.equal(t.current(), null);
  });

  it("reads a long turn's start as it is loaded, without crossing into the turn before", () => {
    const t = new ActivityState(false);
    t.onMeta("working", "long turn thought");
    t.onReset([result(), result()]);
    assert.equal(t.current(), "long turn thought");
    t.onPrepend([user("start"), thinking("long turn thought\nsecond line"), result()]);
    assert.equal(t.current(), "long turn thought\nsecond line");

    const u = new ActivityState(false);
    u.onMeta("working", null);
    u.onReset([result()]);
    u.onPrepend([tool("old"), user("start"), thinking("")]);
    assert.equal(u.current(), null);
    u.onPrepend([tool("older")]);
    assert.equal(u.current(), null);
  });

  it("ignores parent state transitions and meta.thinking for subagents", () => {
    const t = new ActivityState(true);
    t.onMeta("idle", "parent thought");
    t.onReset([result()]);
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

  it("shows dots or activity according to expanded state once online", () => {
    assert.equal(typingBubbleMode(true, false), "dots");
    assert.equal(typingBubbleMode(true, true), "activity");
  });
});
