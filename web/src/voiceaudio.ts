// Web Audio microphone capture (with OS echo cancellation, resampled to 16 kHz mono int16 PCM)
// and low-latency streaming int16 PCM playback for mobimux's optional local voice concierge.

import { ECHO_RATE, EchoRemover, type EchoReport } from "./echocancel.js";

const TARGET_IN_RATE = 16000;
const CHUNK_SAMPLES = 1024; // 64 ms at 16 kHz
const MAX_PLAYBACK_AHEAD_S = 12;
const MAX_ACTIVE_SOURCES = 80;
const MAX_INCOMING_B64_CHARS = 256 * 1024; // ~192 KiB raw (~4 s at 24 kHz int16)
const MIN_SAMPLE_RATE = 8000;
const MAX_SAMPLE_RATE = 96000;
/** How long after playback ends its echo is still in the room, on Android. */
const HALF_DUPLEX_TAIL_S = 0.2;
const PLAYBACK_AGC_HOLD_S = 0.25;
/** How long a room can hold on to the last sound played, once it has come out of the speaker. */
const ECHO_TAIL_S = 0.8;
/** Jarvis's volume while someone talks over him (-14 dB). */
const DUCK_GAIN = 0.2;
/** For this long after the server last heard someone talk over him. */
const DUCK_HOLD_S = 1.5;
/** How late the speaker last measured is, kept as the first reply can be too short to measure; and
 * what is assumed before any was. */
const SPEAKER_DELAY_KEY = "mobimux.voice.speakerDelay";
const UNKNOWN_DELAY_S = 0.3;

/** What was learned of the speaker and room, kept for the next session, which then need not learn
 * them again. */
let learned: { remover: EchoRemover; rate: number } | null = null;

/** How late the speaker was last found to play, in seconds; 0 when not known. */
export function savedSpeakerDelay(): number {
  try {
    const s = Number(localStorage.getItem(SPEAKER_DELAY_KEY));
    return s > 0 && s <= 2 ? s : 0;
  } catch {
    return 0;
  }
}

function saveSpeakerDelay(s: number): void {
  try {
    localStorage.setItem(SPEAKER_DELAY_KEY, s.toFixed(3));
  } catch {
    // ignore storage errors
  }
}
/** Shorter stretches of playing say nothing about the echo. */
const MIN_REPORT_MS = 500;
const ROUTE_STORAGE_KEY = "mobimux.voice.route";
const OUTPUT_DEVICE_STORAGE_KEY = "mobimux.voice.outputDevice";

/** Android sound path: normal media sound (half-duplex) or a call (echo-cancelled, full-duplex). */
/** Android's audio mode while a microphone is open. */
export type AudioMode = "media" | "call";
/** The one chosen; with `auto`, `call` only while Jarvis is talked with. */
export type VoiceAudioRoute = AudioMode | "auto";

/** An audio output destination selectable via `AudioContext.setSinkId`. */
export interface AudioOutputOption {
  id: string;
  label: string;
}

type SinkAudioContext = AudioContext & { setSinkId?: (sinkId: string) => Promise<void> };

/** Reads this device's saved audio output device ID (`""` means System default). */
export function voiceOutputDeviceId(): string {
  try {
    return localStorage.getItem(OUTPUT_DEVICE_STORAGE_KEY)?.trim() ?? "";
  } catch {
    return "";
  }
}

/** Saves this device's audio output device ID (`""` resets to System default). */
export function setVoiceOutputDeviceId(id: string): string {
  const clean = id.trim();
  try {
    if (clean) localStorage.setItem(OUTPUT_DEVICE_STORAGE_KEY, clean);
    else localStorage.removeItem(OUTPUT_DEVICE_STORAGE_KEY);
  } catch {
    // ignore storage errors
  }
  return clean;
}

