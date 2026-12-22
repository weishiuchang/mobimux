import { describe, it } from "node:test";
import assert from "node:assert/strict";
import { DictationSession, shiftCaret } from "./dictation.js";

describe("DictationSession", () => {
  it("appends live interim and finalized speech after existing typed text", () => {
    const s = new DictationSession("Hey");
    let doc = "Hey";

    const p1 = s.applySpeech(doc, [{ text: "check the", isFinal: false }]);
    assert.equal(p1?.value, "Hey check the");
    assert.equal(p1?.insert, " check the");
    assert.equal(p1?.committed, false);
    doc = p1!.value;

    const p2 = s.applySpeech(doc, [{ text: "check the logs", isFinal: false }]);
    assert.equal(p2?.value, "Hey check the logs");
    doc = p2!.value;

    // Finalizing the exact same words commits them without touching the DOM.
    const p3 = s.applySpeech(doc, [{ text: "check the logs", isFinal: true }]);
    assert.equal(p3, null);

    // Next segment appends seamlessly even when the browser omits a leading space.
    const p4 = s.applySpeech(doc, [
      { text: "check the logs", isFinal: true },
      { text: "please", isFinal: true },
    ]);
    assert.equal(p4?.value, "Hey check the logs please");
    assert.equal(p4?.committed, true);
  });

  it("preserves trailing newlines and spaces when starting dictation", () => {
    const s = new DictationSession("Line 1\n");
    const p = s.applySpeech("Line 1\n", [{ text: "second line", isFinal: true }]);
    assert.equal(p?.value, "Line 1\nsecond line");
  });

  it("keeps manual typo fixes in finalized speech when speaking more or stopping", () => {
    const s = new DictationSession("");
    let doc = "";

    doc = s.applySpeech(doc, [{ text: "fix the bug in moby mux", isFinal: true }])!.value;
    assert.equal(doc, "fix the bug in moby mux");

    // User fixes the typo inline while dictation is still open.
    doc = "fix the bug in mobimux";
    s.syncUserEdit(doc);

    // Re-emitting the finalized segment on stop must never revert the manual edit.
    assert.equal(s.applySpeech(doc, [{ text: "fix the bug in moby mux", isFinal: true }]), null);

    // Continuing to speak weaves after the manually fixed text.
    const p = s.applySpeech(doc, [
      { text: "fix the bug in moby mux", isFinal: true },
      { text: " and add a test", isFinal: false },
    ]);
    assert.equal(p?.value, "fix the bug in mobimux and add a test");
    doc = p!.value;

    const pFinal = s.applySpeech(doc, [
      { text: "fix the bug in moby mux", isFinal: true },
      { text: " and add a test", isFinal: true },
    ]);
    assert.equal(pFinal, null);
    assert.equal(doc, "fix the bug in mobimux and add a test");
  });

  it("keeps manual typo fixes made inside an active interim utterance", () => {
    const s = new DictationSession("");
    let doc = "";

    doc = s.applySpeech(doc, [{ text: "fix the bug in moby mux", isFinal: false }])!.value;
    assert.equal(doc, "fix the bug in moby mux");

    // User edits before the browser finalizes the utterance.
    doc = "fix the bug in mobimux";
    s.syncUserEdit(doc);

    // Finalizing with capitalization and a period must not overwrite or duplicate.
    assert.equal(s.applySpeech(doc, [{ text: "Fix the bug in moby mux.", isFinal: true }]), null);
    assert.equal(doc, "fix the bug in mobimux");

    // Further speech weaves cleanly after the edited text.
    const next = s.applySpeech(doc, [
      { text: "Fix the bug in moby mux.", isFinal: true },
      { text: "run the tests", isFinal: true },
    ]);
    assert.equal(next?.value, "fix the bug in mobimux run the tests");
  });

  it("appends only new words when the same edited interim utterance keeps growing", () => {
    const s = new DictationSession("");
    let doc = s.applySpeech("", [{ text: "fix moby mux in the parser", isFinal: false }])!.value;

    // Fix typo in the middle of the live interim text.
    doc = "fix mobimux in the parser";
    s.syncUserEdit(doc);

    // Recognizer continues the same interim utterance with new words and a spelling tweak.
    const p1 = s.applySpeech(doc, [{ text: "fix moby max in the parser and add", isFinal: false }]);
    assert.equal(p1?.value, "fix mobimux in the parser and add");
    doc = p1!.value;

    // Caret left in the middle ("fix mobimux|") stays put while new words append at the end.
    assert.equal(shiftCaret(11, p1!.start, p1!.oldEnd, p1!.newEnd), 11);

    // Recognizer revises the newly spoken tail and finalizes.
    const p2 = s.applySpeech(doc, [{ text: "Fix moby max in the parser and add a test.", isFinal: true }]);
    assert.equal(p2?.value, "fix mobimux in the parser and add a test.");
  });

  it("keeps newly appended words even when the recognizer merges revised interim words", () => {
    const s = new DictationSession("");
    let doc = s.applySpeech("", [{ text: "fix moby mux", isFinal: false }])!.value;

    doc = "fix mobimux";
    s.syncUserEdit(doc);

    // Recognizer merges "moby mux" -> "mobymax" and appends "now please": neither word may drop.
    const p = s.applySpeech(doc, [{ text: "fix mobymax now please", isFinal: true }]);
    assert.equal(p?.value, "fix mobimux now please");
  });

  it("handles two inline edits inside one long interim utterance without losing either", () => {
    const s = new DictationSession("");
    let doc = s.applySpeech("", [{ text: "check moby mux", isFinal: false }])!.value;

    doc = "check mobimux";
    s.syncUserEdit(doc);

    doc = s.applySpeech(doc, [{ text: "check moby mux in the parcer", isFinal: false }])!.value;
    assert.equal(doc, "check mobimux in the parcer");

    doc = "check mobimux in the parser";
    s.syncUserEdit(doc);

    const p = s.applySpeech(doc, [{ text: "Check moby mux in the parcer please.", isFinal: true }]);
    assert.equal(p?.value, "check mobimux in the parser please.");
  });

  it("does not emit broken fragments on word re-tokenization or partial-word growth", () => {
    // Re-tokenization: "github" -> "git hub"
    const s1 = new DictationSession("");
    let d1 = s1.applySpeech("", [{ text: "check github", isFinal: false }])!.value;
    d1 = "check GitHub";
    s1.syncUserEdit(d1);
    assert.equal(s1.applySpeech(d1, [{ text: "Check git hub", isFinal: true }]), null);
    assert.equal(d1, "check GitHub");

    // Partial word growth: "he" -> "hello" must not append "llo"
    const s2 = new DictationSession("");
    let d2 = s2.applySpeech("", [{ text: "he", isFinal: false }])!.value;
    d2 = "Hi";
    s2.syncUserEdit(d2);
    assert.equal(s2.applySpeech(d2, [{ text: "hello", isFinal: false }]), null);
    const p = s2.applySpeech(d2, [{ text: "hello world", isFinal: true }]);
    assert.equal(p?.value, "Hi world");
  });

  it("handles multi-segment interim split/merge across finalization", () => {
    const s = new DictationSession("");
    let doc = s.applySpeech("", [
      { text: "hello", isFinal: false },
      { text: "world", isFinal: false },
    ])!.value;
    assert.equal(doc, "hello world");

    doc = "hello mobimux";
    s.syncUserEdit(doc);

    // First segment finalizes while second stays interim: neither duplicates.
    assert.equal(
      s.applySpeech(doc, [
        { text: "Hello", isFinal: true },
        { text: "world", isFinal: false },
      ]),
      null,
    );

    // Second segment continues with new words.
    const p = s.applySpeech(doc, [
      { text: "Hello", isFinal: true },
      { text: "world and tests", isFinal: true },
    ]);
    assert.equal(p?.value, "hello mobimux and tests");
  });

  it("weaves manual typing at the end and respects edits before an active interim span", () => {
    const s = new DictationSession("");
    let doc = s.applySpeech("", [{ text: "check the server in", isFinal: true }])!.value;

    // User types a file path at the end via fast-path range sync, then keeps dictating.
    doc = "check the server in src/relay.rs";
    s.syncUserRange(doc, 19, 19, 32);

    doc = s.applySpeech(doc, [
      { text: "check the server in", isFinal: true },
      { text: "and see why it fails", isFinal: false },
    ])!.value;
    assert.equal(doc, "check the server in src/relay.rs and see why it fails");

    // User edits earlier finalized text while the second segment is still interim.
    doc = "check the relay in src/relay.rs and see why it fails";
    s.syncUserRange(doc, 10, 16, 15);

    // The active second segment still updates smoothly in place at the end.
    const p = s.applySpeech(doc, [
      { text: "check the server in", isFinal: true },
      { text: "and see why it reconnects", isFinal: true },
    ]);
    assert.equal(p?.value, "check the relay in src/relay.rs and see why it reconnects");
  });

  it("does not insert English spaces into CJK segments or before CJK punctuation", () => {
    const s = new DictationSession("");
    let doc = s.applySpeech("", [
      { text: "こんにちは", isFinal: true },
      { text: "世界", isFinal: true },
    ])!.value;
    assert.equal(doc, "こんにちは世界");

    const p = s.applySpeech(doc, [
      { text: "こんにちは", isFinal: true },
      { text: "世界", isFinal: true },
      { text: "。", isFinal: true },
    ]);
    assert.equal(p?.value, "こんにちは世界。");
  });

  it("does not resurrect text cleared while dictating and detects unsynced edits", () => {
    const s = new DictationSession("");
    let doc = s.applySpeech("", [{ text: "old draft", isFinal: false }])!.value;

    // Clear the box without even calling syncUserEdit first: applySpeech still detects the diff.
    doc = "";
    assert.equal(s.applySpeech(doc, [{ text: "old draft", isFinal: true }]), null);

    const p = s.applySpeech(doc, [
      { text: "old draft", isFinal: true },
      { text: "fresh prompt", isFinal: true },
    ]);
    assert.equal(p?.value, "fresh prompt");
  });

  it("keeps caret following at the end while preserving an earlier or boundary edit caret", () => {
    assert.equal(shiftCaret(0, 0, 0, 5), 5);
    assert.equal(shiftCaret(5, 0, 5, 12), 12);
    assert.equal(shiftCaret(4, 10, 15, 22), 4);
    // Caret immediately before a non-empty live interim span must stay put as that span updates.
    assert.equal(shiftCaret(8, 8, 12, 18), 8);
    assert.equal(shiftCaret(18, 10, 15, 22), 25);
  });
});
