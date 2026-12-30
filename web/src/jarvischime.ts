// Local Web Audio chimes for Jarvis mode: Star Trek-style communicator chirp, built-in presets,
// optional standby tone, and device-local custom audio clips (<= 256 KiB, <= 1.5 s).
// Chimes connect straight to `ctx.destination` via their own GainNode and never touch
// VoiceAudioTransport's `activeSources` or half-duplex mic gating so words spoken right after the
// wake word are never clipped.

import { voiceOutputDeviceId } from "./voiceaudio.js";

export type WakeSoundPreset = "star_trek" | "soft_bell" | "two_tone" | "off" | "custom";

export const MAX_CUSTOM_CHIME_BYTES = 256 * 1024;
export const MAX_CUSTOM_CHIME_SECS = 1.5;

const WAKE_SOUND_KEY = "mobimux.jarvis.wakeSound";
const SLEEP_SOUND_KEY = "mobimux.jarvis.sleepSound";
const IDB_NAME = "mobimux-jarvis";
const IDB_STORE = "clips";
const CUSTOM_CLIP_KEY = "wake";

const VALID_PRESETS = new Set<WakeSoundPreset>(["star_trek", "soft_bell", "two_tone", "off", "custom"]);

export const WAKE_SOUND_LABELS: { id: WakeSoundPreset; label: string }[] = [
  { id: "star_trek", label: "Star Trek chirp" },
  { id: "soft_bell", label: "Soft bell" },
  { id: "two_tone", label: "Two-tone" },
  { id: "custom", label: "Custom clip" },
  { id: "off", label: "Off" },
];

interface StoredClip {
  bytes: ArrayBuffer;
  name: string;
}

let cachedClipBytes: ArrayBuffer | null | undefined;
let cachedClipName: string | null = null;
let cachedDecodedFor: WeakMap<AudioContext, AudioBuffer> = new WeakMap();

export function wakeSoundPreset(): WakeSoundPreset {
  try {
    const raw = localStorage.getItem(WAKE_SOUND_KEY) as WakeSoundPreset | null;
    if (raw && VALID_PRESETS.has(raw)) return raw;
  } catch {
    // ignore storage errors
  }
  return "star_trek";
}

export function setWakeSoundPreset(preset: WakeSoundPreset): WakeSoundPreset {
  const next: WakeSoundPreset = VALID_PRESETS.has(preset) ? preset : "star_trek";
  try {
    localStorage.setItem(WAKE_SOUND_KEY, next);
  } catch {
    // ignore storage errors
  }
  return next;
}

export function sleepSoundEnabled(): boolean {
  try {
    return localStorage.getItem(SLEEP_SOUND_KEY) !== "0";
  } catch {
    return true;
  }
}

export function setSleepSoundEnabled(on: boolean): boolean {
  try {
    localStorage.setItem(SLEEP_SOUND_KEY, on ? "1" : "0");
  } catch {
    // ignore storage errors
  }
  return on;
}

function openClipDb(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    if (typeof indexedDB === "undefined") {
      reject(new Error("IndexedDB unavailable"));
      return;
    }
    const req = indexedDB.open(IDB_NAME, 1);
    req.onupgradeneeded = () => {
      const db = req.result;
      if (!db.objectStoreNames.contains(IDB_STORE)) db.createObjectStore(IDB_STORE);
    };
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error ?? new Error("Could not open chime storage"));
  });
}

async function readStoredClip(): Promise<StoredClip | null> {
  if (cachedClipBytes !== undefined) {
    return cachedClipBytes ? { bytes: cachedClipBytes, name: cachedClipName ?? "Custom clip" } : null;
  }
  try {
    const db = await openClipDb();
    const rec = await new Promise<StoredClip | null>((resolve, reject) => {
      const tx = db.transaction(IDB_STORE, "readonly");
      const req = tx.objectStore(IDB_STORE).get(CUSTOM_CLIP_KEY);
      req.onsuccess = () => resolve((req.result as StoredClip | undefined) ?? null);
      req.onerror = () => reject(req.error);
    });
    db.close();
    if (rec && rec.bytes instanceof ArrayBuffer && rec.bytes.byteLength > 0) {
      cachedClipBytes = rec.bytes;
      cachedClipName = rec.name || "Custom clip";
      return { bytes: rec.bytes, name: cachedClipName };
    }
  } catch {
    // ignore IndexedDB errors in private/restricted browsers
  }
  cachedClipBytes = null;
  cachedClipName = null;
  return null;
}

