import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  ScreenWakeLock,
  type ScreenWakeLockEnv,
  type WakeLockSentinelLike,
  type WakeLockState,
} from "./wakelock.js";

function makeFakeSentinel() {
  let released = false;
  let releaseCalls = 0;
  const listeners = new Set<() => void>();
  const sentinel: WakeLockSentinelLike = {
    get released() {
      return released;
    },
    async release() {
      releaseCalls++;
      released = true;
    },
    addEventListener(_type, fn) {
      listeners.add(fn);
    },
    removeEventListener(_type, fn) {
      listeners.delete(fn);
    },
  };
  return {
    sentinel,
    get releaseCalls() {
      return releaseCalls;
    },
    fireOsRelease() {
      released = true;
      for (const fn of Array.from(listeners)) {
        listeners.delete(fn);
        fn();
      }
    },
  };
}

function makeFakeEnv() {
  let hidden = false;
  let clock = 1000;
  let nextTimerId = 1;
  const timers = new Map<number, { ms: number; fn: () => void }>();
  const listeners = new Map<string, Set<() => void>>();
  const key = (t: "window" | "document", ev: string) => `${t}:${ev}`;

  const env: ScreenWakeLockEnv = {
    wakeLock: null,
    isHidden: () => hidden,
    now: () => clock,
    addListener(target, type, fn) {
      const k = key(target, type);
      if (!listeners.has(k)) listeners.set(k, new Set());
      listeners.get(k)!.add(fn);
    },
    removeListener(target, type, fn) {
      listeners.get(key(target, type))?.delete(fn);
    },
    setTimeout(fn, ms) {
      const id = nextTimerId++;
      timers.set(id, { ms, fn });
      return id;
    },
    clearTimeout(id) {
      timers.delete(id);
    },
  };

  return {
    env,
    timers,
    setHidden(v: boolean) {
      hidden = v;
    },
    advanceClock(ms: number) {
      clock += ms;
    },
    listenerCount(target: "window" | "document", type: string) {
      return listeners.get(key(target, type))?.size ?? 0;
    },
    fire(target: "window" | "document", type: string) {
      for (const fn of Array.from(listeners.get(key(target, type)) ?? [])) fn();
    },
    flushNextTimer() {
      const first = timers.entries().next().value as [number, { ms: number; fn: () => void }] | undefined;
      if (!first) return null;
      timers.delete(first[0]);
      first[1].fn();
      return first[1].ms;
    },
  };
}

async function microtasks() {
  await Promise.resolve();
  await Promise.resolve();
}

describe("ScreenWakeLock", () => {
  it("reports unsupported when navigator.wakeLock is absent", () => {
    const fake = makeFakeEnv();
    const states: WakeLockState[] = [];
    const wl = new ScreenWakeLock((s) => states.push(s), fake.env);
    wl.acquire();
    assert.deepEqual(states, ["unsupported"]);
    assert.equal(fake.listenerCount("window", "focus"), 0);
    wl.release();
    assert.equal(wl.currentState, "idle");
  });

  it("holds wake lock and automatically re-acquires after unexpected OS release with bounded backoff", async () => {
    const fake = makeFakeEnv();
    const sentinels: ReturnType<typeof makeFakeSentinel>[] = [];
    fake.env.wakeLock = {
      async request() {
        const s = makeFakeSentinel();
        sentinels.push(s);
        return s.sentinel;
      },
    };
    const states: WakeLockState[] = [];
    const wl = new ScreenWakeLock((s) => states.push(s), fake.env);

    wl.acquire();
    await microtasks();
    assert.equal(wl.currentState, "held");
    assert.equal(sentinels.length, 1);
    assert.equal(fake.listenerCount("document", "pointerdown"), 0);

    // Unexpected OS drop (e.g. Android notification shade) re-acquires after 300 ms without flashing blocked.
    sentinels[0].fireOsRelease();
    assert.equal(wl.currentState, "held");
    assert.equal(fake.listenerCount("document", "pointerdown"), 1);
    assert.equal(fake.flushNextTimer(), 300);
    await microtasks();
    assert.equal(sentinels.length, 2);
    assert.equal(wl.currentState, "held");
    assert.equal(fake.listenerCount("document", "pointerdown"), 0);

    // After a stable hold (>=10 s), retry budget resets so isolated drops hours apart still recover at 300 ms.
    fake.advanceClock(15_000);
    sentinels[1].fireOsRelease();
    assert.equal(fake.flushNextTimer(), 300);
    await microtasks();
    assert.equal(sentinels.length, 3);

    // Rapid consecutive drops (<10 s) escalate through the remaining backoff steps and then mark blocked.
    sentinels[2].fireOsRelease();
    assert.equal(fake.flushNextTimer(), 1000);
    await microtasks();
    sentinels[3].fireOsRelease();
    assert.equal(fake.flushNextTimer(), 3000);
    await microtasks();
    sentinels[4].fireOsRelease();
    assert.equal(wl.currentState, "blocked");
    assert.equal(fake.timers.size, 0);

    // Focus or tap recovers immediately.
    fake.fire("window", "focus");
    await microtasks();
    assert.equal(wl.currentState, "held");
    assert.equal(sentinels.length, 6);

    // Release cleans up sentinel, timers, and every listener.
    wl.release();
    assert.equal(sentinels[5].releaseCalls, 1);
    assert.equal(wl.currentState, "idle");
    assert.equal(fake.listenerCount("window", "focus"), 0);
    assert.equal(fake.listenerCount("document", "pointerdown"), 0);
    assert.equal(fake.timers.size, 0);
  });

  it("releases an in-flight sentinel immediately if release() is called before request() resolves", async () => {
    const fake = makeFakeEnv();
    let resolveReq!: (s: WakeLockSentinelLike) => void;
    fake.env.wakeLock = {
      request: () => new Promise<WakeLockSentinelLike>((r) => (resolveReq = r)),
    };
    const wl = new ScreenWakeLock(undefined, fake.env);

    wl.acquire();
    wl.release();
    const s = makeFakeSentinel();
    resolveReq(s.sentinel);
    await microtasks();

    assert.equal(s.releaseCalls, 1);
    assert.equal(wl.currentState, "idle");
    assert.equal(fake.timers.size, 0);
  });

  it("marks blocked when request() rejects and recovers on the next user gesture", async () => {
    const fake = makeFakeEnv();
    let shouldFail = true;
    const s = makeFakeSentinel();
    fake.env.wakeLock = {
      async request() {
        if (shouldFail) throw new Error("NotAllowedError");
        return s.sentinel;
      },
    };
    const wl = new ScreenWakeLock(undefined, fake.env);

    wl.acquire();
    await microtasks();
    assert.equal(wl.currentState, "blocked");
    assert.equal(fake.listenerCount("document", "pointerdown"), 1);

    shouldFail = false;
    fake.fire("document", "pointerdown");
    await microtasks();
    assert.equal(wl.currentState, "held");
    assert.equal(fake.listenerCount("document", "pointerdown"), 0);

    wl.release();
    assert.equal(s.releaseCalls, 1);
  });
});
