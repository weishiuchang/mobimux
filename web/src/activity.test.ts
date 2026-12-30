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
  it("clears earlier-turn thinking and fallback on reset, append, answer, and idle->working", () => {
    const t = new ActivityState(false);
    t.onMeta("working", null);
    t.onReset([
      user("turn 1"),
      thinking("old thought from turn 1"),
      user("turn 2"),
    ]);
    assert.equal(t.current(), null);

    t.onPrepend([thinking("ancient thought")]);
    assert.equal(t.current(), null);

    t.onAppend([thinking("turn 2 step 1\nmore detail")]);
    assert.equal(t.current(), "turn 2 step 1\nmore detail");
    t.onMeta("working", "turn 2 step 1");
    assert.equal(t.current(), "turn 2 step 1\nmore detail");

    t.onAppend([tool(), thinking("turn 2 step 2")]);
    assert.equal(t.current(), "turn 2 step 2");

    t.onAppend([answer()]);
    assert.equal(t.current(), null);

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
    t.onMeta("working", "fresh thought");
    assert.equal(t.current(), "fresh thought");
  });

  it("shows live streaming meta.thinking over earlier thinking and retains it when an aside clears meta mid-step", () => {
    const t = new ActivityState(false);
    t.onReset([user("ask"), thinking("block 1 full text")]);
    assert.equal(t.current(), "block 1 full text");

    t.onMeta("working", "block 2 streaming...");
    assert.equal(t.current(), "block 2 streaming...");

    // Streaming asides clear meta.thinking to null on toolcall_start/text_start before Ev::Thinking arrives.
    t.onMeta("working", null);
    assert.equal(t.current(), "block 2 streaming...");
    t.onAppend([tool("grep foo")]);
    assert.equal(t.current(), "block 2 streaming...");

    // Finalized thinking upgrades the cached streaming excerpt to full multi-line text.
    t.onAppend([thinking("block 2 streaming...\nfull paragraph")]);
    assert.equal(t.current(), "block 2 streaming...\nfull paragraph");

    // Empty thinking on a later step keeps the finalized cached thinking rather than flashing a tool call.
    t.onAppend([result(), thinking(""), tool("cargo test")]);
    assert.equal(t.current(), "block 2 streaming...\nfull paragraph");
  });

  it("retains cached turn thinking across empty-thinking steps, tool calls, and interim messages", () => {
    const t = new ActivityState(false);
    t.onMeta("working", null);

    t.onReset([user("ask"), thinking("Inspecting zoom.ts"), tool("read zoom.ts"), tool("read style.css")]);
    assert.equal(t.current(), "Inspecting zoom.ts");

    t.onAppend([result()]);
    assert.equal(t.current(), "Inspecting zoom.ts");

    t.onAppend([thinking(""), tool("cargo test")]);
    assert.equal(t.current(), "Inspecting zoom.ts");

    t.onAppend([result(), says("Checking clippy next."), tool("cargo clippy")]);
    assert.equal(t.current(), "Inspecting zoom.ts");

    t.onAppend([result(), thinking("Two causes left"), tool("read bar.ts")]);
    assert.equal(t.current(), "Two causes left");

    t.onAppend([result(), thinking("   \n "), tool("edit bar.ts")]);
    assert.equal(t.current(), "Two causes left");
  });

  it("falls back to tool calls and interim messages only while the turn has no thinking at all", () => {
    const t = new ActivityState(false);
    t.onMeta("working", null);

    t.onReset([user("ask"), thinking(""), tool("read zoom.ts")]);
    assert.equal(t.current(), "Bash read zoom.ts");

    t.onAppend([result(), says("## Reading the **docs** on `foo`\nnow:\n\nMore below.")]);
    assert.equal(t.current(), "Reading the docs on foo now:");
    t.onAppend([tool("rg foo")]);
    assert.equal(t.current(), "Bash rg foo");

    // Long interim message without thinking is truncated cleanly.
    t.onAppend([result(), says("x".repeat(400))]);
    assert.equal(t.current(), `${"x".repeat(300)}…`);

    // Once thinking finally arrives in this turn, it replaces fallback and stays over later tool calls.
    t.onAppend([result(), thinking("Found the root cause"), tool("edit zoom.ts")]);
    assert.equal(t.current(), "Found the root cause");
    t.onAppend([result(), tool("cargo test")]);
    assert.equal(t.current(), "Found the root cause");

    // A new turn starts with no cached thinking, so tool-call fallback works again until it thinks.
    t.onAppend([user("next"), tool("git status")]);
    assert.equal(t.current(), "Bash git status");
  });

  it("keeps what a new turn did before the server said it is working", () => {
    const t = new ActivityState(false);
    t.onMeta("working", null);
    t.onReset([user("one"), thinking("turn 1 thought"), tool("first")]);
    t.onMeta("idle", "turn 1 thought");
    t.onAppend([user("two"), tool("second")]);
    t.onMeta("working", "turn 1 thought");
    assert.equal(t.current(), "Bash second");

    // Next turn's start clears it when no prompt has arrived yet.
    t.onMeta("idle", null);
    t.onMeta("working", null);
    assert.equal(t.current(), null);
  });

  it("recovers earlier turn thinking on long-turn resets and prepends without clobbering newer thinking", () => {
    // Long turn (>1 page): meta arrives before reset whose page has only tool calls.
    const metaFirst = new ActivityState(false);
    metaFirst.onMeta("working", "long turn thought");
    metaFirst.onReset([result(), tool("step2 tool")]);
    assert.equal(metaFirst.current(), "long turn thought");
    metaFirst.onPrepend([user("start"), thinking("long turn thought\nsecond line"), tool("grep"), result()]);
    assert.equal(metaFirst.current(), "long turn thought\nsecond line");

    // Long turn (>1 page): reset arrives before meta.
    const resetFirst = new ActivityState(false);
    resetFirst.onReset([result(), tool("step2 tool")]);
    assert.equal(resetFirst.current(), "Bash step2 tool");
    resetFirst.onMeta("working", "long turn thought");
    assert.equal(resetFirst.current(), "long turn thought");

    // Prepending an earlier step's thinking in the same turn upgrades a tool-call fallback across results.
    const multiStep = new ActivityState(false);
    multiStep.onMeta("working", null);
    multiStep.onReset([result(), tool("step2 tool")]);
    assert.equal(multiStep.current(), "Bash step2 tool");
    multiStep.onPrepend([user("start"), thinking("step1 thought"), tool("step1 tool")]);
    assert.equal(multiStep.current(), "step1 thought");

    // Prepending older step 1 thinking never clobbers genuinely newer live streaming thinking.
    const liveNewer = new ActivityState(false);
    liveNewer.onReset([result(), result()]);
    liveNewer.onMeta("working", "step 2 streaming...");
    liveNewer.onPrepend([user("start"), thinking("step 1 full text")]);
    assert.equal(liveNewer.current(), "step 2 streaming...");

    // Prepending across a turn boundary never leaks an earlier turn's thinking or tool call.
    const bounded = new ActivityState(false);
    bounded.onMeta("working", null);
    bounded.onReset([result()]);
    bounded.onPrepend([thinking("previous turn"), tool("old"), user("start"), thinking("")]);
    assert.equal(bounded.current(), null);
    bounded.onPrepend([thinking("even older"), tool("older")]);
    assert.equal(bounded.current(), null);
  });

  it("ignores parent state transitions and meta.thinking for subagents while caching own turn thinking", () => {
    const t = new ActivityState(true);
    t.onMeta("idle", "parent thought");
    t.onReset([result(), tool("sub step 1")]);
    assert.equal(t.current(), "Bash sub step 1");

    t.onAppend([thinking("subagent thought")]);
    assert.equal(t.current(), "subagent thought");

    t.onAppend([result(), thinking(""), tool("sub step 2")]);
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