export async function customChimeName(): Promise<string | null> {
  const clip = await readStoredClip();
  return clip?.name ?? null;
}

function makeTempAudioContext(): AudioContext | null {
  if (typeof window === "undefined") return null;
  const Ctor =
    window.AudioContext ||
    (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
  if (!Ctor) return null;
  try {
    return new Ctor({ latencyHint: "interactive" });
  } catch {
    try {
      return new Ctor();
    } catch {
      return null;
    }
  }
}

/** Validates and saves a custom wake audio clip on this device (<= 256 KiB and <= 1.5 s). */
export async function saveCustomChime(file: File): Promise<string> {
  if (file.size <= 0 || file.size > MAX_CUSTOM_CHIME_BYTES) {
    throw new Error("Custom wake sound must be 256 KiB or smaller");
  }
  const bytes = await file.arrayBuffer();
  if (bytes.byteLength <= 0 || bytes.byteLength > MAX_CUSTOM_CHIME_BYTES) {
    throw new Error("Custom wake sound must be 256 KiB or smaller");
  }
  const ctx = makeTempAudioContext();
  if (!ctx) throw new Error("Web Audio is unavailable in this browser");
  try {
    const decoded = await ctx.decodeAudioData(bytes.slice(0));
    if (!Number.isFinite(decoded.duration) || decoded.duration <= 0 || decoded.duration > MAX_CUSTOM_CHIME_SECS) {
      throw new Error("Custom wake sound must be 1.5 seconds or shorter");
    }
  } catch (e) {
    if (e instanceof Error && e.message.includes("1.5 seconds")) throw e;
    throw new Error("Could not decode that audio file");
  } finally {
    void ctx.close().catch(() => {});
  }

  const name = file.name.trim().slice(0, 80) || "Custom clip";
  const db = await openClipDb();
  await new Promise<void>((resolve, reject) => {
    const tx = db.transaction(IDB_STORE, "readwrite");
    tx.objectStore(IDB_STORE).put({ bytes, name } satisfies StoredClip, CUSTOM_CLIP_KEY);
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error ?? new Error("Could not save custom wake sound"));
  });
  db.close();
  cachedClipBytes = bytes;
  cachedClipName = name;
  cachedDecodedFor = new WeakMap();
  return name;
}

export async function clearCustomChime(): Promise<void> {
  cachedClipBytes = null;
  cachedClipName = null;
  cachedDecodedFor = new WeakMap();
  try {
    const db = await openClipDb();
    await new Promise<void>((resolve, reject) => {
      const tx = db.transaction(IDB_STORE, "readwrite");
      tx.objectStore(IDB_STORE).delete(CUSTOM_CLIP_KEY);
      tx.oncomplete = () => resolve();
      tx.onerror = () => reject(tx.error);
    });
    db.close();
  } catch {
    // ignore storage errors
  }
}

/** The earliest time a tone can be set to start and still be ahead of the audio thread, which
 * renders up to `baseLatency` at a time. One that starts late skips its fade-in and clicks. */
function soon(ctx: AudioContext): number {
  return ctx.currentTime + (ctx.baseLatency || 0.02) + 0.01;
}

