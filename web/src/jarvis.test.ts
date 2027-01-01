import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  MAX_CUSTOM_CHIME_BYTES,
  HEARD_PIP_DELAY_MS,
  HeardPip,
  playHeardPip,
  playStandbyTone,
  playWakeChime,
  saveCustomChime,
  setSleepSoundEnabled,
  setWakeSoundPreset,
} from "./jarvischime.ts";
import { VoiceAudioTransport } from "./voiceaudio.ts";
import {
  activeJarvisSettings,
  clampOrbPos,
  DEFAULT_JARVIS_SETTINGS,
  defaultOrbPos,
  findLiveAgentPane,
  jarvisMarked,
  jarvisOnOpen,
  jarvisOpenLabels,
  formatWakeButtonLabel,
  isViewingPane,
  jarvisBannerText,
  jarvisHidePauseTarget,
  jarvisRowSummary,
  jarvisSettingsSearchItems,
  nextJarvisModeOnMuteToggle,
  nextJarvisModeOnTeardown,
  switchSessionPromptLabel,
  wantedAudioMode,
} from "./jarvisstate.ts";
import type { Tree } from "./types.ts";

function fakeAudioContext() {
  const tones: Array<{ freq: number; type: string; startAt: number; stopAt: number }> = [];
  const ctx = {
    state: "running",
    currentTime: 10.0,
    baseLatency: 0.05,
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
  it("formats banners for paused, muted, standby, and engaged sub-phases", () => {
    assert.equal(jarvisBannerText("paused", "listening", "computer"), "Paused · Tap Resume");
    assert.equal(jarvisBannerText("muted", "listening", "computer"), "Mic muted · Tap to unmute");
    assert.equal(jarvisBannerText("standby", "listening", "computer"), 'Standby · Say "computer"');
    assert.equal(jarvisBannerText("engaged", "hearing", "computer"), "Hearing…");
    assert.equal(jarvisBannerText("engaged", "waiting_agent", "computer"), "Agent working…");
    assert.equal(jarvisBannerText("engaged", "check_in", "computer"), "Anything else?");
    assert.equal(jarvisBannerText("engaged", "speaking", "computer", true), "Speaking · Standby next");
  });

  it("formats dynamic wake-button labels from the configured activation word", () => {
    assert.equal(formatWakeButtonLabel("computer"), "Computer");
    assert.equal(formatWakeButtonLabel("jarvis"), "Jarvis");
    assert.equal(formatWakeButtonLabel("Hey Jarvis"), "Hey Jarvis");
    assert.equal(formatWakeButtonLabel("   "), "Computer");
    assert.equal(switchSessionPromptLabel("cooking"), "Switch to cooking?");
    assert.equal(switchSessionPromptLabel("  api-docs  "), "Switch to api-docs?");
    assert.equal(switchSessionPromptLabel(""), "Switch to this session?");
  });

  it("enforces tap-only mute toggle and unconditional lock/hide teardown", () => {
    assert.equal(nextJarvisModeOnMuteToggle("standby"), "mute");
    assert.equal(nextJarvisModeOnMuteToggle("engaged"), "mute");
    assert.equal(nextJarvisModeOnMuteToggle("muted"), "unmute");
    assert.equal(nextJarvisModeOnMuteToggle("paused"), "unmute");

    assert.equal(nextJarvisModeOnTeardown(), "paused");
  });

  it("restores the previous listening mode only after a listening session was hidden", () => {
    assert.deepEqual(jarvisHidePauseTarget(true, false, "standby", false, false), {
      shouldAutoResume: true,
      resumeEngaged: false,
    });
    assert.deepEqual(jarvisHidePauseTarget(true, false, "engaged", false, false), {
      shouldAutoResume: true,
      resumeEngaged: true,
    });
    assert.deepEqual(jarvisHidePauseTarget(true, false, "standby", true, false), {
      shouldAutoResume: true,
      resumeEngaged: false,
    });
    assert.deepEqual(jarvisHidePauseTarget(true, false, "standby", true, true), {
      shouldAutoResume: true,
      resumeEngaged: true,
    });
    assert.deepEqual(jarvisHidePauseTarget(true, false, "paused", true, true), {
      shouldAutoResume: true,
      resumeEngaged: true,
    });
    assert.deepEqual(jarvisHidePauseTarget(true, false, "paused", true, false), {
      shouldAutoResume: true,
      resumeEngaged: false,
    });
    // Offline-paused or deferred-reconnect sessions preserve auto-resume across subsequent hides.
    assert.deepEqual(jarvisHidePauseTarget(true, false, "paused", false, true, true), {
      shouldAutoResume: true,
      resumeEngaged: true,
    });
    assert.deepEqual(jarvisHidePauseTarget(true, false, "paused", false, false, true), {
      shouldAutoResume: true,
      resumeEngaged: false,
    });
    assert.deepEqual(jarvisHidePauseTarget(true, false, "muted", false, true, true), {
      shouldAutoResume: false,
      resumeEngaged: false,
    });
    for (const mode of ["muted", "paused"] as const) {
      assert.deepEqual(jarvisHidePauseTarget(true, false, mode, false, true), {
        shouldAutoResume: false,
        resumeEngaged: false,
      });
    }
    assert.deepEqual(jarvisHidePauseTarget(true, true, "engaged", false, true), {
      shouldAutoResume: false,
      resumeEngaged: false,
    });
    assert.deepEqual(jarvisHidePauseTarget(false, false, "engaged", false, true), {
      shouldAutoResume: false,
      resumeEngaged: false,
    });
  });

  it("fills defaults and summarizes merged Settings -> Jarvis row for configured and browser-only setups", () => {
    assert.deepEqual(activeJarvisSettings(null), DEFAULT_JARVIS_SETTINGS);
    assert.equal(DEFAULT_JARVIS_SETTINGS.speaker_gate_enabled, true);
    assert.equal(DEFAULT_JARVIS_SETTINGS.speaker_gate_threshold, 60);
    assert.equal(jarvisRowSummary(null, true, 1.1), "Read aloud · 1.1×");
    assert.equal(jarvisRowSummary(null, false, 1.0), "Not available in this browser");

    const tree = {
      voice: { kind: "local", ready: true, voices: ["eponine", "alba"], default_voice: "eponine" },
      settings: {
        voice: "alba",
        jarvis: {
          wake_phrases: ["jarvis"],
          sleep_phrases: ["done"],
          checkin_secs: 0,
          chatter_cap_secs: 180,
          start: null,
        },
      },
    } as unknown as Tree;
    assert.equal(jarvisRowSummary(tree, true, 1.0), 'Local · Alba · Wake: "jarvis"');
    const defaults = activeJarvisSettings(tree);
    assert.equal(defaults.speaker_gate_enabled, true);
    assert.equal(defaults.speaker_gate_threshold, 60);
    const customGate = activeJarvisSettings({
      ...tree,
      settings: {
        ...tree.settings,
        jarvis: { ...defaults, speaker_gate_enabled: false, speaker_gate_threshold: 30 },
      },
    });
    assert.equal(customGate.speaker_gate_enabled, false);
    assert.equal(customGate.speaker_gate_threshold, 30);

    const items = jarvisSettingsSearchItems(tree, 1.0);
    const allText = items.map((i) => i.text).join(" ");
    assert.match(allText, /jarvis/);
    assert.match(allText, /Star Trek/);
    assert.match(allText, /connections alarms timers/);
    assert.match(allText, /read aloud/i);
    assert.ok(items.some((i) => i.label === "Voice recognition"));
    for (const term of ["voiceprint", "speaker verification", "record sample", "test my voice", "MCP gate", "confidence threshold 60"]) {
      assert.ok(allText.includes(term), `missing search term: ${term}`);
    }

    tree.voice!.speaker = {
      ready: true,
      model: "speaker-v2",
      enrolled: true,
      model_mismatch: false,
      corrupt: true,
      samples: [],
      learned: 0,
    };
    assert.equal(jarvisRowSummary(tree, true, 1.0), 'Local · Alba · Voiceprint corrupt · Wake: "jarvis"');
    tree.voice!.speaker = { ...tree.voice!.speaker!, corrupt: false, model_mismatch: true };
    assert.equal(jarvisRowSummary(tree, true, 1.0), 'Local · Alba · Voice model mismatch · Wake: "jarvis"');

    const offlineTree = {
      voice: { kind: "local", ready: false, voices: [], default_voice: "eponine" },
      settings: { voice: "eponine" },
    } as unknown as Tree;
    assert.equal(jarvisRowSummary(offlineTree, true, 1.0), 'Local · Offline · Wake: "computer"');
  });

  it("computes centered above-composer default orb position and clamps dragged coordinates", () => {
    // Viewport 400x800, 68px orb, composer starts at y=730 -> centered x=166, y=730-68-16=646.
    assert.deepEqual(defaultOrbPos(400, 800, 68, 730), { x: 166, y: 646 });
    // Without a composer, falls back to lower-center above safe area.
    assert.deepEqual(defaultOrbPos(400, 800, 68, null, 0, 20), { x: 166, y: 624 });
    // Dragging past viewport edges clamps inside margins.
    assert.deepEqual(clampOrbPos({ x: -50, y: -10 }, 400, 800, 68, 24, 16), { x: 12, y: 36 });
    assert.deepEqual(clampOrbPos({ x: 999, y: 999 }, 400, 800, 68, 24, 16), { x: 320, y: 704 });
  });

  it("marks only the sessions whose chat attaches Jarvis", () => {
    const tree = { label_jarvis: ["cooking"], voice: {} } as unknown as Tree;
    const marked = (over: object, t = tree) =>
      jarvisMarked(t, { labels: ["cooking"], jarvis_open: null, ...over } as unknown as Parameters<typeof jarvisMarked>[1]);
    assert.equal(marked({}), true);
    assert.equal(marked({ labels: [], jarvis_open: true }), true);
    assert.equal(marked({ jarvis_open: false }), false);
    for (const over of [{ aside: true }, { archived: true }, { reviewer: { run: "1", name: "r" } }]) assert.equal(marked(over), false);
    assert.equal(marked({}, { label_jarvis: ["cooking"] } as unknown as Tree), false);
  });

  it("attaches on open by the session's own choice, else by any of its labels", () => {
    const tree = { label_jarvis: ["cooking"] } as unknown as Tree;
    const session = (labels: string[], jarvis_open: boolean | null) =>
      ({ labels, jarvis_open }) as unknown as Parameters<typeof jarvisOnOpen>[1];
    assert.equal(jarvisOnOpen(tree, session([], null)), false);
    assert.equal(jarvisOnOpen(tree, session(["work"], null)), false);
    assert.equal(jarvisOnOpen(tree, session(["cooking", "work"], null)), true);
    assert.equal(jarvisOnOpen(tree, session(["cooking"], false)), false);
    assert.equal(jarvisOnOpen(tree, session(["work"], true)), true);
    assert.deepEqual(jarvisOpenLabels(tree, session(["cooking", "work"], false)), ["cooking"]);
  });

  it("detects when the current hash route is viewing the attached pane and finds live agent targets", () => {
    assert.equal(isViewingPane("#/chat/default%3A%257", "default:%7"), true);
    assert.equal(isViewingPane("#/chat/default%3A%257/sub1", "default:%7"), false);
    assert.equal(isViewingPane("#/chat/default%3A%258", "default:%7"), false);
    assert.equal(isViewingPane("#/", "default:%7"), false);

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
            {
              name: "aside-thread",
              archived: false,
              aside: { parent: "default:%7", question: "why" },
              windows: [
                {
                  panes: [{ key: "default:%10", agent: { name: "pi", state: "idle" } }],
                },
              ],
            },
          ],
        },
      ],
    } as unknown as Tree;

    const found = findLiveAgentPane(tree, "default:%7");
    assert.ok(found);
    assert.equal(found.session.name, "cooking");
    assert.equal(findLiveAgentPane(tree, "default:%9"), null);
    assert.equal(findLiveAgentPane(tree, "default:%10"), null);
    assert.equal(findLiveAgentPane(tree, "default:%99"), null);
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
    // Ahead of a block already being rendered (50 ms here), or the fade-in is skipped and it clicks.
    assert.ok(tones.every((t) => t.startAt > ctx.currentTime + ctx.baseLatency));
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

  it("plays a subtle single heard pip and follows the existing wake/sleep sound toggles", () => {
    const store = new Map<string, string>();
    const origStorage = globalThis.localStorage;
    Object.defineProperty(globalThis, "localStorage", {
      configurable: true,
      value: {
        getItem: (k: string) => store.get(k) ?? null,
        setItem: (k: string, v: string) => store.set(k, v),
        removeItem: (k: string) => store.delete(k),
      },
    });
    try {
      // Enabled by default (wake=star_trek, sleep tones=on).
      const onCtx = fakeAudioContext();
      playHeardPip(onCtx.ctx);
      assert.deepEqual(
        onCtx.tones.filter((t) => t.type === "sine").map((t) => Math.round(t.freq)),
        [740],
      );

      // Silenced when Wake sound is set to Off.
      setWakeSoundPreset("off");
      const wakeOffCtx = fakeAudioContext();
      playHeardPip(wakeOffCtx.ctx);
      assert.equal(wakeOffCtx.tones.length, 0);

      // Silenced when subtle tones checkbox is turned off.
      setWakeSoundPreset("star_trek");
      setSleepSoundEnabled(false);
      const sleepOffCtx = fakeAudioContext();
      playHeardPip(sleepOffCtx.ctx);
      assert.equal(sleepOffCtx.tones.length, 0);
    } finally {
      Object.defineProperty(globalThis, "localStorage", { configurable: true, value: origStorage });
    }
  });

  it("puts Android in a call only while Jarvis is talked with, when automatic", () => {
    const now = { engaged: false, answering: false, playing: false, current: "media" } as const;
    assert.equal(wantedAudioMode("media", { ...now, engaged: true, answering: true }), "media");
    assert.equal(wantedAudioMode("call", now), "call");
    assert.equal(wantedAudioMode("auto", now), "media");
    assert.equal(wantedAudioMode("auto", { ...now, engaged: true }), "media", "the request is still being said");
    assert.equal(wantedAudioMode("auto", { ...now, engaged: true, answering: true }), "call");
    assert.equal(wantedAudioMode("auto", { ...now, playing: true, current: "call" }), "call", "his last words");
    assert.equal(wantedAudioMode("auto", { ...now, current: "call" }), "media");
  });

  it("waits before the heard pip, and drops it when the reply starts or another turn begins", (t) => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    const pip = new HeardPip();
    const played: string[] = [];
    // A quick reply: no pip.
    pip.wait(() => played.push("quick"));
    t.mock.timers.tick(HEARD_PIP_DELAY_MS - 1);
    pip.cancel();
    t.mock.timers.tick(HEARD_PIP_DELAY_MS);
    assert.equal(played.length, 0);
    // A newer turn starts the wait over, and a slow reply gets one pip.
    pip.wait(() => played.push("replaced"));
    t.mock.timers.tick(HEARD_PIP_DELAY_MS - 1);
    pip.wait(() => played.push("slow"));
    t.mock.timers.tick(HEARD_PIP_DELAY_MS - 1);
    assert.equal(played.length, 0);
    t.mock.timers.tick(HEARD_PIP_DELAY_MS * 3);
    assert.deepEqual(played, ["slow"]);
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
      async suspend() {},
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
      const transport = new VoiceAudioTransport("call");
      const startPromise = transport.start(() => {});
      await new Promise((r) => setTimeout(r));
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

  it("VoiceAudioTransport.start() starts the output only once the mic is open, and stops the mic if it cannot", async () => {
    let trackStopped = false;
    let ctxClosed = false;
    const order: string[] = [];

    const fakeCtx = {
      state: "running",
      sampleRate: 48000,
      currentTime: 0,
      destination: {},
      async suspend() {
        order.push("suspend");
        this.state = "suspended";
      },
      async resume() {
        order.push("resume");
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
          getUserMedia: async () => {
            order.push("mic");
            return {
              getTracks: () => [
                {
                  stop() {
                    trackStopped = true;
                  },
                } as unknown as MediaStreamTrack,
              ],
            } as unknown as MediaStream;
          },
        },
      },
    });

    try {
      const transport = new VoiceAudioTransport("call");
      await assert.rejects(() => transport.start(() => {}), /AudioContext resume blocked/);
      assert.deepEqual(order, ["suspend", "mic", "resume"]);
      assert.equal(trackStopped, true);
      assert.equal(ctxClosed, true);
      assert.equal(transport.audioContext, null);
    } finally {
      Object.defineProperty(globalThis, "window", { configurable: true, value: origWindow });
      Object.defineProperty(globalThis, "navigator", { configurable: true, value: origNav });
    }
  });
});
