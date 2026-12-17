import { describe, it } from "node:test";
import assert from "node:assert/strict";
import { listen } from "./speech.js";

class FakeRecognition {
  static latest: FakeRecognition | null = null;
  lang = "";
  continuous = false;
  interimResults = false;
  onresult: ((e: { resultIndex: number; results: ArrayLike<{ isFinal: boolean; 0: { transcript: string } }> }) => void) | null = null;
  onerror: ((e: { error: string }) => void) | null = null;
  onend: (() => void) | null = null;
  stopped = 0;
  aborted = 0;
  start() {
    FakeRecognition.latest = this;
  }
  stop() {
    this.stopped++;
  }
  abort() {
    this.aborted++;
  }
  emit(transcript: string, isFinal = true) {
    this.onresult?.({ resultIndex: 0, results: [{ isFinal, 0: { transcript } }] });
  }
  end() {
    this.onend?.();
  }
}

function withFakeSpeech(run: () => void) {
  const prevWindow = (globalThis as { window?: unknown }).window;
  const prevNav = Object.getOwnPropertyDescriptor(globalThis, "navigator");
  (globalThis as { window?: unknown }).window = { SpeechRecognition: FakeRecognition };
  Object.defineProperty(globalThis, "navigator", { value: { language: "en-US", userAgent: "" }, configurable: true });
  try {
    run();
  } finally {
    (globalThis as { window?: unknown }).window = prevWindow;
    if (prevNav) Object.defineProperty(globalThis, "navigator", prevNav);
  }
}

describe("listen", () => {
  it("cancel discards trailing final results after sending a prompt", () => {
    withFakeSpeech(() => {
      let draft = "";
      let doneCount = 0;
      const h = listen(
        (said) => {
          draft = said;
        },
        () => {
          doneCount++;
        },
      );
      const r = FakeRecognition.latest!;
      r.emit("hello world", false);
      assert.equal(draft, "hello world");

      // Sending clears the composer and cancels active dictation.
      h.cancel();
      draft = "";
      assert.equal(r.aborted, 1);
      assert.equal(doneCount, 1);

      // A trailing final result or end event from the browser must not rewrite the cleared box.
      r.emit("hello world", true);
      r.end();
      assert.equal(draft, "");
      assert.equal(doneCount, 1);
    });
  });

  it("stop keeps flushing the final word before ending", () => {
    withFakeSpeech(() => {
      let draft = "";
      let doneCount = 0;
      const h = listen(
        (said) => {
          draft = said;
        },
        () => {
          doneCount++;
        },
      );
      const r = FakeRecognition.latest!;
      r.emit("hello", false);
      h.stop();
      assert.equal(r.stopped, 1);
      r.emit("hello world", true);
      r.end();
      assert.equal(draft, "hello world");
      assert.equal(doneCount, 1);
    });
  });

  it("reports only the active resultIndex segment as latest in continuous mode", () => {
    withFakeSpeech(() => {
      let full = "";
      let recent = "";
      const h = listen(
        (said, latest) => {
          full = said;
          recent = latest;
        },
        () => {},
        { once: false },
      );
      const r = FakeRecognition.latest!;
      r.onresult?.({
        resultIndex: 1,
        results: [
          { isFinal: true, 0: { transcript: "old stop echo " } },
          { isFinal: false, 0: { transcript: "new words" } },
        ],
      });
      assert.equal(full, "old stop echo new words");
      assert.equal(recent, "new words");
      h.cancel();
    });
  });

  it("latestOnly skips prior finalized segments completely", () => {
    withFakeSpeech(() => {
      let seenSaid = "";
      let seenLatest = "";
      const h = listen(
        (said, latest) => {
          seenSaid = said;
          seenLatest = latest;
        },
        () => {},
        { once: false, latestOnly: true },
      );
      const r = FakeRecognition.latest!;
      // Index 0 intentionally throws if accessed, proving latestOnly never scans prior segments.
      const results = {
        length: 2,
        get 0(): never {
          throw new Error("should not read prior results");
        },
        1: { isFinal: false, 0: { transcript: "stop" } },
      };
      r.onresult?.({ resultIndex: 1, results });
      assert.equal(seenSaid, "stop");
      assert.equal(seenLatest, "stop");
      h.cancel();
    });
  });
});
