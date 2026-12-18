import assert from "node:assert/strict";
import { afterEach, describe, it } from "node:test";
import { speechQueue, stopSpeaking } from "./speak.ts";

type UtteranceLike = {
  text: string;
  lang: string;
  rate: number;
  onstart: (() => void) | null;
  onend: (() => void) | null;
  onerror: ((e: { error: string }) => void) | null;
};

const g = globalThis as Record<string, unknown>;
const origWindow = g.window;
const origDocument = g.document;
const origSynth = g.speechSynthesis;
const origUtterance = g.SpeechSynthesisUtterance;
const origStorageDesc = Object.getOwnPropertyDescriptor(globalThis, "localStorage");

function installFakeSpeech() {
  const spoken: UtteranceLike[] = [];
  let cancels = 0;
  let speaking = false;
  let pending = false;

  const synth = {
    get speaking() {
      return speaking;
    },
    get pending() {
      return pending;
    },
    resume() {},
    cancel() {
      cancels++;
      speaking = false;
      pending = false;
    },
    speak(u: UtteranceLike) {
      speaking = true;
      spoken.push(u);
    },
  };

  class FakeUtterance implements UtteranceLike {
    text: string;
    lang = "";
    rate = 1;
    onstart: (() => void) | null = null;
    onend: (() => void) | null = null;
    onerror: ((e: { error: string }) => void) | null = null;
    constructor(text: string) {
      this.text = text;
    }
  }

  const timers = new Map<number, () => void>();
  let nextTimer = 1;

  g.window = {
    setTimeout(fn: () => void) {
      const id = nextTimer++;
      timers.set(id, fn);
      return id;
    },
    clearTimeout(id: number) {
      timers.delete(id);
    },
  };
  g.clearTimeout = (id: number) => timers.delete(id);
  g.document = {
    visibilityState: "visible",
    documentElement: { lang: "en-US" },
    addEventListener() {},
  };
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: { getItem: () => null, setItem() {}, removeItem() {} },
  });
  g.speechSynthesis = synth;
  g.SpeechSynthesisUtterance = FakeUtterance;

  const finishLast = () => {
    const u = spoken.at(-1);
    assert.ok(u, "expected an active utterance");
    speaking = false;
    u.onstart?.();
    u.onend?.();
  };

  const flushTimers = () => {
    const batch = [...timers.entries()];
    timers.clear();
    for (const [, fn] of batch) fn();
  };

  return {
    spoken,
    cancels: () => cancels,
    finishLast,
    flushTimers,
  };
}

const origClearTimeout = g.clearTimeout;

afterEach(() => {
  if (g.speechSynthesis) stopSpeaking();
  if (origWindow === undefined) delete g.window;
  else g.window = origWindow;
  if (origClearTimeout === undefined) delete g.clearTimeout;
  else g.clearTimeout = origClearTimeout;
  if (origDocument === undefined) delete g.document;
  else g.document = origDocument;
  if (origSynth === undefined) delete g.speechSynthesis;
  else g.speechSynthesis = origSynth;
  if (origUtterance === undefined) delete g.SpeechSynthesisUtterance;
  else g.SpeechSynthesisUtterance = origUtterance;
  if (origStorageDesc) Object.defineProperty(globalThis, "localStorage", origStorageDesc);
  else delete g.localStorage;
});

describe("speechQueue", () => {
  it("skips no-op cancel when idle and starts immediately without cooldown", () => {
    const env = installFakeSpeech();
    stopSpeaking();
    assert.equal(env.cancels(), 0);

    let done = false;
    const q = speechQueue({ onDone: () => (done = true) });
    assert.equal(q.push("First reply."), true);
    assert.equal(env.cancels(), 0);
    assert.equal(env.spoken.length, 1);
    assert.equal(env.spoken[0].text, "First reply.");

    env.finishLast();
    assert.equal(done, true);
  });

  it("appends blocks seamlessly without cancelling and compacts consumed pieces", () => {
    const env = installFakeSpeech();
    let doneCount = 0;
    const q = speechQueue({ onDone: () => doneCount++ });

    assert.equal(q.push("Block zero."), true);
    assert.equal(env.spoken.length, 1);

    // Push 220 more blocks one-by-one as previous utterances complete — exceeds the 200-piece
    // unread cap total, proving consumed prefixes are compacted instead of pinning the queue.
    for (let i = 1; i <= 220; i++) {
      assert.equal(q.push(`Block ${i}.`), true);
      env.finishLast();
      env.flushTimers();
    }
    env.finishLast();

    assert.equal(env.cancels(), 0, "appending must never cancel active playback");
    assert.equal(doneCount, 1);
    assert.equal(env.spoken.length, 221);
    assert.equal(env.spoken.at(-1)?.text, "Block two hundred twenty.");
  });

  it("reports wasCancelled=true on stopSpeaking and wasCancelled=false on natural completion", () => {
    const env = installFakeSpeech();
    const results: Array<[string | null, boolean]> = [];
    const q1 = speechQueue({ onDone: (p, c) => results.push([p, c]) });
    assert.equal(q1.push("Interrupted block."), true);
    stopSpeaking();
    assert.deepEqual(results, [[null, true]]);

    const q2 = speechQueue({ onDone: (p, c) => results.push([p, c]) });
    assert.equal(q2.push("Completed block."), true);
    env.flushTimers();
    env.finishLast();
    assert.deepEqual(results, [
      [null, true],
      [null, false],
    ]);
  });
});
