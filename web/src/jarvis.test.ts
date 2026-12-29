import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  MAX_CUSTOM_CHIME_BYTES,
  playStandbyTone,
  playWakeChime,
  saveCustomChime,
} from "./jarvischime.ts";
import { VoiceAudioTransport } from "./voiceaudio.ts";
import {
  activeJarvisSettings,
  armJarvisLaunch,
  consumeJarvisLaunch,
  jarvisBannerText,
  jarvisSettingsSearchText,
  jarvisSettingsSummary,
  DEFAULT_JARVIS_SETTINGS,
  nextJarvisModeOnMuteToggle,
  nextJarvisModeOnTeardown,
  resolveRememberedPane,
} from "./jarvisstate.ts";
import type { Tree } from "./types.ts";

function fakeAudioContext() {
  const tones: Array<{ freq: number; type: string; startAt: number; stopAt: number }> = [];
  const ctx = {
    state: "running",
    currentTime: 10.0,
    destination: {},
    createGain() {
      return {
        gain: {
          value: 1,
          setValueAtTime() {},
          linearRampToValueAtTime() {},
          exponentialRampToValueAtTime() {},
        },
        connect() {},
        disconnect() {},
      };
    },
    createOscillator() {
      const rec = { freq: 0, type: "sine", startAt: 0, stopAt: 0 };
      const osc = {
        get type() {
          return rec.type;
        },
        set type(v: string) {
          rec.type = v;
        },
        frequency: {
          setValueAtTime(f: number) {
            rec.freq = f;
          },
        },
        onended: null as null | (() => void),
        connect() {},
        disconnect() {},
        start(t = 0) {
          rec.startAt = t;
          tones.push(rec);
        },
        stop(t = 0) {
          rec.stopAt = t;
        },
      };
      return osc;
    },
  };
  return { ctx: ctx as unknown as AudioContext, tones };
}

describe("jarvisstate helpers", () => {
  it("formats banners for unstarted, muted, standby, and engaged sub-phases", () => {
    assert.equal(jarvisBannerText("unstarted", "listening", "computer"), "Paused · Tap Start listening");
    assert.equal(jarvisBannerText("muted", "listening", "computer"), "Mic muted · Tap to unmute");
    assert.equal(jarvisBannerText("standby", "listening", "computer"), 'Standby · Say "computer"');
    assert.equal(jarvisBannerText("engaged", "hearing", "computer"), "Hearing…");
    assert.equal(jarvisBannerText("engaged", "waiting_agent", "computer"), "Agent working…");
    assert.equal(jarvisBannerText("engaged", "check_in", "computer"), "Anything else?");
    assert.equal(jarvisBannerText("engaged", "speaking", "computer", true), "Speaking · Standby next");
  });

  it("enforces tap-only mute toggle and unconditional lock/hide/leave teardown", () => {
    assert.equal(nextJarvisModeOnMuteToggle("standby"), "mute");
    assert.equal(nextJarvisModeOnMuteToggle("engaged"), "mute");
    assert.equal(nextJarvisModeOnMuteToggle("muted"), "unmute");
    assert.equal(nextJarvisModeOnMuteToggle("unstarted"), "unmute");

    assert.equal(nextJarvisModeOnTeardown("locked"), "unstarted");
    assert.equal(nextJarvisModeOnTeardown("hidden"), "unstarted");
    assert.equal(nextJarvisModeOnTeardown("left"), "unstarted");
  });

  it("fills defaults and summarizes Jarvis settings cleanly", () => {
    assert.deepEqual(activeJarvisSettings(null), DEFAULT_JARVIS_SETTINGS);
    assert.equal(jarvisSettingsSummary(null), 'Wake: "computer" · Check-in 45s');

    const tree = {
      settings: {
        jarvis: {
          wake_phrases: ["jarvis"],
          sleep_phrases: ["done"],
          checkin_secs: 0,
          chatter_cap_secs: 180,
          start: null,
        },
      },
    } as unknown as Tree;
    assert.equal(jarvisSettingsSummary(tree), 'Wake: "jarvis" · No check-in');
    assert.match(jarvisSettingsSearchText(tree), /jarvis/);
    assert.match(jarvisSettingsSearchText(tree), /Star Trek/);
  });

  it("defers remembered-pane resolution while tree is null and restores once the snapshot arrives", () => {
    assert.deepEqual(resolveRememberedPane(null, null), { status: "none" });
    assert.deepEqual(resolveRememberedPane(null, "default:%7"), { status: "defer", paneKey: "default:%7" });

    const tree = {
      servers: [
        {
          sessions: [
            {
              name: "cooking",
              archived: false,
              windows: [
                {
                  panes: [{ key: "default:%7", agent: { name: "pi", state: "idle", preview: "Sourdough" } }],
                },
              ],
            },
            {
              name: "old-archived",
              archived: true,
              windows: [
                {
                  panes: [{ key: "default:%9", agent: { name: "pi", state: "idle" } }],
                },
              ],
            },
          ],
        },
      ],
    } as unknown as Tree;

    const found = resolveRememberedPane(tree, "default:%7");
    assert.equal(found.status, "found");
    if (found.status === "found") {
      assert.equal(found.target.session.name, "cooking");
      assert.equal(found.target.pane.key, "default:%7");
    }
    assert.deepEqual(resolveRememberedPane(tree, "default:%9"), { status: "gone" });
    assert.deepEqual(resolveRememberedPane(tree, "default:%99"), { status: "gone" });
  });

  it("arms and consumes one-shot Jarvis launch handoff with TTL expiry", () => {
    armJarvisLaunch("default:%5", true, 1_000);
    assert.deepEqual(consumeJarvisLaunch(2_000), { pane: "default:%5", autoStart: true, at: 1_000 });
    assert.equal(consumeJarvisLaunch(2_001), null);

    armJarvisLaunch("default:%6", true, 1_000);
    assert.equal(consumeJarvisLaunch(15_000), null);
  });
});

