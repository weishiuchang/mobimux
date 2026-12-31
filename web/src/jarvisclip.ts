// The last half minute of Jarvis's sound, held in the page until the user saves it because
// something went wrong, and its way to mobimux.
import { downsampleTo16kPcm16, int16ToBase64 } from "./voiceaudio.js";

const RATE = 16_000;
const KEEP = 30 * RATE;
/** Bytes in one message; the relay and the server take up to 1 MiB, and live sound goes between. */
const PART_SAMPLES = 48_000;
const MAX_BUFFERED = 300_000;

/** From `at` samples on: whether Jarvis's voice was in the air, and whether Android was in a call. */
export interface SoundMark {
  at: number;
  over: boolean;
  call: boolean;
}

export interface SoundClip {
  mic: Int16Array;
  played: Int16Array;
  marks: SoundMark[];
}

export class RecentSound {
  private mic: Int16Array | null = null;
  private played: Int16Array | null = null;
  /** How many samples have come in since the last `clear`. */
  private count = 0;
  private marks: SoundMark[] = [];

  push(mic: Float32Array, played: Float32Array | null, rate: number, over: boolean, call: boolean): void {
    this.mic ??= new Int16Array(KEEP);
    this.played ??= new Int16Array(KEEP);
    const last = this.marks[this.marks.length - 1];
    if (!last || last.over !== over || last.call !== call) {
      this.marks.push({ at: this.count, over, call });
      const from = this.count - KEEP;
      while (this.marks.length > 1 && this.marks[1].at <= from) this.marks.shift();
    }
    const heard = downsampleTo16kPcm16(mic, rate);
    const sound = played && downsampleTo16kPcm16(played, rate);
    for (let i = 0; i < heard.length; i++) {
      const to = (this.count + i) % KEEP;
      this.mic[to] = heard[i];
      this.played[to] = sound ? sound[i] : 0;
    }
    this.count += heard.length;
  }

  /** A copy of what is held, oldest first, or null when there is nothing. */
  take(): SoundClip | null {
    if (!this.mic || !this.played || !this.count) return null;
    const n = Math.min(this.count, KEEP);
    const start = this.count - n;
    const line = (ring: Int16Array) => {
      const out = new Int16Array(n);
      const at = start % KEEP;
      const head = ring.subarray(at, Math.min(KEEP, at + n));
      out.set(head);
      out.set(ring.subarray(0, n - head.length), head.length);
      return out;
    };
    return {
      mic: line(this.mic),
      played: line(this.played),
      marks: this.marks.map((m) => ({ ...m, at: Math.max(0, m.at - start) })),
    };
  }

  clear(): void {
    this.mic = this.played = null;
    this.count = 0;
    this.marks = [];
  }
}

interface Channel {
  send(msg: object): void;
  buffered(): number;
}

/** Sends a clip in pieces, letting live sound through between them. */
export async function sendClip(conn: Channel, clip: SoundClip, about: object): Promise<void> {
  const id = Date.now();
  for (const sound of ["mic", "played"] as const) {
    for (let at = 0; at < clip[sound].length; at += PART_SAMPLES) {
      conn.send({ t: "jarvis_clip_part", id, sound, data: int16ToBase64(clip[sound].subarray(at, at + PART_SAMPLES)) });
      do await new Promise((ok) => setTimeout(ok, 20));
      while (conn.buffered() > MAX_BUFFERED);
    }
  }
  conn.send({ t: "jarvis_clip_save", id, about: { ...about, rate: RATE, marks: clip.marks } });
}
