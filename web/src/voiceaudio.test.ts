import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  applyAudioOutput,
  audioConstraintsForRoute,
  base64ToInt16,
  bytesToBase64,
  canSchedulePlayback,
  downsampleTo16kPcm16,
  isAndroidDevice,
  listAudioOutputs,
  MicAutoGain,
  setVoiceAudioRoute,
  setVoiceOutputDeviceId,
  isHeardOverPlayback,
  mutedUntilAfterCut,
  softLimitSample,
  voiceAudioRoute,
  voiceOutputDeviceId,
  VoiceReadPlayer,
  VoiceClipRecorder,
} from "./voiceaudio.ts";

describe("voiceaudio PCM helpers", () => {
  it("downsamples 48 kHz float32 audio cleanly to 16 kHz int16", () => {
    const input = new Float32Array(480); // 10 ms at 48 kHz -> 160 samples at 16 kHz
    input.fill(0.5);
    const out = downsampleTo16kPcm16(input, 48000);
    assert.equal(out.length, 160);
    assert.ok(out[0] >= 16380 && out[0] <= 16385);
  });

  it("clamps out-of-range samples and round-trips base64 int16 little-endian", () => {
    const clipped = downsampleTo16kPcm16(new Float32Array([-2.0, 0, 2.0]), 16000);
    assert.deepEqual([...clipped], [-32768, 0, 32767]);

    const raw = new Uint8Array(6);
    const view = new DataView(raw.buffer);
    view.setInt16(0, -32768, true);
    view.setInt16(2, 1234, true);
    view.setInt16(4, 32767, true);
    const decoded = base64ToInt16(bytesToBase64(raw));
    assert.deepEqual([...decoded], [-32768, 1234, 32767]);
  });

  it("enforces playback-ahead budget on oversized chunks and cumulative backlog", () => {
    // Normal 0.25 s chunk at 24 kHz (12,000 bytes -> 16,000 base64 chars) fits:
    assert.equal(canSchedulePlayback(0, 1.0, 1.0, 16000, 24000), true);
    // Rejects invalid sample rates and oversized encoded chunks before decoding:
    assert.equal(canSchedulePlayback(0, 1.0, 1.0, 16000, 0), false);
    assert.equal(canSchedulePlayback(0, 1.0, 1.0, 300 * 1024, 24000), false);
    // Rejects cumulative backlog exceeding 12 s ahead including the incoming chunk's duration:
    assert.equal(canSchedulePlayback(5, 1.0, 12.9, 16000, 24000), false);
    // Rejects active-source count cap:
    assert.equal(canSchedulePlayback(80, 1.0, 1.0, 16000, 24000), false);
  });

  it("detects Android user agents and tells when Jarvis may be heard back", () => {
    assert.equal(
      isAndroidDevice({ userAgent: "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 Chrome/159.0.0.0 Mobile Safari/537.36" }),
      true,
    );
    assert.equal(
      isAndroidDevice({ userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 Chrome/159.0.0.0 Safari/537.36" }),
      false,
    );

    // A tablet's Chrome calls itself desktop Linux; the contact picker, on Android only, tells it apart.
    const desktopLinux = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36";
    assert.equal(isAndroidDevice({ userAgent: desktopLinux }), false);
    assert.equal(isAndroidDevice({ userAgent: desktopLinux, contacts: {} }), true);

    // Full-duplex AEC platforms never hear him back:
    assert.equal(isHeardOverPlayback(false, 2, 1.0, 3.0), false);
    // Half-duplex Android normal sound does while buffers play and through the acoustic tail:
    assert.equal(isHeardOverPlayback(true, 1, 1.0, 0.5), true);
    assert.equal(isHeardOverPlayback(true, 0, 2.0, 2.35), true);
    assert.equal(isHeardOverPlayback(true, 0, 2.4, 2.35), false);
    // Cut short, he is heard for the same tail, however much was still queued; a reply that had
    // ended by itself keeps the end it had.
    assert.equal(mutedUntilAfterCut(true, 10, 25), 10.2);
    assert.equal(mutedUntilAfterCut(false, 10, 10.1), 10.1);
    assert.equal(mutedUntilAfterCut(false, 10, 4), 4);

    // Route selection switches Android between normal sound (half-duplex) and a call (AEC):
    const spk = audioConstraintsForRoute(true, "media");
    assert.equal(spk.halfDuplex, true);
    assert.equal(spk.constraints.echoCancellation, false);
    assert.equal(spk.constraints.noiseSuppression, false);
    assert.equal(spk.constraints.autoGainControl, false);
    assert.equal(spk.constraints.voiceIsolation, false);
    const ear = audioConstraintsForRoute(true, "call");
    assert.equal(ear.halfDuplex, false);
    assert.equal(ear.constraints.echoCancellation, true);
    assert.equal(ear.constraints.noiseSuppression, false);
    assert.equal(ear.constraints.autoGainControl, true);
    assert.equal(ear.constraints.voiceIsolation, false);
    // Desktop always uses full-duplex hardware AEC (with browser noiseSuppression off):
    for (const route of ["media", "call"] as const) {
      const desk = audioConstraintsForRoute(false, route);
      assert.equal(desk.halfDuplex, false);
      assert.equal(desk.constraints.echoCancellation, true);
      assert.equal(desk.constraints.noiseSuppression, false);
      assert.equal(desk.constraints.autoGainControl, true);
      assert.equal(desk.constraints.voiceIsolation, false);
    }
  });

  it("boosts -56 dBFS whispers without pumping steady room noise or clipping loud speech", () => {
    const whisperRms = 10 ** (-56 / 20);
    const whisper = new Float32Array(512);
    for (let i = 0; i < whisper.length; i++) {
      whisper[i] = whisperRms * Math.SQRT2 * Math.sin((i * 2 * Math.PI) / 16);
    }

    // Cold-start AGC immediately boosts a -56 dBFS whisper without needing quiet-room priming.
    const coldAgc = new MicAutoGain({ idleGain: 2.5, maxGain: 10.0 });
    let coldLast = { fromGain: 1, toGain: 1, level: 0 };
    for (let i = 0; i < 8; i++) coldLast = coldAgc.step(whisper);
    assert.ok(coldLast.toGain >= 9.0 && coldLast.toGain <= 10.0, `expected cold-start whisper boost, got ${coldLast.toGain}`);

    const agc = new MicAutoGain({ idleGain: 2.5, maxGain: 10.0 });
    assert.equal(agc.currentGain, 2.5);
    assert.equal(agc.targetRms, 0.16);

    // Steady quiet room noise stays near idleGain instead of pumping to maxGain.
    const quietRoom = new Float32Array(512).fill(0.0008);
    for (let i = 0; i < 40; i++) agc.step(quietRoom);
    assert.ok(
      agc.currentGain >= 2.4 && agc.currentGain <= 2.6,
      `expected idle gain on room noise, got ${agc.currentGain}`,
    );

    // A -56 dBFS RMS whisper ramps up smoothly and holds full boost across ~9.6 s (300 chunks)
    // without the noise floor overtaking the speaker's voice.
    let last = { fromGain: 1, toGain: 1, level: 0 };
    for (let i = 0; i < 8; i++) last = agc.step(whisper);
    assert.ok(last.toGain >= 9.0 && last.toGain <= 10.0, `expected strong whisper boost, got ${last.toGain}`);
    for (let i = 0; i < 300; i++) last = agc.step(whisper);
    assert.ok(
      last.toGain >= 9.9 && last.toGain <= 10.0,
      `expected sustained whisper boost over ~10 s, got ${last.toGain}`,
    );

    // Sudden loud close-up speech backs off fast and never reaches hard digital clipping.
    const shout = new Float32Array(512);
    for (let i = 0; i < shout.length; i++) shout[i] = 0.8 * Math.sin((i * 2 * Math.PI) / 16);
    const drop = agc.step(shout);
    assert.ok(drop.toGain < last.toGain * 0.5, `expected fast backoff on loud shout, got ${drop.toGain}`);
    const attenuated = downsampleTo16kPcm16(shout, 16000, drop.fromGain, drop.toGain);
    assert.ok([...attenuated].every((sample) => sample > -32768 && sample < 32767));
    const limited = softLimitSample(2.0);
    assert.ok(limited > 0.9 && limited < 0.995, `expected soft-limited peak, got ${limited}`);
    assert.equal(softLimitSample(0.5), 0.5);

    // Smooth gain ramp across downsampleTo16kPcm16 amplifies cleanly without clipping.
    const boosted = downsampleTo16kPcm16(new Float32Array(300).fill(0.05), 48000, 2.0, 4.0);
    assert.equal(boosted.length, 100);
    assert.ok(boosted[0] >= 3200 && boosted[0] <= 3350);
    assert.ok(boosted[boosted.length - 1] >= 6450 && boosted[boosted.length - 1] <= 6650);
  });

  it("holds unity gain during playback without learning echo as noise, then resumes whisper boost", () => {
    const agc = new MicAutoGain({ idleGain: 2.5, maxGain: 10.0 });
    const makeSine = (rms: number) => {
      const samples = new Float32Array(512);
      for (let i = 0; i < samples.length; i++) {
        samples[i] = rms * Math.SQRT2 * Math.sin((i * 2 * Math.PI) / 16);
      }
      return samples;
    };
    const whisper = makeSine(10 ** (-56 / 20));
    for (let i = 0; i < 8; i++) agc.step(whisper);
    assert.ok(agc.currentGain > 9);

    const gainBeforePlayback = agc.currentGain;
    const noiseRms = () => (agc as unknown as { noiseRms: number }).noiseRms;
    const noiseBeforePlayback = noiseRms();
    const residual = makeSine(10 ** (-40 / 20));
    const entry = agc.step(residual, true);
    assert.equal(entry.fromGain, gainBeforePlayback);
    assert.equal(entry.toGain, 1);
    assert.equal(agc.currentGain, 1);
    assert.ok(Math.abs(entry.level - 1 / 3) < 1e-6);
    assert.equal(noiseRms(), noiseBeforePlayback);

    const steady = agc.step(residual, true);
    assert.equal(steady.fromGain, 1);
    assert.equal(steady.toGain, 1);
    for (let i = 0; i < 3; i++) agc.step(residual, true);
    agc.step(new Float32Array(512).fill(0.0004), true);
    assert.equal(noiseRms(), noiseBeforePlayback);

    let resumed = agc.step(whisper, false);
    assert.equal(resumed.fromGain, 1);
    assert.ok(resumed.toGain > 1 && resumed.toGain < 10);
    for (let i = 0; i < 7; i++) resumed = agc.step(whisper, false);
    assert.ok(resumed.toGain > 9);
    assert.equal(noiseRms(), noiseBeforePlayback);
  });

  it("clamps the attack ramp entry to peakCap after high whisper gain", () => {
    const agc = new MicAutoGain({ idleGain: 2.5, maxGain: 10.0 });
    const whisper = new Float32Array(512);
    for (let i = 0; i < whisper.length; i++) {
      whisper[i] = 10 ** (-56 / 20) * Math.SQRT2 * Math.sin((i * 2 * Math.PI) / 16);
    }
    for (let i = 0; i < 8; i++) agc.step(whisper);
    const whisperGain = agc.currentGain;
    assert.ok(whisperGain > 9);

    const peak = 0.8;
    const shout = new Float32Array(512);
    for (let i = 0; i < shout.length; i++) shout[i] = peak * Math.sin((i * 2 * Math.PI) / 16);
    const attack = agc.step(shout);
    const storedPeak = shout.reduce((max, sample) => Math.max(max, Math.abs(sample)), 0);
    assert.ok(Math.abs(attack.fromGain - 0.85 / storedPeak) < 1e-12);
    assert.ok(attack.fromGain < whisperGain);
    assert.ok(attack.toGain < whisperGain);
    assert.ok(softLimitSample(storedPeak * attack.fromGain) < 0.85);

    const fullScale = agc.step(new Float32Array(512).fill(1));
    assert.equal(fullScale.fromGain, 1);
  });

  it("returns bounded post-AGC meter levels that rise with speech", () => {
    const agc = new MicAutoGain({ idleGain: 2.5, maxGain: 10.0 });
    const empty = agc.step(new Float32Array(0));
    assert.deepEqual(empty, { fromGain: 2.5, toGain: 2.5, level: 0 });
    const silence = agc.step(new Float32Array(512));
    assert.equal(silence.level, 0);
    const room = agc.step(new Float32Array(512).fill(0.0005));

    const speech = new Float32Array(512);
    for (let i = 0; i < speech.length; i++) speech[i] = 0.08 * Math.sin((i * 2 * Math.PI) / 16);
    let spoken = agc.step(speech);
    for (let i = 0; i < 3; i++) spoken = agc.step(speech);
    const loud = agc.step(new Float32Array(512).fill(1));

    for (const result of [empty, silence, room, spoken, loud]) {
      assert.ok(result.level >= 0 && result.level <= 1, `meter level out of bounds: ${result.level}`);
    }
    assert.ok(spoken.level > room.level, `expected speech meter ${spoken.level} above room meter ${room.level}`);
    assert.equal(loud.level, 1);
  });

  it("streams Read aloud chunks through a bounded schedule window and fires onFinish only after playback ends", () => {
    const started: Array<{ startAt: number; ended: () => void; stopped: boolean }> = [];
    let closed = false;
    const fakeCtx = {
      currentTime: 0,
      state: "running",
      destination: {},
      resume: () => Promise.resolve(),
      close: () => {
        closed = true;
        return Promise.resolve();
      },
      createBuffer: (_ch: number, len: number, rate: number) => {
        const data = new Float32Array(len);
        return { duration: len / rate, getChannelData: () => data };
      },
      createBufferSource: () => {
        const entry = { startAt: 0, ended: () => {}, stopped: false };
        const node = {
          buffer: null as unknown,
          onended: null as null | (() => void),
          connect() {},
          disconnect() {},
          start(when: number) {
            entry.startAt = when;
            entry.ended = () => node.onended?.();
            started.push(entry);
          },
          stop() {
            entry.stopped = true;
          },
        };
        return node;
      },
    } as unknown as AudioContext;

    let finished = 0;
    const player = new VoiceReadPlayer(() => {
      finished++;
    }, () => fakeCtx);
    player.unlock();
    const pcmChunk = bytesToBase64(new Uint8Array(2400)); // 50 ms at 24 kHz
    // Enqueue 8 chunks: at most 6 should schedule immediately, 2 stay queued until sources end.
    for (let i = 0; i < 8; i++) player.enqueue(pcmChunk, 24000);
    assert.equal(player.receivedAny, true);
    assert.equal(started.length, 6);
    player.markEnded();
    assert.equal(finished, 0);

    // Finish first 2 sources -> remaining 2 chunks schedule.
    started[0].ended();
    started[1].ended();
    assert.equal(started.length, 8);
    assert.equal(finished, 0);

    // Finish remaining 6 sources -> onFinish fires once and AudioContext closes.
    for (let i = 2; i < 8; i++) started[i].ended();
    assert.equal(finished, 1);
    assert.equal(closed, true);
  });

  it("VoiceClipRecorder auto-stops, returns 16 kHz PCM, and closes its microphone and AudioContext", async () => {
    let trackStopped = false;
    let ctxClosed = false;
    const processor = {
      onaudioprocess: null as null | ((ev: { inputBuffer: { getChannelData: (channel: number) => Float32Array } }) => void),
      connect() {},
      disconnect() {},
    };
    const fakeCtx = {
      state: "running",
      sampleRate: 16000,
      currentTime: 0,
      destination: {},
      async close() {
        ctxClosed = true;
      },
      createMediaStreamSource() {
        return { connect() {}, disconnect() {} };
      },
      createScriptProcessor() {
        return processor;
      },
      createGain() {
        return { gain: { value: 1 }, connect() {}, disconnect() {} };
      },
    };
    const stream = {
      getTracks: () => [{ stop: () => (trackStopped = true) } as unknown as MediaStreamTrack],
    } as unknown as MediaStream;
    const origWindow = globalThis.window;
    const origNavigator = Object.getOwnPropertyDescriptor(globalThis, "navigator");
    Object.defineProperty(globalThis, "window", {
      configurable: true,
      value: { AudioContext: function FakeCtor() { return fakeCtx; } },
    });
    Object.defineProperty(globalThis, "navigator", {
      configurable: true,
      value: { userAgent: "TestDesktop", mediaDevices: { getUserMedia: async () => stream } },
    });

    try {
      const recorder = new VoiceClipRecorder();
      let autoStopped!: () => void;
      const stopped = new Promise<void>((resolve) => (autoStopped = resolve));
      await recorder.start({
        maxMs: 20,
        onLevel: () => {},
        onTick: () => {},
        onAutoStop: autoStopped,
      });
      processor.onaudioprocess?.({ inputBuffer: { getChannelData: () => new Float32Array(160).fill(0.25) } });
      await stopped;
      const clip = await recorder.stop();
      assert.equal(clip.durationMs, 10);
      assert.equal(base64ToInt16(clip.pcm16).length, 160);
      assert.ok(base64ToInt16(clip.pcm16).every((sample) => sample > 0));
      assert.equal(trackStopped, true);
      assert.equal(ctxClosed, true);
    } finally {
      Object.defineProperty(globalThis, "window", { configurable: true, value: origWindow });
      if (origNavigator) Object.defineProperty(globalThis, "navigator", origNavigator);
      else delete (globalThis as { navigator?: unknown }).navigator;
    }
  });

  it("VoiceClipRecorder.abort() stops a microphone that arrives after startup was cancelled", async () => {
    let resolveGum!: (stream: MediaStream) => void;
    let trackStopped = false;
    let ctxClosed = false;
    const fakeCtx = { state: "running", sampleRate: 48000, destination: {}, async close() { ctxClosed = true; } };
    const origWindow = globalThis.window;
    const origNavigator = Object.getOwnPropertyDescriptor(globalThis, "navigator");
    Object.defineProperty(globalThis, "window", {
      configurable: true,
      value: { AudioContext: function FakeCtor() { return fakeCtx; } },
    });
    Object.defineProperty(globalThis, "navigator", {
      configurable: true,
      value: {
        userAgent: "TestDesktop",
        mediaDevices: { getUserMedia: () => new Promise<MediaStream>((resolve) => (resolveGum = resolve)) },
      },
    });
    try {
      const recorder = new VoiceClipRecorder();
      const starting = recorder.start({ onLevel: () => {}, onTick: () => {}, onAutoStop: () => {} });
      recorder.abort();
      resolveGum({
        getTracks: () => [{ stop: () => (trackStopped = true) } as unknown as MediaStreamTrack],
      } as unknown as MediaStream);
      await starting;
      assert.equal(trackStopped, true);
      assert.equal(ctxClosed, true);
    } finally {
      Object.defineProperty(globalThis, "window", { configurable: true, value: origWindow });
      if (origNavigator) Object.defineProperty(globalThis, "navigator", origNavigator);
      else delete (globalThis as { navigator?: unknown }).navigator;
    }
  });

  it("enumerates audio outputs with System default first and falls back when a saved sink disappears", async () => {
    const store = new Map<string, string>();
    const origStorage = globalThis.localStorage;
    const origNavigator = Object.getOwnPropertyDescriptor(globalThis, "navigator");
    Object.defineProperty(globalThis, "localStorage", {
      configurable: true,
      value: {
        getItem: (k: string) => store.get(k) ?? null,
        setItem: (k: string, v: string) => store.set(k, v),
        removeItem: (k: string) => store.delete(k),
      },
    });
    Object.defineProperty(globalThis, "navigator", {
      configurable: true,
      value: {
        mediaDevices: {
          enumerateDevices: async () => [
            { kind: "audioinput", deviceId: "mic-1", label: "Built-in Mic" },
            { kind: "audiooutput", deviceId: "default", label: "Default - MacBook Pro Speakers" },
            { kind: "audiooutput", deviceId: "spk-1", label: "MacBook Pro Speakers" },
            { kind: "audiooutput", deviceId: "spk-2", label: "Kitchen HomePod" },
            { kind: "audiooutput", deviceId: "spk-2", label: "Kitchen HomePod" },
            { kind: "audiooutput", deviceId: "spk-3", label: "" },
          ],
        },
      },
    });

    try {
      assert.equal(voiceAudioRoute(), "media");
      assert.equal(setVoiceAudioRoute("call"), "call");
      assert.equal(voiceAudioRoute(), "call");
      assert.equal(setVoiceAudioRoute("media"), "media");

      assert.equal(voiceOutputDeviceId(), "");
      assert.equal(setVoiceOutputDeviceId(" spk-2 "), "spk-2");
      assert.equal(voiceOutputDeviceId(), "spk-2");
      assert.equal(setVoiceOutputDeviceId(""), "");

      const outputs = await listAudioOutputs();
      assert.deepEqual(outputs, [
        { id: "", label: "System default" },
        { id: "spk-1", label: "MacBook Pro Speakers" },
        { id: "spk-2", label: "Kitchen HomePod" },
        { id: "spk-3", label: "Speaker 1" },
      ]);

      const calls: string[] = [];
      const ctx = {
        state: "running",
        setSinkId: async (id: string) => {
          calls.push(id);
          if (id === "missing-bt") throw new Error("NotFoundError");
        },
      } as unknown as AudioContext;
      assert.equal(await applyAudioOutput(ctx, "spk-2"), true);
      assert.equal(await applyAudioOutput(ctx, "missing-bt"), false);
      assert.deepEqual(calls, ["spk-2", "missing-bt", ""]);
    } finally {
      Object.defineProperty(globalThis, "localStorage", { configurable: true, value: origStorage });
      if (origNavigator) Object.defineProperty(globalThis, "navigator", origNavigator);
      else delete (globalThis as { navigator?: unknown }).navigator;
    }
  });
});