describe("jarvischime Web Audio synthesis & limits", () => {
  it("plays Star Trek two-note chirp straight to destination without mic gating", async () => {
    const { ctx, tones } = fakeAudioContext();
    await playWakeChime(ctx, "star_trek");
    // Two fundamental notes (D6 ~1174.66 Hz, A6 1760 Hz) plus triangle overtones.
    const fundamentals = tones.filter((t) => t.type === "sine").map((t) => Math.round(t.freq));
    assert.deepEqual(fundamentals, [1175, 1760]);
    assert.ok(tones.every((t) => t.stopAt > t.startAt));
  });

  it("plays soft_bell, two_tone, silent off, and descending standby tone", async () => {
    const offCtx = fakeAudioContext();
    await playWakeChime(offCtx.ctx, "off");
    assert.equal(offCtx.tones.length, 0);

    const bell = fakeAudioContext();
    await playWakeChime(bell.ctx, "soft_bell");
    assert.equal(bell.tones.length, 1);
    assert.equal(Math.round(bell.tones[0].freq), 880);

    const standby = fakeAudioContext();
    playStandbyTone(standby.ctx, true);
    const freqs = standby.tones.filter((t) => t.type === "sine").map((t) => Math.round(t.freq));
    assert.deepEqual(freqs, [880, 587]);
  });

  it("rejects custom audio clips larger than 256 KiB before decoding", async () => {
    const big = new File([new Uint8Array(MAX_CUSTOM_CHIME_BYTES + 1)], "huge.wav", { type: "audio/wav" });
    await assert.rejects(() => saveCustomChime(big), /256 KiB/);
  });

  it("VoiceAudioTransport.stop() cancels a pending getUserMedia start without leaking mic tracks", async () => {
    let resolveGum!: (stream: MediaStream) => void;
    let trackStopped = false;
    let ctxClosed = false;

    const fakeCtx = {
      state: "running",
      sampleRate: 48000,
      currentTime: 0,
      destination: {},
      async resume() {},
      async close() {
        ctxClosed = true;
      },
      createMediaStreamSource() {
        throw new Error("should not attach stream after stop()");
      },
    };

    const origWindow = globalThis.window;
    const origNav = globalThis.navigator;
    Object.defineProperty(globalThis, "window", {
      configurable: true,
      value: {
        AudioContext: function FakeCtor() {
          return fakeCtx;
        },
      },
    });
    Object.defineProperty(globalThis, "navigator", {
      configurable: true,
      value: {
        userAgent: "TestDesktop",
        mediaDevices: {
          getUserMedia: () =>
            new Promise<MediaStream>((resolve) => {
              resolveGum = resolve;
            }),
        },
      },
    });

    try {
      const transport = new VoiceAudioTransport("earpiece");
      const startPromise = transport.start(() => {});
      // Lock / hide / mute arrives while getUserMedia is still awaiting.
      transport.stop();
      resolveGum({
        getTracks: () => [
          {
            stop() {
              trackStopped = true;
            },
          } as unknown as MediaStreamTrack,
        ],
      } as unknown as MediaStream);
      await startPromise;
      assert.equal(trackStopped, true);
      assert.equal(ctxClosed, true);
      assert.equal(transport.audioContext, null);
    } finally {
      Object.defineProperty(globalThis, "window", { configurable: true, value: origWindow });
      Object.defineProperty(globalThis, "navigator", { configurable: true, value: origNav });
    }
  });

  it("VoiceAudioTransport.start() stops captured mic tracks if resumeAudioContext fails after getUserMedia", async () => {
    let trackStopped = false;
    let ctxClosed = false;
    let resumeCalls = 0;

    const fakeCtx = {
      state: "suspended",
      sampleRate: 48000,
      currentTime: 0,
      destination: {},
      async resume() {
        resumeCalls += 1;
        if (resumeCalls === 1) {
          // Pre-capture resume succeeds; then browser suspends again before post-capture resume.
          return;
        }
        throw new Error("AudioContext resume blocked");
      },
      async close() {
        ctxClosed = true;
      },
      createMediaStreamSource() {
        throw new Error("should not attach stream after failed resume");
      },
    };

    const origWindow = globalThis.window;
    const origNav = globalThis.navigator;
    Object.defineProperty(globalThis, "window", {
      configurable: true,
      value: {
        AudioContext: function FakeCtor() {
          return fakeCtx;
        },
      },
    });
    Object.defineProperty(globalThis, "navigator", {
      configurable: true,
      value: {
        userAgent: "TestDesktop",
        mediaDevices: {
          getUserMedia: async () =>
            ({
              getTracks: () => [
                {
                  stop() {
                    trackStopped = true;
                  },
                } as unknown as MediaStreamTrack,
              ],
            }) as unknown as MediaStream,
        },
      },
    });

    try {
      const transport = new VoiceAudioTransport("earpiece");
      await assert.rejects(() => transport.start(() => {}), /AudioContext resume blocked/);
      assert.equal(trackStopped, true);
      assert.equal(ctxClosed, true);
      assert.equal(transport.audioContext, null);
    } finally {
      Object.defineProperty(globalThis, "window", { configurable: true, value: origWindow });
      Object.defineProperty(globalThis, "navigator", { configurable: true, value: origNav });
    }
  });
});
