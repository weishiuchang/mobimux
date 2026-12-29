import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { AudioFocusHolder, type AudioElementLike } from "./audiofocus.ts";

function fakeAudio(play: AudioElementLike["play"] = () => {}) {
  const calls = { play: 0, pause: 0 };
  const attributes: Array<[string, string]> = [];
  const el: AudioElementLike = {
    loop: false,
    volume: 0,
    muted: true,
    preload: "none",
    currentTime: 4,
    setAttribute(name, value) {
      attributes.push([name, value]);
    },
    play() {
      calls.play++;
      return play();
    },
    pause() {
      calls.pause++;
    },
  };
  return { el, calls, attributes };
}

describe("AudioFocusHolder", () => {
  it("acquires with an inaudible looping media element and releases cleanly", () => {
    const { el, calls, attributes } = fakeAudio();
    let src = "";
    const focus = new AudioFocusHolder({
      createAudio(value) {
        src = value;
        return el;
      },
    });

    focus.acquire();
    assert.equal(src, "/jarvis-focus.wav");
    assert.equal(el.loop, true);
    assert.equal(el.volume, 1);
    assert.equal(el.muted, false);
    assert.equal(el.preload, "auto");
    assert.deepEqual(attributes, [["playsinline", ""]]);
    assert.equal(calls.play, 1);
    assert.equal(focus.active, true);

    focus.release();
    assert.equal(calls.pause, 1);
    assert.equal(el.currentTime, 0);
    assert.equal(focus.active, false);
  });

  it("pauses when a pending play resolves after release", async () => {
    let resolvePlay!: () => void;
    const playing = new Promise<void>((resolve) => {
      resolvePlay = resolve;
    });
    const { el, calls } = fakeAudio(() => playing);
    const focus = new AudioFocusHolder({ createAudio: () => el });

    focus.acquire();
    focus.release();
    assert.equal(calls.pause, 1);
    resolvePlay();
    await playing;
    await Promise.resolve();
    assert.equal(calls.pause, 2);
    assert.equal(focus.active, false);
  });

  it("swallows synchronous throws and rejected play promises", async () => {
    const sync = fakeAudio(() => {
      throw new Error("Autoplay blocked");
    });
    const syncFocus = new AudioFocusHolder({ createAudio: () => sync.el });
    assert.doesNotThrow(() => syncFocus.acquire());

    const unhandled: unknown[] = [];
    const onUnhandled = (reason: unknown) => unhandled.push(reason);
    process.on("unhandledRejection", onUnhandled);
    try {
      const asyncFailure = fakeAudio(() => Promise.reject(new Error("Autoplay blocked")));
      const focus = new AudioFocusHolder({ createAudio: () => asyncFailure.el });
      focus.acquire();
      await new Promise((resolve) => setImmediate(resolve));
      assert.deepEqual(unhandled, []);
      assert.equal(focus.active, true);
    } finally {
      process.off("unhandledRejection", onUnhandled);
    }
  });

  it("is a safe no-op when Audio is unavailable", () => {
    const descriptor = Object.getOwnPropertyDescriptor(globalThis, "Audio");
    Object.defineProperty(globalThis, "Audio", { configurable: true, value: undefined });
    try {
      const focus = new AudioFocusHolder();
      assert.doesNotThrow(() => focus.acquire());
      assert.doesNotThrow(() => focus.release());
      assert.equal(focus.active, false);
    } finally {
      if (descriptor) Object.defineProperty(globalThis, "Audio", descriptor);
      else Reflect.deleteProperty(globalThis, "Audio");
    }
  });
});