function scheduleTone(
  ctx: AudioContext,
  freq: number,
  startAt: number,
  duration: number,
  peakGain: number,
  type: OscillatorType = "sine",
  overtoneGain = 0,
) {
  const gain = ctx.createGain();
  const attack = Math.min(0.005, duration * 0.25);
  const release = Math.min(0.012, duration * 0.35);
  gain.gain.setValueAtTime(0.0001, startAt);
  gain.gain.linearRampToValueAtTime(peakGain, startAt + attack);
  gain.gain.setValueAtTime(peakGain, Math.max(startAt + attack, startAt + duration - release));
  gain.gain.exponentialRampToValueAtTime(0.0001, startAt + duration);
  gain.connect(ctx.destination);

  const osc = ctx.createOscillator();
  osc.type = type;
  osc.frequency.setValueAtTime(freq, startAt);
  osc.connect(gain);
  osc.onended = () => {
    osc.disconnect();
    gain.disconnect();
  };
  osc.start(startAt);
  osc.stop(startAt + duration + 0.01);

  if (overtoneGain > 0) {
    const subGain = ctx.createGain();
    subGain.gain.setValueAtTime(overtoneGain, startAt);
    subGain.connect(gain);
    const over = ctx.createOscillator();
    over.type = "triangle";
    over.frequency.setValueAtTime(freq * 2, startAt);
    over.connect(subGain);
    over.onended = () => {
      over.disconnect();
      subGain.disconnect();
    };
    over.start(startAt);
    over.stop(startAt + duration + 0.01);
  }
}

function playSynthWake(ctx: AudioContext, preset: Exclude<WakeSoundPreset, "off" | "custom">): number {
  const t = soon(ctx);
  if (preset === "star_trek") {
    // Crisp ~130 ms ascending two-note communicator chirp (D6 -> A6).
    scheduleTone(ctx, 1174.66, t, 0.06, 0.24, "sine", 0.18);
    scheduleTone(ctx, 1760.0, t + 0.062, 0.07, 0.26, "sine", 0.14);
    return 0.16;
  }
  if (preset === "soft_bell") {
    const gain = ctx.createGain();
    gain.gain.setValueAtTime(0.0001, t);
    gain.gain.linearRampToValueAtTime(0.22, t + 0.006);
    gain.gain.exponentialRampToValueAtTime(0.0001, t + 0.2);
    gain.connect(ctx.destination);
    const osc = ctx.createOscillator();
    osc.type = "sine";
    osc.frequency.setValueAtTime(880, t);
    osc.connect(gain);
    osc.onended = () => {
      osc.disconnect();
      gain.disconnect();
    };
    osc.start(t);
    osc.stop(t + 0.21);
    return 0.24;
  }
  // two_tone: E5 -> B5
  scheduleTone(ctx, 659.25, t, 0.065, 0.22, "sine", 0.08);
  scheduleTone(ctx, 987.77, t + 0.072, 0.075, 0.24, "sine", 0.08);
  return 0.18;
}

async function applySavedOutput(ctx: AudioContext): Promise<void> {
  const sinkCtx = ctx as AudioContext & { setSinkId?: (id: string) => Promise<void> };
  if (typeof sinkCtx.setSinkId !== "function") return;
  const sink = voiceOutputDeviceId();
  if (!sink) return;
  try {
    await sinkCtx.setSinkId(sink);
  } catch {
    // Saved output unavailable; stay on system default.
  }
}

/** Plays the configured wake chime on `sharedCtx` (or a temporary AudioContext for previews).
 * Never interacts with VoiceAudioTransport playback gating. */