/** True when this browser supports routing Web Audio playback to a chosen output device. */
export function supportsAudioOutputSelection(): boolean {
  if (typeof window === "undefined") return false;
  const Ctor =
    window.AudioContext ||
    (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
  return Boolean(Ctor && typeof (Ctor.prototype as unknown as { setSinkId?: unknown }).setSinkId === "function");
}

/** Lists selectable audio output devices with System default first. */
export async function listAudioOutputs(): Promise<AudioOutputOption[]> {
  const defaultOpt: AudioOutputOption = { id: "", label: "System default" };
  const out: AudioOutputOption[] = [defaultOpt];
  if (typeof navigator === "undefined" || !navigator.mediaDevices?.enumerateDevices) return out;
  try {
    const devices = await navigator.mediaDevices.enumerateDevices();
    const seen = new Set<string>([""]);
    let unnamed = 0;
    for (const d of devices) {
      if (d.kind !== "audiooutput") continue;
      const id = (d.deviceId || "").trim();
      const rawLabel = (d.label || "").trim();
      if (id === "default") continue;
      if (!id || seen.has(id)) continue;
      seen.add(id);
      const label = rawLabel || `Speaker ${++unnamed}`;
      out.push({ id, label });
    }
  } catch {
    // ignore enumeration failures
  }
  return out;
}

/** Routes `ctx` to `deviceId` (`""` for system default), falling back silently to default if a
 * previously saved device was unplugged. Returns true if the requested sink was applied. */
export async function applyAudioOutput(ctx: AudioContext | null, deviceId: string): Promise<boolean> {
  const sinkCtx = ctx as SinkAudioContext | null;
  if (!sinkCtx || sinkCtx.state === "closed" || typeof sinkCtx.setSinkId !== "function") return false;
  const target = deviceId.trim();
  try {
    await sinkCtx.setSinkId(target);
    return true;
  } catch {
    if (target) {
      try {
        await sinkCtx.setSinkId("");
      } catch {
        // ignore fallback failure
      }
    }
    return false;
  }
}

/** Detects Android, where an echo-cancelled getUserMedia puts the device in a call. Chrome on a
 * tablet calls itself desktop Linux, but only on Android does it have the contact picker. */
export function isAndroidDevice(
  nav: object | undefined = typeof navigator !== "undefined" ? navigator : undefined,
): boolean {
  if (!nav) return false;
  return /\bAndroid\b/i.test((nav as { userAgent?: string }).userAgent ?? "") || "contacts" in nav;
}

/** Reads this device's saved Android audio route preference (defaults to `"media"`, which leaves
 * music and its Bluetooth speaker alone). */
export function voiceAudioRoute(): VoiceAudioRoute {
  try {
    const saved = localStorage.getItem(ROUTE_STORAGE_KEY);
    return saved === "call" || saved === "auto" ? saved : "media";
  } catch {
    return "media";
  }
}

/** The mode in which Jarvis starts listening. */
export function startingAudioMode(): AudioMode {
  return voiceAudioRoute() === "call" ? "call" : "media";
}

/** Saves this device's Android audio route preference. */
export function setVoiceAudioRoute(route: VoiceAudioRoute): VoiceAudioRoute {
  try {
    localStorage.setItem(ROUTE_STORAGE_KEY, route);
  } catch {
    // ignore storage errors
  }
  return route;
}

type JarvisAudioTrackConstraints = MediaTrackConstraints & { voiceIsolation?: boolean };

/** Selects `getUserMedia` constraints, and whether Jarvis is heard back, for a platform and output route. */
export function audioConstraintsForRoute(
  android: boolean,
  route: AudioMode,
): { constraints: JarvisAudioTrackConstraints; halfDuplex: boolean } {
  // On Android Chrome, voice-communication effects put AudioManager into MODE_IN_COMMUNICATION
  // for every app: music drops to call quality, and moves to the device's own speaker when a
  // Bluetooth speaker cannot hold a call link. Disabling them keeps MODE_NORMAL; what is heard over Jarvis is marked.
  if (android && route === "media") {
    return {
      constraints: {
        echoCancellation: false,
        noiseSuppression: false,
        autoGainControl: false,
        voiceIsolation: false,
        channelCount: 1,
      },
      halfDuplex: true,
    };
  }
  return {
    constraints: {
      echoCancellation: true,
      // Browser/Android noiseSuppression aggressively gates normal arm's-length speech before it
      // reaches Silero VAD + neural STT, which handle room noise natively.
      noiseSuppression: false,
      autoGainControl: true,
      voiceIsolation: false,
      channelCount: 1,
    },
    halfDuplex: false,
  };
}

/** Whether the microphone may hear Jarvis himself, as no OS echo cancellation takes him out. */
export function isHeardOverPlayback(
  halfDuplex: boolean,
  activeSources: number,
  currentTime: number,
  muteUntil: number,
): boolean {
  if (!halfDuplex) return false;
  return activeSources > 0 || currentTime < muteUntil;
}

/** Until when the microphone hears Jarvis after he is cut short, not counting the speaker's delay:
 * what had already left the page is still on its way out of the speaker. */
export function mutedUntilAfterCut(playing: boolean, currentTime: number, muteUntil: number): number {
  const tail = currentTime + HALF_DUPLEX_TAIL_S;
  return playing ? tail : Math.min(muteUntil, tail);
}

/** Validates whether an incoming audio chunk fits inside the bounded playback-ahead budget. */
export function canSchedulePlayback(
  activeCount: number,
  currentTime: number,
  nextPlayAt: number,
  b64Len: number,
  sampleRate: number,
): boolean {
  if (activeCount >= MAX_ACTIVE_SOURCES) return false;
  if (!Number.isFinite(sampleRate) || sampleRate < MIN_SAMPLE_RATE || sampleRate > MAX_SAMPLE_RATE) return false;
  if (b64Len <= 0 || b64Len > MAX_INCOMING_B64_CHARS) return false;
  const approxBytes = Math.floor((b64Len * 3) / 4);
  const approxDuration = approxBytes / 2 / sampleRate;
  const startAt = Math.max(currentTime + 0.015, nextPlayAt);
  return startAt + approxDuration - currentTime <= MAX_PLAYBACK_AHEAD_S;
}

/** Whether this browser can play Web Audio PCM streams (e.g. local Read aloud). */
export function canPlayVoiceAudio(): boolean {
  if (typeof window === "undefined") return false;
  return "AudioContext" in window || "webkitAudioContext" in window;
}

const SOFT_LIMIT_KNEE = 0.75;
const SOFT_LIMIT_HEADROOM = 0.24;

/** C1-smooth soft limiter keeping boosted speech below full scale without hard digital clipping. */
export function softLimitSample(x: number): number {
  const mag = Math.abs(x);
  if (mag <= SOFT_LIMIT_KNEE) return x;
  const shaped = SOFT_LIMIT_KNEE + SOFT_LIMIT_HEADROOM * Math.tanh((mag - SOFT_LIMIT_KNEE) / SOFT_LIMIT_HEADROOM);
  return x < 0 ? -Math.min(1, shaped) : Math.min(1, shaped);
}

/** Noise-floor-aware adaptive software AGC for microphone capture. Lifts quiet or far-field
 * speech toward `-16 dBFS` (especially on Android normal sound, where OS AGC is disabled) while
 * leaving steady room noise near a modest resting floor and backing off fast on loud speech. */
export class MicAutoGain {
  readonly idleGain: number;
  readonly maxGain: number;
  readonly targetRms: number;
  private gain: number;
  private noiseRms = 0.0008;

  constructor(opts: { idleGain: number; maxGain: number; targetRms?: number }) {
    this.idleGain = Math.max(1, opts.idleGain);
    this.maxGain = Math.max(this.idleGain, opts.maxGain);
    this.targetRms = opts.targetRms ?? 0.16;
    this.gain = this.idleGain;
  }

  get currentGain(): number {
    return this.gain;
  }

  reset(): void {
    this.gain = this.idleGain;
    this.noiseRms = 0.0008;
  }

  /** Computes the previous and next gain for one float32 mic chunk (~32 ms) so resampling can
   * ramp smoothly across the chunk with zero boundary clicks. During playback nothing is
   * amplified: the echo would be too, and hides a word said over it. */
  step(samples: Float32Array, playbackActive = false): { fromGain: number; toGain: number; level: number } {
    const prev = this.gain;
    const n = samples.length;
    if (!n) {
      const gain = playbackActive ? 1 : prev;
      this.gain = gain;
      return { fromGain: gain, toGain: gain, level: 0 };
    }
    let sumSq = 0;
    let peak = 0;
    for (let i = 0; i < n; i++) {
      const s = samples[i];
      const a = Math.abs(s);
      if (a > peak) peak = a;
      sumSq += s * s;
    }
    const rms = Math.sqrt(sumSq / n);

    if (playbackActive) {
      const peakCap = peak > 1e-6 ? 0.85 / peak : prev;
      const fromGain = Math.max(1, Math.min(prev, peakCap));
      this.gain = 1;
      const dbfs = 20 * Math.log10(Math.max(rms * this.gain, 1e-6));
      const level = Math.max(0, Math.min(1, (dbfs + 55) / 45));
      return { fromGain, toGain: this.gain, level };
    }

    let fromGain = prev;
    const speechThreshold = Math.max(0.0012, this.noiseRms * 1.4);
    const peakCap = peak > 1e-6 ? 0.85 / peak : this.maxGain;

    if (rms > speechThreshold) {
      // Speech-active frames must never raise `noiseRms`, or sustained quiet speech fades out.
      const desired = Math.max(1, Math.min(this.maxGain, this.targetRms / rms, peakCap));
      if (desired < prev) fromGain = Math.max(1, Math.min(prev, peakCap));
      const alpha = desired < this.gain ? 0.75 : 0.35;
      this.gain += (desired - this.gain) * alpha;
    } else {
      // Update noise floor only on non-speech frames: track quieter rooms fast, steady hum slowly.
      if (rms < this.noiseRms) {
        this.noiseRms = this.noiseRms * 0.85 + rms * 0.15;
      } else {
        this.noiseRms += (rms - this.noiseRms) * 0.01;
      }
      this.gain += (this.idleGain - this.gain) * 0.08;
      if (peak > 1e-6 && peak * this.gain > 0.85) {
        this.gain = Math.max(1, Math.min(this.gain, peakCap));
      }
    }
    this.gain = Math.max(1, Math.min(this.maxGain, this.gain));
    const dbfs = 20 * Math.log10(Math.max(rms * this.gain, 1e-6));
    const level = Math.max(0, Math.min(1, (dbfs + 55) / 45));
    return { fromGain, toGain: this.gain, level };
  }
}

/** Downsamples mono float32 audio from `fromRate` to 16 kHz signed 16-bit PCM, optionally
 * applying a smooth linear gain ramp and soft limiter without extra buffer allocations. */
export function downsampleTo16kPcm16(
  input: Float32Array,
  fromRate: number,
  fromGain = 1,
  toGain = fromGain,
): Int16Array {
  if (!input.length) return new Int16Array(0);
  const applyGain = fromGain !== 1 || toGain !== 1;
  if (fromRate <= 0 || fromRate === TARGET_IN_RATE) {
    const out = new Int16Array(input.length);
    const denom = Math.max(1, input.length - 1);
    for (let i = 0; i < input.length; i++) {
      const raw = input[i];
      const s = applyGain
        ? softLimitSample(raw * (fromGain + ((toGain - fromGain) * i) / denom))
        : Math.max(-1, Math.min(1, raw));
      out[i] = s < 0 ? Math.round(s * 32768) : Math.round(s * 32767);
    }
    return out;
  }
  const ratio = fromRate / TARGET_IN_RATE;
  const outLen = Math.max(1, Math.floor(input.length / ratio));
  const out = new Int16Array(outLen);
  const denom = Math.max(1, outLen - 1);
  for (let i = 0; i < outLen; i++) {
    const pos = i * ratio;
    const idx = Math.floor(pos);
    const frac = pos - idx;
    const a = input[idx] ?? 0;
    const b = input[Math.min(idx + 1, input.length - 1)] ?? a;
    const interp = a + (b - a) * frac;
    const s = applyGain
      ? softLimitSample(interp * (fromGain + ((toGain - fromGain) * i) / denom))
      : Math.max(-1, Math.min(1, interp));
    out[i] = s < 0 ? Math.round(s * 32768) : Math.round(s * 32767);
  }
  return out;
}

/** How much quiet speech is lifted. Android's normal sound has no gain control of its own, as that
 * would start a call, so it is given more. */
export function micGain(halfDuplex: boolean): { idleGain: number; maxGain: number; targetRms: number } {
  return halfDuplex
    ? { idleGain: 4.0, maxGain: 16.0, targetRms: 0.16 }
    : { idleGain: 2.5, maxGain: 10.0, targetRms: 0.16 };
}

/** What is sent of one piece of the microphone's sound: Jarvis's own voice taken out by `remover`,
 * where that helps, and quiet speech lifted. */
export function prepareMic(
  remover: EchoRemover | null,
  agc: MicAutoGain,
  heard: Float32Array,
  played: Float32Array | null,
  rate: number,
  playing: boolean,
): { pcm: Int16Array; level: number } {
  const cleaned = remover?.process(heard, played);
  const better = cleaned && remover?.better;
  const samples = better ? cleaned : heard;
  const { fromGain, toGain, level } = agc.step(samples, playing);
  return { pcm: downsampleTo16kPcm16(samples, better ? ECHO_RATE : rate, fromGain, toGain), level };
}

/** Encodes raw bytes to base64 in bounded slices (avoids call-stack overflow on large buffers). */
export function bytesToBase64(bytes: Uint8Array): string {
  let bin = "";
  const step = 0x8000;
  for (let i = 0; i < bytes.length; i += step) {
    bin += String.fromCharCode(...bytes.subarray(i, i + step));
  }
  return btoa(bin);
}

/** Decodes base64 little-endian signed 16-bit PCM into an `Int16Array`. */
export function base64ToInt16(b64: string): Int16Array {
  const bin = atob(b64);
  const len = bin.length & ~1;
  const bytes = new Uint8Array(len);
  for (let i = 0; i < len; i++) bytes[i] = bin.charCodeAt(i);
  const view = new DataView(bytes.buffer);
  const out = new Int16Array(len / 2);
  for (let i = 0; i < out.length; i++) out[i] = view.getInt16(i * 2, true);
  return out;
}

export function int16ToBase64(pcm: Int16Array): string {
  const bytes = new Uint8Array(pcm.length * 2);
  const view = new DataView(bytes.buffer);
  for (let i = 0; i < pcm.length; i++) view.setInt16(i * 2, pcm[i], true);
  return bytesToBase64(bytes);
}

function makeAudioContext(latencyHint: AudioContextLatencyCategory = "playback"): AudioContext {
  const Ctor = window.AudioContext || (window as unknown as { webkitAudioContext: typeof AudioContext }).webkitAudioContext;
  try {
    return new Ctor({ latencyHint });
  } catch {
    return new Ctor();
  }
}

/** Creates an AudioContext synchronously inside a user tap gesture, so browser autoplay rules allow
 * the lazy-loaded Jarvis overlay to start it. It stays suspended until the microphone is open (see
 * `VoiceAudioTransport.start`). */
export function createUnlockedAudioContext(halfDuplex: boolean): AudioContext | null {
  if (typeof window === "undefined") return null;
  try {
    const ctx = makeAudioContext(halfDuplex ? "playback" : "interactive");
    void ctx.suspend().catch(() => {});
    return ctx;
  } catch {
    return null;
  }
}

async function resumeAudioContext(ctx: AudioContext): Promise<void> {
  if (ctx.state !== "suspended") return;
  let timer: ReturnType<typeof setTimeout> | null = null;
  try {
    await Promise.race([
      ctx.resume(),
      new Promise<never>((_, reject) => {
        timer = setTimeout(() => reject(new Error("Tap Resume to enable audio")), 1500);
      }),
    ]);
  } finally {
    if (timer !== null) clearTimeout(timer);
  }
}

const WORKLET_PATH = "/voice-worklet.js";
const MAX_CLIP_SAMPLES = TARGET_IN_RATE * 8;
const MAX_CLIP_MS = (MAX_CLIP_SAMPLES / TARGET_IN_RATE) * 1000;

export interface VoiceClipRecorderOptions {
  onLevel: (level: number) => void;
  onTick: (elapsedMs: number) => void;
  onAutoStop: () => void;
  maxMs?: number;
}

export interface VoiceClip {
  pcm16: string;
  durationMs: number;
}

/** One bounded microphone clip for voice enrollment or speaker verification. */
export class VoiceClipRecorder {
  private generation = 0;
  private running = false;
  private ctx: AudioContext | null = null;
  private stream: MediaStream | null = null;
  private source: MediaStreamAudioSourceNode | null = null;
  private captureNode: AudioNode | null = null;
  private muteGain: GainNode | null = null;
  private chunks: Int16Array[] = [];
  private sampleCount = 0;
  private startedAt = 0;
  private maxTimer: ReturnType<typeof setTimeout> | null = null;
  private tickTimer: ReturnType<typeof setInterval> | null = null;
  private options: VoiceClipRecorderOptions | null = null;
  private stopResult: Promise<VoiceClip> | null = null;

  private current(generation: number): boolean {
    return this.running && this.generation === generation;
  }

  private clearTimers() {
    if (this.maxTimer !== null) clearTimeout(this.maxTimer);
    if (this.tickTimer !== null) clearInterval(this.tickTimer);
    this.maxTimer = null;
    this.tickTimer = null;
  }

  private detachAudio() {
    try {
      this.captureNode?.disconnect();
    } catch {
      // Already disconnected.
    }
    try {
      this.source?.disconnect();
    } catch {
      // Already disconnected.
    }
    try {
      this.muteGain?.disconnect();
    } catch {
      // Already disconnected.
    }
    this.captureNode = null;
    this.source = null;
    this.muteGain = null;
    if (this.stream) {
      for (const track of this.stream.getTracks()) track.stop();
      this.stream = null;
    }
  }

  async start({ onLevel, onTick, onAutoStop, maxMs = 5000 }: VoiceClipRecorderOptions): Promise<void> {
    this.abort();
    const generation = this.generation;
    this.options = { onLevel, onTick, onAutoStop, maxMs };
    this.running = true;
    this.chunks = [];
    this.sampleCount = 0;
    this.stopResult = null;
    onLevel(0);
    onTick(0);

    try {
      const ctx = makeAudioContext("interactive");
      this.ctx = ctx;
      if (ctx.state === "suspended") await resumeAudioContext(ctx);
      if (!this.current(generation)) return;

      const capture = audioConstraintsForRoute(isAndroidDevice(), startingAudioMode());
      const stream = await navigator.mediaDevices.getUserMedia({ audio: capture.constraints });
      if (!this.current(generation)) {
        for (const track of stream.getTracks()) track.stop();
        return;
      }
      this.stream = stream;
      if (ctx.state === "suspended") await resumeAudioContext(ctx);
      if (!this.current(generation)) return;
      const src = ctx.createMediaStreamSource(stream);
      this.source = src;

      const agc = new MicAutoGain(
        capture.halfDuplex
          ? { idleGain: 4.0, maxGain: 16.0, targetRms: 0.16 }
          : { idleGain: 2.5, maxGain: 10.0, targetRms: 0.16 },
      );
      let lastLevelAt = -Infinity;
      let lastLevel = 0;
      const pushFloat = (samples: Float32Array) => {
        if (!this.current(generation)) return;
        const { fromGain, toGain, level } = agc.step(samples);
        const now = performance.now();
        if ((level !== 0 || lastLevel !== 0) && (now - lastLevelAt >= 80 || level === 0)) {
          this.options?.onLevel(level);
          lastLevelAt = now;
          lastLevel = level;
        }
        const pcm = downsampleTo16kPcm16(samples, ctx.sampleRate, fromGain, toGain);
        const remaining = MAX_CLIP_SAMPLES - this.sampleCount;
        if (remaining <= 0 || !pcm.length) return;
        const bounded = pcm.length > remaining ? pcm.subarray(0, remaining) : pcm;
        this.chunks.push(bounded);
        this.sampleCount += bounded.length;
      };

      let attachedWorklet = false;
      if (ctx.audioWorklet && typeof AudioWorkletNode !== "undefined") {
        try {
          await ctx.audioWorklet.addModule(WORKLET_PATH);
          if (!this.current(generation)) return;
          const worklet = new AudioWorkletNode(ctx, "mobimux-pcm-capture");
          worklet.port.onmessage = (ev: MessageEvent<Float32Array>) => {
            if (ev.data instanceof Float32Array) pushFloat(ev.data);
          };
          const mute = ctx.createGain();
          mute.gain.value = 0;
          src.connect(worklet);
          worklet.connect(mute);
          mute.connect(ctx.destination);
          this.captureNode = worklet;
          this.muteGain = mute;
          attachedWorklet = true;
        } catch {
          if (!this.current(generation)) return;
        }
      }
      if (!attachedWorklet) {
        const proc = ctx.createScriptProcessor(2048, 1, 1);
        proc.onaudioprocess = (ev) => pushFloat(ev.inputBuffer.getChannelData(0));
        const mute = ctx.createGain();
        mute.gain.value = 0;
        src.connect(proc);
        proc.connect(mute);
        mute.connect(ctx.destination);
        this.captureNode = proc;
        this.muteGain = mute;
      }

      this.startedAt = performance.now();
      const limitMs = Math.max(1, Math.min(MAX_CLIP_MS, Number.isFinite(maxMs) ? maxMs : 5000));
      this.tickTimer = setInterval(() => {
        if (this.current(generation)) this.options?.onTick(Math.max(0, performance.now() - this.startedAt));
      }, 100);
      this.maxTimer = setTimeout(() => {
        if (!this.current(generation)) return;
        const notify = this.options?.onAutoStop;
        void this.stop().then(() => {
          if (this.generation === generation) notify?.();
        });
      }, limitMs);
    } catch (error) {
      if (this.current(generation)) {
        this.abort();
        throw error;
      }
    }
  }

  stop(): Promise<VoiceClip> {
    if (this.stopResult) return this.stopResult;
    this.running = false;
    this.clearTimers();
    this.options = null;
    const chunks = this.chunks;
    const sampleCount = this.sampleCount;
    this.chunks = [];
    this.sampleCount = 0;
    this.detachAudio();
    const ctx = this.ctx;
    this.ctx = null;

    const pcm = new Int16Array(sampleCount);
    let offset = 0;
    for (const chunk of chunks) {
      pcm.set(chunk, offset);
      offset += chunk.length;
    }
    const result = (async () => {
      if (ctx) await ctx.close().catch(() => {});
      return {
        pcm16: int16ToBase64(pcm),
        durationMs: Math.round((sampleCount / TARGET_IN_RATE) * 1000),
      };
    })();
    this.stopResult = result;
    return result;
  }

  abort(): void {
    this.generation++;
    this.running = false;
    this.clearTimers();
    this.options = null;
    this.chunks = [];
    this.sampleCount = 0;
    this.stopResult = null;
    this.detachAudio();
    const ctx = this.ctx;
    this.ctx = null;
    if (ctx) void ctx.close().catch(() => {});
  }
}

/** Browser audio transport for one active local voice concierge session. */
export class VoiceAudioTransport {
  readonly halfDuplex: boolean;
  private readonly audioConstraints: MediaTrackConstraints;
  private readonly micAgc: MicAutoGain;
  private ctx: AudioContext | null = null;
  private stream: MediaStream | null = null;
  private source: MediaStreamAudioSourceNode | null = null;
  private captureNode: AudioNode | null = null;
  private playbackNode: AudioWorkletNode | null = null;
  private muteGain: GainNode | null = null;
  /** Makes the user easier to hear over Jarvis where the OS does not cancel his echo. */
  private remover: EchoRemover | null = null;
  private removing = false;
  /** Lowers Jarvis's voice while someone talks over him. */
  private duckGain: GainNode | null = null;
  private ducked = false;
  private lowerUntil = 0;
  private echoUntil = 0;
  private speakerDelayS = savedSpeakerDelay() || UNKNOWN_DELAY_S;
  /** Told, after each stretch of playing, how taking the echo out went. */
  onEchoReport: ((report: EchoReport) => void) | null = null;
  /** Given the microphone's sound as it came, and what the page played meanwhile, if anything. */
  onSound: ((mic: Float32Array, played: Float32Array | null, rate: number, over: boolean) => void) | null = null;
  private activeSources = new Set<AudioBufferSourceNode>();
  private workletPlaying = false;
  private reportedPlaying = false;
  private onPlayingChange: ((playing: boolean) => void) | null = null;
  private onMicLevel: ((level: number) => void) | null = null;
  private lastMicLevel = 0;
  private lastMicLevelEmitMs = -Infinity;
  private nextPlayAt = 0;
  private playbackMuteUntil = 0;
  private playbackAgcHoldUntil = 0;
  private pending: Int16Array[] = [];
  private pendingSamples = 0;
  private pendingOver = false;
  private closed = false;

  constructor(route: AudioMode = startingAudioMode()) {
    const cfg = audioConstraintsForRoute(isAndroidDevice(), route);
    this.audioConstraints = cfg.constraints;
    this.halfDuplex = cfg.halfDuplex;
    this.micAgc = new MicAutoGain(micGain(cfg.halfDuplex));
  }

  /** Shared unlocked AudioContext for zero-gating local chimes (null once stopped). */
  get audioContext(): AudioContext | null {
    return this.closed ? null : this.ctx;
  }

  /** Switches Web Audio playback output live on the active AudioContext without reconnecting. */
  async setOutputDevice(deviceId: string): Promise<boolean> {
    setVoiceOutputDeviceId(deviceId);
    if (this.closed || !this.ctx) return false;
    this.remover?.reset();
    this.speakerDelayS = UNKNOWN_DELAY_S;
    return applyAudioOutput(this.ctx, deviceId);
  }

  /** Unlocks audio and begins streaming 16 kHz mic chunks to `onChunk`, which is told which were
   * heard over Jarvis and so may hold his voice.
   * If `stop()` is called before or during startup, aborts immediately without leaking tracks. */
  async start(
    onChunk: (pcm16B64: string, over: boolean) => void,
    preUnlockedCtx?: AudioContext | null,
    onPlayingChange?: (playing: boolean) => void,
    onMicLevel?: (level: number) => void,
  ): Promise<void> {
    this.onPlayingChange = onPlayingChange ?? null;
    this.onMicLevel = onMicLevel ?? null;
    this.lastMicLevel = 0;
    this.lastMicLevelEmitMs = -Infinity;
    if (this.closed) {
      if (preUnlockedCtx && preUnlockedCtx.state !== "closed") void preUnlockedCtx.close().catch(() => {});
      return;
    }
    // Use "playback" latencyHint on Android Speaker mode so Android AAudio allocates a larger
    // media output FIFO that stays glitch-free even after touch-boost CPU scaling drops.
    const ctx =
      preUnlockedCtx && preUnlockedCtx.state !== "closed"
        ? preUnlockedCtx
        : makeAudioContext(this.halfDuplex ? "playback" : "interactive");
    this.ctx = ctx;
    // Opening an echo-cancelled microphone moves a phone's sound to its call path. An output that
    // is already playing then is cut over with a loud crack, so it starts only afterwards.
    await ctx.suspend().catch(() => {});
    const savedSink = voiceOutputDeviceId();
    if (savedSink) {
      await applyAudioOutput(ctx, savedSink);
      if (this.closed) {
        this.ctx = null;
        void ctx.close().catch(() => {});
        return;
      }
    }
    if (this.closed) {
      this.stop();
      return;
    }

    const stream = await navigator.mediaDevices.getUserMedia({ audio: this.audioConstraints });
    this.stream = stream;
    if (this.closed) {
      this.stop();
      return;
    }
    try {
      if (ctx.state === "suspended") await resumeAudioContext(ctx);
      if (this.closed) {
        this.stop();
        return;
      }
      const src = ctx.createMediaStreamSource(stream);
      this.source = src;
    } catch (e) {
      this.stop();
      throw e;
    }
    const src = this.source!;

    const emitMicLevel = (level: number) => {
      const nowMs = ctx.currentTime * 1000;
      const droppingToZero = level === 0 && this.lastMicLevel > 0;
      if (!droppingToZero && nowMs - this.lastMicLevelEmitMs < 80) return;
      this.lastMicLevel = level;
      this.lastMicLevelEmitMs = nowMs;
      this.onMicLevel?.(level);
    };

    const pushFloat = (heard: Float32Array, played: Float32Array | null = null) => {
      if (this.closed) return;
      const activeCount = this.activeSources.size + (this.workletPlaying ? 1 : 0);
      const muteUntil = this.playbackMuteUntil && this.playbackMuteUntil + (this.remover ? this.speakerDelayS : 0);
      const over = isHeardOverPlayback(this.halfDuplex, activeCount, ctx.currentTime, muteUntil);
      this.onSound?.(heard, played, ctx.sampleRate, over);
      let removing = false;
      if (this.remover) {
        if (played) this.echoUntil = ctx.currentTime + ECHO_TAIL_S + this.speakerDelayS;
        if (over || ctx.currentTime < this.echoUntil) {
          this.removing = removing = true;
        } else if (this.removing) {
          this.finishRemoving();
        }
      }
      const playbackActive = activeCount > 0 || ctx.currentTime < this.playbackAgcHoldUntil;
      const { pcm, level } = prepareMic(
        removing ? this.remover : null,
        this.micAgc,
        heard,
        played,
        ctx.sampleRate,
        over || playbackActive,
      );
      if (removing && this.remover) {
        this.speakerDelayS = this.remover.delay || this.speakerDelayS;
      }
      this.duck((removing && this.remover?.talking) || ctx.currentTime < this.lowerUntil);
      emitMicLevel(over ? 0 : level);
      if (!pcm.length) return;
      this.pending.push(pcm);
      this.pendingSamples += pcm.length;
      this.pendingOver ||= over;
      if (this.pendingSamples < CHUNK_SAMPLES) return;
      const merged = new Int16Array(this.pendingSamples);
      let off = 0;
      for (const p of this.pending) {
        merged.set(p, off);
        off += p.length;
      }
      this.pending = [];
      this.pendingSamples = 0;
      const anyOver = this.pendingOver;
      this.pendingOver = false;
      onChunk(int16ToBase64(merged), anyOver);
    };

    let attachedWorklet = false;
    if (ctx.audioWorklet) {
      try {
        // Load from same-origin `'self'` so strict `script-src 'self'` CSP allows it.
        await ctx.audioWorklet.addModule(WORKLET_PATH);
        if (this.closed) return;
        const worklet = new AudioWorkletNode(ctx, "mobimux-pcm-capture", { numberOfInputs: 2 });
        worklet.port.onmessage = (ev: MessageEvent<Float32Array | { mic: Float32Array; ref: Float32Array }>) => {
          if (ev.data instanceof Float32Array) pushFloat(ev.data);
          else pushFloat(ev.data.mic, ev.data.ref);
        };
        const mute = ctx.createGain();
        mute.gain.value = 0;
        src.connect(worklet);
        worklet.connect(mute);
        mute.connect(ctx.destination);
        this.captureNode = worklet;
        this.muteGain = mute;

        // Attach the continuous audio-thread playback processor from the same module.
        const player = new AudioWorkletNode(ctx, "mobimux-pcm-playback", {
          numberOfInputs: 0,
          numberOfOutputs: 1,
          outputChannelCount: [1],
        });
        player.port.onmessage = (ev: MessageEvent<{ t?: string; playing?: boolean }>) => {
          if (this.closed) return;
          if (ev.data?.t === "state") {
            const nowPlaying = Boolean(ev.data.playing);
            if (!nowPlaying && this.workletPlaying && this.ctx) {
              this.playbackAgcHoldUntil = Math.max(this.playbackAgcHoldUntil, this.ctx.currentTime + PLAYBACK_AGC_HOLD_S);
              if (this.halfDuplex) {
                this.playbackMuteUntil = Math.max(this.playbackMuteUntil, this.ctx.currentTime + HALF_DUPLEX_TAIL_S);
              }
            }
            this.workletPlaying = nowPlaying;
            this.notifyPlaying(nowPlaying);
          } else if (ev.data?.t === "ended" && this.workletPlaying) {
            if (this.ctx) {
              this.playbackAgcHoldUntil = Math.max(this.playbackAgcHoldUntil, this.ctx.currentTime + PLAYBACK_AGC_HOLD_S);
              if (this.halfDuplex) {
                this.playbackMuteUntil = Math.max(this.playbackMuteUntil, this.ctx.currentTime + HALF_DUPLEX_TAIL_S);
              }
            }
            this.workletPlaying = false;
            this.notifyPlaying(false);
          }
        };
        // The remover is given what is really played, lowered or not.
        const duck = ctx.createGain();
        player.connect(duck);
        duck.connect(ctx.destination);
        duck.connect(worklet, 0, 1);
        this.duckGain = duck;
        if (this.halfDuplex && EchoRemover.supports(ctx.sampleRate)) {
          if (learned?.rate !== ctx.sampleRate) learned = { remover: new EchoRemover(ctx.sampleRate, savedSpeakerDelay()), rate: ctx.sampleRate };
          this.remover = learned.remover;
          this.remover.rest();
        }
        this.playbackNode = player;
        attachedWorklet = true;
      } catch {
        // Fall back cleanly to ScriptProcessorNode + AudioBufferSourceNode if AudioWorklet fails.
      }
    }
    if (!attachedWorklet) {
      if (this.closed) return;
      const proc = ctx.createScriptProcessor(2048, 1, 1);
      proc.onaudioprocess = (ev) => pushFloat(ev.inputBuffer.getChannelData(0));
      const mute = ctx.createGain();
      mute.gain.value = 0;
      src.connect(proc);
      proc.connect(mute);
      mute.connect(ctx.destination);
      this.captureNode = proc;
      this.muteGain = mute;
    }
  }

  /** Lowers Jarvis's voice for a moment, as the server heard someone talk over it. */
  lowerVoice(): void {
    if (this.closed || !this.ctx || !this.workletPlaying) return;
    this.lowerUntil = this.ctx.currentTime + DUCK_HOLD_S;
    this.duck(true);
  }

  private duck(on: boolean): void {
    if (on === this.ducked || !this.duckGain || !this.ctx) return;
    this.ducked = on;
    this.duckGain.gain.setTargetAtTime(on ? DUCK_GAIN : 1, this.ctx.currentTime, on ? 0.02 : 0.15);
  }

  private finishRemoving(): void {
    if (!this.remover || !this.removing) return;
    this.removing = false;
    const { report } = this.remover;
    this.remover.rest();
    this.duck(false);
    if (report.delayMs > 0) saveSpeakerDelay(report.delayMs / 1000);
    if (report.playedMs >= MIN_REPORT_MS) this.onEchoReport?.(report);
  }

  /** Schedules one incoming 24 kHz int16 PCM chunk gaplessly for immediate playback. */
  enqueuePcm16(pcm16B64: string, sampleRate: number) {
    if (this.closed || !this.ctx) return;
    const ctx = this.ctx;
    if (ctx.state === "suspended") void ctx.resume();
    if (!Number.isFinite(sampleRate) || sampleRate < MIN_SAMPLE_RATE || sampleRate > MAX_SAMPLE_RATE) return;
    if (pcm16B64.length <= 0 || pcm16B64.length > MAX_INCOMING_B64_CHARS) return;

    if (this.playbackNode) {
      const pcm = base64ToInt16(pcm16B64);
      if (!pcm.length) return;
      if (this.halfDuplex) {
        const dur = pcm.length / sampleRate;
        this.workletPlaying = true;
        this.playbackMuteUntil = Math.max(this.playbackMuteUntil, ctx.currentTime + dur + HALF_DUPLEX_TAIL_S);
      }
      this.notifyPlaying(true);
      this.playbackNode.port.postMessage({ t: "chunk", pcm, rate: sampleRate }, [pcm.buffer]);
      return;
    }

    // Fallback when AudioWorklet is unavailable.
    if (!canSchedulePlayback(this.activeSources.size, ctx.currentTime, this.nextPlayAt, pcm16B64.length, sampleRate)) {
      return;
    }
    const pcm = base64ToInt16(pcm16B64);
    if (!pcm.length) return;
    const buf = ctx.createBuffer(1, pcm.length, sampleRate);
    const ch = buf.getChannelData(0);
    for (let i = 0; i < pcm.length; i++) ch[i] = pcm[i] / 32768;
    const startAt = Math.max(ctx.currentTime + 0.015, this.nextPlayAt);
    if (startAt + buf.duration - ctx.currentTime > MAX_PLAYBACK_AHEAD_S) return;
    const node = ctx.createBufferSource();
    node.buffer = buf;
    node.connect(ctx.destination);
    this.nextPlayAt = startAt + buf.duration;
    if (this.halfDuplex) {
      this.playbackMuteUntil = Math.max(this.playbackMuteUntil, this.nextPlayAt + HALF_DUPLEX_TAIL_S);
      this.pending = [];
      this.pendingSamples = 0;
    }
    this.activeSources.add(node);
    this.notifyPlaying(true);
    node.onended = () => {
      this.activeSources.delete(node);
      node.disconnect();
      if (this.activeSources.size === 0) {
        if (this.ctx) {
          this.playbackAgcHoldUntil = Math.max(this.playbackAgcHoldUntil, this.ctx.currentTime + PLAYBACK_AGC_HOLD_S);
        }
        this.notifyPlaying(false);
      }
    };
    node.start(startAt);
  }

  private notifyPlaying(playing: boolean) {
    if (this.reportedPlaying === playing) return;
    this.reportedPlaying = playing;
    this.onPlayingChange?.(playing);
  }

  /** Flushes any short final utterance waiting in the worklet prebuffer. */
  markUtteranceEnd() {
    if (this.closed) return;
    this.playbackNode?.port.postMessage({ t: "eos" });
  }

  /** Immediately cuts off all queued/playing audio (barge-in, Stop, lock, hide). */
  interruptPlayback() {
    this.playbackNode?.port.postMessage({ t: "clear" });
    if (this.ctx) {
      const playing = this.workletPlaying || this.activeSources.size > 0;
      this.playbackMuteUntil = mutedUntilAfterCut(playing, this.ctx.currentTime, this.playbackMuteUntil);
    }
    this.workletPlaying = false;
    this.lowerUntil = 0;
    for (const node of this.activeSources) {
      node.onended = null;
      try {
        node.stop();
      } catch {
        // already stopped
      }
      node.disconnect();
    }
    this.activeSources.clear();
    this.nextPlayAt = 0;
    this.playbackAgcHoldUntil = 0;
    this.notifyPlaying(false);
  }

  /** Stops microphone capture, cuts playback, and releases every Web Audio resource. */
  stop(): Promise<void> {
    this.closed = true;
    this.finishRemoving();
    this.remover = null;
    this.interruptPlayback();
    this.playbackAgcHoldUntil = 0;
    this.micAgc.reset();
    this.onPlayingChange = null;
    const onMicLevel = this.onMicLevel;
    this.onMicLevel = null;
    onMicLevel?.(0);
    this.lastMicLevel = 0;
    this.lastMicLevelEmitMs = -Infinity;
    this.pending = [];
    this.pendingSamples = 0;
    try {
      this.captureNode?.disconnect();
    } catch {
      // ignore
    }
    try {
      this.playbackNode?.disconnect();
    } catch {
      // ignore
    }
    try {
      this.source?.disconnect();
    } catch {
      // ignore
    }
    try {
      this.duckGain?.disconnect();
      this.muteGain?.disconnect();
    } catch {
      // ignore
    }
    this.duckGain = null;
    this.captureNode = null;
    this.playbackNode = null;
    this.source = null;
    this.muteGain = null;
    if (this.stream) {
      for (const track of this.stream.getTracks()) track.stop();
      this.stream = null;
    }
    const ctx = this.ctx;
    this.ctx = null;
    if (ctx) {
      return ctx.close().catch(() => {});
    }
    return Promise.resolve();
  }
}

const MAX_READ_SCHEDULED_SOURCES = 6;
const MAX_READ_QUEUE_SECONDS = 600;

interface ReadChunk {
  pcm: Int16Array;
  sampleRate: number;
  duration: number;
}

/** Playback-only streaming PCM16 player for per-reply Read aloud (never opens the microphone,
 * so mobile browsers always play over the normal loudspeaker at full media volume). Prefers the
 * continuous audio-thread AudioWorklet ring buffer with `"playback"` latencyHint to avoid mobile
 * CPU-scaling underruns and AudioBufferSourceNode resampler seam clicks, with automatic fallback. */
export class VoiceReadPlayer {
  private ctx: AudioContext | null = null;
  private playbackNode: AudioWorkletNode | null = null;
  private workletMode: "init" | "loading" | "ready" | "fallback" = "init";
  private readonly makeCtx: () => AudioContext;
  private readonly onFinish: () => void;
  private queue: ReadChunk[] = [];
  private queuedSeconds = 0;
  private activeSources = new Set<AudioBufferSourceNode>();
  private nextPlayAt = 0;
  private streamEnded = false;
  private closed = false;
  private _receivedAny = false;

  constructor(onFinish: () => void, makeCtx: () => AudioContext = () => makeAudioContext("playback")) {
    this.onFinish = onFinish;
    this.makeCtx = makeCtx;
  }

  get receivedAny(): boolean {
    return this._receivedAny;
  }

  /** Creates and resumes the AudioContext synchronously inside a user tap, and loads the worklet. */
  unlock() {
    if (this.closed) return;
    if (!this.ctx || this.ctx.state === "closed") this.ctx = this.makeCtx();
    if (this.ctx.state === "suspended") void this.ctx.resume().catch(() => {});
    this.initWorklet();
  }

  private initWorklet() {
    if (this.closed || this.workletMode !== "init" || !this.ctx) return;
    const ctx = this.ctx;
    if (!ctx.audioWorklet || typeof AudioWorkletNode === "undefined") {
      this.workletMode = "fallback";
      return;
    }
    this.workletMode = "loading";
    void ctx.audioWorklet
      .addModule(WORKLET_PATH)
      .then(() => {
        if (this.closed || this.ctx !== ctx) return;
        const node = new AudioWorkletNode(ctx, "mobimux-pcm-playback", {
          numberOfInputs: 0,
          numberOfOutputs: 1,
          outputChannelCount: [1],
        });
        node.port.onmessage = (ev: MessageEvent<{ t?: string }>) => {
          if (this.closed) return;
          if (ev.data?.t === "ended") {
            this.stop();
            this.onFinish();
          }
        };
        node.connect(ctx.destination);
        this.playbackNode = node;
        this.workletMode = "ready";
        this.flushToWorklet();
      })
      .catch(() => {
        if (this.closed) return;
        this.workletMode = "fallback";
        this.pumpFallback();
        this.checkFallbackFinished();
      });
  }

  private flushToWorklet() {
    if (this.closed || !this.playbackNode) return;
    while (this.queue.length > 0) {
      const next = this.queue.shift()!;
      this.queuedSeconds = Math.max(0, this.queuedSeconds - next.duration);
      this.playbackNode.port.postMessage({ t: "chunk", pcm: next.pcm, rate: next.sampleRate }, [next.pcm.buffer]);
    }
    if (this.streamEnded) {
      this.playbackNode.port.postMessage({ t: "eos" });
    }
  }

  /** Queues one incoming base64 int16 PCM chunk for continuous gapless playback. */
  enqueue(pcm16B64: string, sampleRate: number) {
    if (this.closed) return;
    if (!Number.isFinite(sampleRate) || sampleRate < MIN_SAMPLE_RATE || sampleRate > MAX_SAMPLE_RATE) return;
    if (pcm16B64.length <= 0 || pcm16B64.length > MAX_INCOMING_B64_CHARS) return;
    const pcm = base64ToInt16(pcm16B64);
    if (!pcm.length) return;
    const duration = pcm.length / sampleRate;
    if (this.queuedSeconds + duration > MAX_READ_QUEUE_SECONDS) return;
    this._receivedAny = true;
    if (this.workletMode === "init") {
      this.unlock();
    }
    if (this.workletMode === "ready" && this.playbackNode) {
      if (this.ctx?.state === "suspended") void this.ctx.resume().catch(() => {});
      this.playbackNode.port.postMessage({ t: "chunk", pcm, rate: sampleRate }, [pcm.buffer]);
      return;
    }
    this.queue.push({ pcm, sampleRate, duration });
    this.queuedSeconds += duration;
    if (this.workletMode === "fallback") {
      this.pumpFallback();
    }
  }

  /** Marks that no more chunks will arrive; calls `onFinish` once all audio ends. */
  markEnded() {
    if (this.closed) return;
    this.streamEnded = true;
    if (this.workletMode === "ready" && this.playbackNode) {
      this.playbackNode.port.postMessage({ t: "eos" });
      return;
    }
    if (this.workletMode === "fallback") {
      this.pumpFallback();
      this.checkFallbackFinished();
    } else if (this.workletMode === "init") {
      this.stop();
      this.onFinish();
    }
  }

  private pumpFallback() {
    if (this.closed || !this.queue.length) return;
    if (!this.ctx || this.ctx.state === "closed") this.ctx = this.makeCtx();
    const ctx = this.ctx;
    if (ctx.state === "suspended") void ctx.resume().catch(() => {});
    while (this.activeSources.size < MAX_READ_SCHEDULED_SOURCES && this.queue.length > 0) {
      const next = this.queue.shift()!;
      this.queuedSeconds = Math.max(0, this.queuedSeconds - next.duration);
      const buf = ctx.createBuffer(1, next.pcm.length, next.sampleRate);
      const ch = buf.getChannelData(0);
      for (let i = 0; i < next.pcm.length; i++) ch[i] = next.pcm[i] / 32768;
      const startAt = Math.max(ctx.currentTime + 0.015, this.nextPlayAt);
      const node = ctx.createBufferSource();
      node.buffer = buf;
      node.connect(ctx.destination);
      this.nextPlayAt = startAt + buf.duration;
      this.activeSources.add(node);
      node.onended = () => {
        this.activeSources.delete(node);
        node.disconnect();
        this.pumpFallback();
        this.checkFallbackFinished();
      };
      node.start(startAt);
    }
  }

  private checkFallbackFinished() {
    if (this.closed || !this.streamEnded) return;
    if (this.activeSources.size > 0 || this.queue.length > 0) return;
    this.stop();
    this.onFinish();
  }

  /** Stops playback immediately and releases Web Audio resources without calling `onFinish`. */
  stop() {
    this.closed = true;
    this.queue = [];
    this.queuedSeconds = 0;
    if (this.playbackNode) {
      try {
        this.playbackNode.port.postMessage({ t: "clear" });
        this.playbackNode.disconnect();
      } catch {
        // ignore
      }
      this.playbackNode = null;
    }
    for (const node of this.activeSources) {
      node.onended = null;
      try {
        node.stop();
      } catch {
        // already stopped
      }
      node.disconnect();
    }
    this.activeSources.clear();
    this.nextPlayAt = 0;
    if (this.ctx) {
      void this.ctx.close().catch(() => {});
      this.ctx = null;
    }
  }
}

let previewCtx: AudioContext | null = null;
let previewSource: AudioBufferSourceNode | null = null;
let previewSeq = 0;

/** Creates and resumes the preview AudioContext inside a user tap so async clips play on mobile. */
export function unlockPreviewAudio() {
  if (!previewCtx || previewCtx.state === "closed") previewCtx = makeAudioContext();
  if (previewCtx.state === "suspended") void previewCtx.resume().catch(() => {});
}

/** Stops any playing Settings voice preview and releases its AudioContext. */
export function stopPcm16Preview() {
  previewSeq++;
  if (previewSource) {
    previewSource.onended = null;
    try {
      previewSource.stop();
    } catch {
      // ignore
    }
    previewSource.disconnect();
    previewSource = null;
  }
  if (previewCtx) {
    void previewCtx.close().catch(() => {});
    previewCtx = null;
  }
}

/** Plays a single short Settings preview clip, replacing any preview currently playing. */
export async function playPcm16Preview(pcm16B64: string, sampleRate: number): Promise<void> {
  if (!Number.isFinite(sampleRate) || sampleRate < MIN_SAMPLE_RATE || sampleRate > MAX_SAMPLE_RATE) return;
  const pcm = base64ToInt16(pcm16B64);
  if (!pcm.length) {
    stopPcm16Preview();
    return;
  }
  const mine = ++previewSeq;
  if (previewSource) {
    previewSource.onended = null;
    try {
      previewSource.stop();
    } catch {
      // ignore
    }
    previewSource.disconnect();
    previewSource = null;
  }
  if (!previewCtx || previewCtx.state === "closed") previewCtx = makeAudioContext();
  if (previewCtx.state === "suspended") await previewCtx.resume();
  if (mine !== previewSeq || !previewCtx) return;
  const buf = previewCtx.createBuffer(1, pcm.length, sampleRate);
  const ch = buf.getChannelData(0);
  for (let i = 0; i < pcm.length; i++) ch[i] = pcm[i] / 32768;
  const node = previewCtx.createBufferSource();
  node.buffer = buf;
  node.connect(previewCtx.destination);
  previewSource = node;
  node.onended = () => {
    node.disconnect();
    if (mine === previewSeq) stopPcm16Preview();
  };
  node.start();
}
