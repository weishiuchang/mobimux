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
  shouldGateMicForPlayback,
  softLimitSample,
  voiceAudioRoute,
  voiceOutputDeviceId,
  VoiceReadPlayer,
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

  it("detects Android user agents and gates half-duplex mic capture during playback tail", () => {
    assert.equal(
      isAndroidDevice("Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 Chrome/159.0.0.0 Mobile Safari/537.36"),
      true,
    );
    assert.equal(
      isAndroidDevice("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 Chrome/159.0.0.0 Safari/537.36"),
      false,
    );

    // Full-duplex AEC platforms never gate outbound mic capture:
    assert.equal(shouldGateMicForPlayback(false, 2, 1.0, 3.0), false);
    // Half-duplex Android loudspeaker gates while buffers play and through the acoustic tail:
    assert.equal(shouldGateMicForPlayback(true, 1, 1.0, 0.5), true);
    assert.equal(shouldGateMicForPlayback(true, 0, 2.0, 2.35), true);
    assert.equal(shouldGateMicForPlayback(true, 0, 2.4, 2.35), false);

    // Route selection switches Android between loudspeaker (half-duplex) and earpiece (AEC):
    const spk = audioConstraintsForRoute(true, "speaker");
    assert.equal(spk.halfDuplex, true);
    assert.equal(spk.constraints.echoCancellation, false);
    assert.equal(spk.constraints.noiseSuppression, false);
    assert.equal(spk.constraints.autoGainControl, false);
    const ear = audioConstraintsForRoute(true, "earpiece");
    assert.equal(ear.halfDuplex, false);
    assert.equal(ear.constraints.echoCancellation, true);
    assert.equal(ear.constraints.noiseSuppression, false);
    assert.equal(ear.constraints.autoGainControl, true);
    // Desktop always uses full-duplex hardware AEC (with browser noiseSuppression off):
    const desk = audioConstraintsForRoute(false, "speaker");
    assert.equal(desk.halfDuplex, false);
    assert.equal(desk.constraints.echoCancellation, true);
    assert.equal(desk.constraints.noiseSuppression, false);
  });

  it("adaptively boosts quiet speech without pumping room silence or clipping loud transients", () => {
    const agc = new MicAutoGain({ idleGain: 2.5, maxGain: 8.0 });
    assert.equal(agc.currentGain, 2.5);

    // Steady quiet room noise stays near idleGain instead of pumping to maxGain.
    const quietRoom = new Float32Array(512).fill(0.002);
    for (let i = 0; i < 20; i++) agc.step(quietRoom);
    assert.ok(agc.currentGain <= 2.6, `expected idle gain on room noise, got ${agc.currentGain}`);

    // Soft far-field speech (-39 dBFS, 0.015 sine amplitude) ramps up smoothly and holds full
    // boost across ~9.6 s (300 chunks) without the noise floor overtaking the speaker's voice.
    const softSpeech = new Float32Array(512);
    for (let i = 0; i < softSpeech.length; i++) softSpeech[i] = 0.015 * Math.sin((i * 2 * Math.PI) / 16);
    let last = { fromGain: 1, toGain: 1 };
    for (let i = 0; i < 8; i++) last = agc.step(softSpeech);
    assert.ok(last.toGain >= 5.0 && last.toGain <= 8.0, `expected strong boost for soft speech, got ${last.toGain}`);
    for (let i = 0; i < 300; i++) last = agc.step(softSpeech);
    assert.ok(
      last.toGain >= 7.5 && last.toGain <= 8.0,
      `expected sustained boost over ~10 s of quiet speech, got ${last.toGain}`,
    );

    // Sudden loud close-up shout backs off fast and soft limiter prevents hard clipping.
    const shout = new Float32Array(512).fill(0.8);
    const drop = agc.step(shout);
    assert.ok(drop.toGain < last.toGain * 0.5, `expected fast backoff on loud shout, got ${drop.toGain}`);
    const limited = softLimitSample(2.0);
    assert.ok(limited > 0.9 && limited < 0.995, `expected soft-limited peak, got ${limited}`);
    assert.equal(softLimitSample(0.5), 0.5);

    // Smooth gain ramp across downsampleTo16kPcm16 amplifies cleanly without clipping.
    const boosted = downsampleTo16kPcm16(new Float32Array(300).fill(0.05), 48000, 2.0, 4.0);
    assert.equal(boosted.length, 100);
    assert.ok(boosted[0] >= 3200 && boosted[0] <= 3350);
    assert.ok(boosted[boosted.length - 1] >= 6450 && boosted[boosted.length - 1] <= 6650);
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
      assert.equal(voiceAudioRoute(), "earpiece");
      assert.equal(setVoiceAudioRoute("speaker"), "speaker");
      assert.equal(voiceAudioRoute(), "speaker");
      assert.equal(setVoiceAudioRoute("earpiece"), "earpiece");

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