export async function playWakeChime(
  sharedCtx?: AudioContext | null,
  overridePreset?: WakeSoundPreset,
): Promise<void> {
  const preset = overridePreset ?? wakeSoundPreset();
  if (preset === "off") return;

  const ownCtx = !sharedCtx;
  const ctx = sharedCtx ?? makeTempAudioContext();
  if (!ctx || ctx.state === "closed") return;
  if (ownCtx) await applySavedOutput(ctx);
  if (ctx.state === "suspended") {
    try {
      await ctx.resume();
    } catch {
      if (ownCtx) void ctx.close().catch(() => {});
      return;
    }
  }

  let cleanupDelayMs = 240;
  try {
    if (preset === "custom") {
      let buf = cachedDecodedFor.get(ctx);
      if (!buf) {
        const clip = await readStoredClip();
        if (clip) {
          buf = await ctx.decodeAudioData(clip.bytes.slice(0));
          cachedDecodedFor.set(ctx, buf);
        }
      }
      if (buf && (ctx.state as AudioContextState) !== "closed") {
        const gain = ctx.createGain();
        gain.gain.value = 0.85;
        gain.connect(ctx.destination);
        const src = ctx.createBufferSource();
        src.buffer = buf;
        src.connect(gain);
        src.onended = () => {
          src.disconnect();
          gain.disconnect();
          if (ownCtx) void ctx.close().catch(() => {});
        };
        src.start();
        return;
      }
      // Fall back cleanly to Star Trek chirp when no custom clip is stored on this device.
      cleanupDelayMs = Math.ceil(playSynthWake(ctx, "star_trek") * 1000) + 60;
    } else {
      cleanupDelayMs = Math.ceil(playSynthWake(ctx, preset) * 1000) + 60;
    }
  } catch {
    // ignore Web Audio decode/play errors
  }

  if (ownCtx) {
    window.setTimeout(() => void ctx.close().catch(() => {}), cleanupDelayMs);
  }
}

/** How long Jarvis may think before the "heard" pip says it is working on it. Most replies are
 * spoken sooner, and the voice then says so itself. */
export const HEARD_PIP_DELAY_MS = 750;

/** The "heard" pip of one thinking turn at a time, played only if the reply is slow. */
export class HeardPip {
  private timer: ReturnType<typeof setTimeout> | undefined;

  /** Starts the wait; `play` runs at its end unless `cancel` comes first. */
  wait(play: () => void) {
    this.cancel();
    this.timer = setTimeout(play, HEARD_PIP_DELAY_MS);
  }

  /** The reply is being spoken, or the turn is over. */
  cancel() {
    clearTimeout(this.timer);
  }
}

/** Plays the subtle single "heard" pip.
 * Follows the existing wake/sleep sound controls (silenced if Wake sound is Off or subtle tones
 * are unchecked) and connects straight to `ctx.destination` without mic gating. */
export function playHeardPip(sharedCtx?: AudioContext | null): void {
  if (wakeSoundPreset() === "off" || !sleepSoundEnabled()) return;
  const ownCtx = !sharedCtx;
  const ctx = sharedCtx ?? makeTempAudioContext();
  if (!ctx || ctx.state === "closed") return;
  const run = () => {
    if ((ctx.state as AudioContextState) === "closed") return;
    const t = soon(ctx);
    scheduleTone(ctx, 740.0, t, 0.045, 0.12, "sine", 0.03);
    if (ownCtx) window.setTimeout(() => void ctx.close().catch(() => {}), 140);
  };
  const start = () => {
    if ((ctx.state as AudioContextState) === "closed") return;
    if (ctx.state === "suspended") {
      void ctx.resume().then(run).catch(() => {
        if (ownCtx) void ctx.close().catch(() => {});
      });
    } else {
      run();
    }
  };
  if (ownCtx) void applySavedOutput(ctx).then(start);
  else start();
}

/** Plays the subtle descending standby tone when returning to Standby (if enabled on this device). */
export function playStandbyTone(sharedCtx?: AudioContext | null, force = false): void {
  if (!force && !sleepSoundEnabled()) return;
  const ownCtx = !sharedCtx;
  const ctx = sharedCtx ?? makeTempAudioContext();
  if (!ctx || ctx.state === "closed") return;
  const run = () => {
    if ((ctx.state as AudioContextState) === "closed") return;
    const t = soon(ctx);
    scheduleTone(ctx, 880.0, t, 0.05, 0.13, "sine", 0.06);
    scheduleTone(ctx, 587.33, t + 0.052, 0.06, 0.12, "sine", 0.04);
    if (ownCtx) window.setTimeout(() => void ctx.close().catch(() => {}), 220);
  };
  const start = () => {
    if ((ctx.state as AudioContextState) === "closed") return;
    if (ctx.state === "suspended") {
      void ctx.resume().then(run).catch(() => {
        if (ownCtx) void ctx.close().catch(() => {});
      });
    } else {
      run();
    }
  };
  if (ownCtx) void applySavedOutput(ctx).then(start);
  else start();
}
