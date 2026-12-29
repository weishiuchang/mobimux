import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  AudioFocusHolder,
  cancelJarvisReleaseNotification,
  JARVIS_RELEASE_NOTIFY_DISMISS_MS,
  JARVIS_RELEASE_NOTIFY_TAG,
  JARVIS_RELEASE_NOTIFY_TITLE,
  jarvisReleaseNotifyBody,
  jarvisReleaseNotifyEnabled,
  notifyJarvisAudioReleased,
  setJarvisReleaseNotifyEnabled,
  type AudioElementLike,
  type ReleaseNotificationLike,
  type ServiceWorkerRegistrationLike,
} from "./audiofocus.ts";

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

function makeFakeTimers() {
  let nextId = 1;
  const scheduled = new Map<number, { fn: () => void; ms: number }>();
  const cleared: number[] = [];
  return {
    scheduled,
    cleared,
    setTimer(fn: () => void, ms: number) {
      const id = nextId++;
      scheduled.set(id, { fn, ms });
      return id as unknown as ReturnType<typeof setTimeout>;
    },
    clearTimer(id: ReturnType<typeof setTimeout>) {
      const num = id as unknown as number;
      cleared.push(num);
      scheduled.delete(num);
    },
    fireAll() {
      for (const [id, entry] of [...scheduled]) {
        scheduled.delete(id);
        entry.fn();
      }
    },
  };
}

describe("Jarvis audio-release notification", () => {
  it("persists the per-device opt-in preference cleanly", () => {
    const store = new Map<string, string>();
    const prev = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
    Object.defineProperty(globalThis, "localStorage", {
      configurable: true,
      value: {
        getItem: (k: string) => store.get(k) ?? null,
        setItem: (k: string, v: string) => store.set(k, v),
        removeItem: (k: string) => store.delete(k),
      },
    });
    try {
      assert.equal(jarvisReleaseNotifyEnabled(), false);
      setJarvisReleaseNotifyEnabled(true);
      assert.equal(jarvisReleaseNotifyEnabled(), true);
      setJarvisReleaseNotifyEnabled(false);
      assert.equal(jarvisReleaseNotifyEnabled(), false);
    } finally {
      if (prev) Object.defineProperty(globalThis, "localStorage", prev);
      else Reflect.deleteProperty(globalThis, "localStorage");
    }
  });

  it("is a no-op when disabled or when notification permission is not granted", async () => {
    let shown = 0;
    const reg: ServiceWorkerRegistrationLike = {
      active: {},
      async showNotification() {
        shown++;
      },
    };
    assert.equal(
      await notifyJarvisAudioReleased("muted", {
        enabled: () => false,
        permission: () => "granted",
        getRegistration: async () => reg,
      }),
      false,
    );
    assert.equal(
      await notifyJarvisAudioReleased("ended", {
        enabled: () => true,
        permission: () => "denied",
        getRegistration: async () => reg,
      }),
      false,
    );
    assert.equal(shown, 0);
  });

  it("posts a silent tagged ServiceWorker notification and auto-closes it after dismissMs", async () => {
    const shown: Array<{ title: string; options?: NotificationOptions }> = [];
    let closed = 0;
    const openNotifs: ReleaseNotificationLike[] = [
      {
        close() {
          closed++;
        },
      },
    ];
    let queriedTag: string | undefined;
    const reg: ServiceWorkerRegistrationLike = {
      active: {},
      async showNotification(title, options) {
        shown.push({ title, options });
      },
      async getNotifications(filter) {
        queriedTag = filter?.tag;
        return openNotifs;
      },
    };
    const timers = makeFakeTimers();

    const ok = await notifyJarvisAudioReleased("muted", {
      enabled: () => true,
      permission: () => "granted",
      getRegistration: async () => reg,
      setTimer: timers.setTimer,
      clearTimer: timers.clearTimer,
    });

    assert.equal(ok, true);
    assert.equal(shown.length, 1);
    assert.equal(shown[0]?.title, JARVIS_RELEASE_NOTIFY_TITLE);
    assert.equal(shown[0]?.options?.body, jarvisReleaseNotifyBody("muted"));
    assert.equal(shown[0]?.options?.tag, JARVIS_RELEASE_NOTIFY_TAG);
    assert.equal(shown[0]?.options?.silent, true);
    assert.equal(timers.scheduled.size, 1);
    assert.equal([...timers.scheduled.values()][0]?.ms, JARVIS_RELEASE_NOTIFY_DISMISS_MS);

    timers.fireAll();
    await new Promise((r) => setImmediate(r));
    assert.equal(queriedTag, JARVIS_RELEASE_NOTIFY_TAG);
    assert.equal(closed, 1);
  });

  it("cancels an in-flight notification cleanly when Jarvis resumes before showNotification settles", async () => {
    let resolveShow!: () => void;
    const showPending = new Promise<void>((resolve) => {
      resolveShow = resolve;
    });
    let closed = 0;
    const reg: ServiceWorkerRegistrationLike = {
      active: {},
      showNotification: () => showPending,
      async getNotifications() {
        return [{ close: () => closed++ }];
      },
    };
    const timers = makeFakeTimers();

    const pending = notifyJarvisAudioReleased("ended", {
      enabled: () => true,
      permission: () => "granted",
      getRegistration: async () => reg,
      setTimer: timers.setTimer,
      clearTimer: timers.clearTimer,
    });
    await new Promise((r) => setImmediate(r));

    cancelJarvisReleaseNotification({ getRegistration: async () => reg });
    resolveShow();
    assert.equal(await pending, false);
    assert.equal(timers.scheduled.size, 0);
    assert.ok(closed >= 1);
  });

  it("falls back to window Notification when no active service worker is available", async () => {
    let closed = 0;
    const created: Array<{ title: string; body?: string }> = [];
    const timers = makeFakeTimers();

    const ok = await notifyJarvisAudioReleased("ended", {
      enabled: () => true,
      permission: () => "granted",
      getRegistration: async () => null,
      createNotification(title, options) {
        created.push({ title, body: options.body });
        return {
          close() {
            closed++;
          },
        };
      },
      dismissMs: 1500,
      setTimer: timers.setTimer,
      clearTimer: timers.clearTimer,
    });

    assert.equal(ok, true);
    assert.deepEqual(created, [{ title: JARVIS_RELEASE_NOTIFY_TITLE, body: "Jarvis ended" }]);
    assert.equal(closed, 0);
    timers.fireAll();
    assert.equal(closed, 1);
  });

  it("never lets a stale async cleanup close a newer release notification", async () => {
    let resolveFirstGet!: (list: ReleaseNotificationLike[]) => void;
    const firstGetPending = new Promise<ReleaseNotificationLike[]>((resolve) => {
      resolveFirstGet = resolve;
    });
    let getCalls = 0;
    let firstClosed = 0;
    let secondClosed = 0;
    let shownCount = 0;

    const reg: ServiceWorkerRegistrationLike = {
      active: {},
      async showNotification() {
        shownCount++;
      },
      getNotifications() {
        getCalls++;
        if (getCalls === 1) return firstGetPending;
        return Promise.resolve([{ close: () => secondClosed++ }]);
      },
    };
    const timers = makeFakeTimers();
    const env = {
      enabled: () => true,
      permission: () => "granted" as const,
      getRegistration: async () => reg,
      setTimer: timers.setTimer,
      clearTimer: timers.clearTimer,
    };

    assert.equal(await notifyJarvisAudioReleased("muted", env), true);
    // Start #1's auto-close timer so its getNotifications() is in flight.
    timers.fireAll();
    assert.equal(getCalls, 1);

    // Before #1's getNotifications() resolves, a second notification is shown.
    assert.equal(await notifyJarvisAudioReleased("ended", env), true);
    assert.equal(shownCount, 2);

    // Now #1's stale getNotifications() resolves; it must NOT close #2.
    resolveFirstGet([{ close: () => firstClosed++ }]);
    await new Promise((r) => setImmediate(r));
    assert.equal(firstClosed, 0);

    // Letting #2's own timer fire closes #2 cleanly.
    timers.fireAll();
    await new Promise((r) => setImmediate(r));
    assert.equal(secondClosed, 1);
  });

  it("waits for ready when a service worker registration is still installing", async () => {
    let shown = 0;
    let readyWaits = 0;
    const installingReg: ServiceWorkerRegistrationLike = { active: null };
    const activeReg: ServiceWorkerRegistrationLike = {
      active: {},
      async showNotification() {
        shown++;
      },
      async getNotifications() {
        return [];
      },
    };
    const timers = makeFakeTimers();

    const ok = await notifyJarvisAudioReleased("muted", {
      enabled: () => true,
      permission: () => "granted",
      getRegistration: async () => installingReg,
      waitForReadyRegistration: async () => {
        readyWaits++;
        return activeReg;
      },
      setTimer: timers.setTimer,
      clearTimer: timers.clearTimer,
    });

    assert.equal(ok, true);
    assert.equal(readyWaits, 1);
    assert.equal(shown, 1);
    timers.fireAll();
  });

  it("skips ServiceWorker lookup on cancel when disabled with no active release notification", async () => {
    let lookups = 0;
    cancelJarvisReleaseNotification({
      enabled: () => false,
      getRegistration: async () => {
        lookups++;
        return null;
      },
    });
    await new Promise((r) => setImmediate(r));
    assert.equal(lookups, 0);
  });
});
