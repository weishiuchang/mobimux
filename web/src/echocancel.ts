// Acoustic echo cancellation for Jarvis: takes his own voice, as the microphone hears it from the
// speaker, back out of the microphone's sound. It needs the exact samples being played, so it can
// cancel only what this page plays.

/** Samples in one block (16 ms at 16 kHz). */
const BLOCK = 256;
const FFT = BLOCK * 2;
const BINS = BLOCK + 1;
/** Blocks of played sound the filter covers: 320 ms, for the room. The speaker's own lag is taken
 * out before. */
const PARTS = 20;
/** How much of the learned echo path is trusted from one block to the next: less follows what is
 * left of a drifting lag, more cancels deeper. */
const KEEP = 0.99;
/** Echo path blocks whose circular part is removed after each block, in turn. */
const CONSTRAIN_PER_BLOCK = 4;

/** In-place complex FFT of a fixed power of two of points; `sign` is -1 forward, 1 inverse
 * (unscaled). */
class Fourier {
  private readonly cos: Float64Array;
  private readonly sin: Float64Array;
  private readonly rev: Uint16Array;

  constructor(private readonly n: number) {
    this.cos = Float64Array.from({ length: n / 2 }, (_, i) => Math.cos((2 * Math.PI * i) / n));
    this.sin = Float64Array.from({ length: n / 2 }, (_, i) => Math.sin((2 * Math.PI * i) / n));
    const bits = Math.log2(n);
    this.rev = Uint16Array.from({ length: n }, (_, i) => {
      let r = 0;
      for (let b = 0; b < bits; b++) if (i & (1 << b)) r |= 1 << (bits - 1 - b);
      return r;
    });
  }

  run(re: Float64Array, im: Float64Array, sign: 1 | -1): void {
    const { n, cos, sin, rev } = this;
    for (let i = 0; i < n; i++) {
      const j = rev[i];
      if (j > i) {
        const a = re[i];
        re[i] = re[j];
        re[j] = a;
        const b = im[i];
        im[i] = im[j];
        im[j] = b;
      }
    }
    for (let size = 2; size <= n; size <<= 1) {
      const half = size >> 1;
      const step = n / size;
      for (let at = 0; at < n; at += size) {
        for (let k = 0, t = 0; k < half; k++, t += step) {
          const wr = cos[t];
          const wi = sign * sin[t];
          const p = at + k;
          const q = p + half;
          const xr = re[q] * wr - im[q] * wi;
          const xi = re[q] * wi + im[q] * wr;
          re[q] = re[p] - xr;
          im[q] = im[p] - xi;
          re[p] += xr;
          im[p] += xi;
        }
      }
    }
  }
}

const blockFourier = new Fourier(FFT);
const fft = (re: Float64Array, im: Float64Array, sign: 1 | -1) => blockFourier.run(re, im, sign);

/** Learns the path from the speaker to the microphone and subtracts the echo it predicts.
 *
 * A partitioned-block frequency-domain Kalman filter: how fast each frequency learns follows from
 * how sure it already is and how much else the microphone hears, so someone talking over Jarvis
 * neither spoils what was learned nor needs detecting. */
class EchoCanceller {
  private readonly xr = new Float64Array(PARTS * BINS);
  private readonly xi = new Float64Array(PARTS * BINS);
  private readonly wr = new Float64Array(PARTS * BINS);
  private readonly wi = new Float64Array(PARTS * BINS);
  private readonly cov = new Float64Array(PARTS * BINS);
  private readonly noise = new Float64Array(BINS);
  private readonly prevRef = new Float64Array(BLOCK);
  private readonly re = new Float64Array(FFT);
  private readonly im = new Float64Array(FFT);
  private readonly expected = new Float64Array(BINS);
  private newest = 0;
  private toConstrain = 0;

  constructor() {
    this.reset();
  }

  /** Forgets the learned echo path, for a new speaker. */
  reset(): void {
    this.wr.fill(0);
    this.wi.fill(0);
    this.cov.fill(1);
    this.noise.fill(1e-3);
    this.toConstrain = 0;
    this.rest();
  }

  /** Forgets what was played, for after a silence, but not the learned echo path. */
  rest(): void {
    this.xr.fill(0);
    this.xi.fill(0);
    this.prevRef.fill(0);
    this.newest = 0;
  }

  /** Takes one block from the microphone and what was played meanwhile, and writes the microphone
   * without the echo to `out`, and the echo to `echo`. All hold `BLOCK` samples. */
  process(mic: Float32Array, ref: Float32Array, out: Float32Array, echo: Float32Array): void {
    const { re, im, xr, xi, wr, wi, cov, noise } = this;
    this.newest = (this.newest + PARTS - 1) % PARTS;
    const head = this.newest * BINS;
    im.fill(0);
    re.set(this.prevRef, 0);
    for (let i = 0; i < BLOCK; i++) re[BLOCK + i] = this.prevRef[i] = ref[i];
    fft(re, im, -1);
    for (let k = 0; k < BINS; k++) {
      xr[head + k] = re[k];
      xi[head + k] = im[k];
    }

    re.fill(0);
    im.fill(0);
    for (let p = 0; p < PARTS; p++) {
      const x = ((this.newest + p) % PARTS) * BINS;
      const w = p * BINS;
      for (let k = 0; k < BINS; k++) {
        re[k] += wr[w + k] * xr[x + k] - wi[w + k] * xi[x + k];
        im[k] += wr[w + k] * xi[x + k] + wi[w + k] * xr[x + k];
      }
    }
    this.mirror();
    fft(re, im, 1);
    for (let i = 0; i < BLOCK; i++) {
      const y = re[BLOCK + i] / FFT;
      echo[i] = y;
      out[i] = mic[i] - y;
    }

    re.fill(0, 0, BLOCK);
    im.fill(0);
    for (let i = 0; i < BLOCK; i++) re[BLOCK + i] = out[i];
    fft(re, im, -1);
    const keep = KEEP * KEEP;
    const { expected } = this;
    for (let k = 0; k < BINS; k++) {
      noise[k] = 0.7 * noise[k] + 0.3 * (re[k] * re[k] + im[k] * im[k]);
      expected[k] = 2 * noise[k] + 1e-9;
    }
    for (let p = 0; p < PARTS; p++) {
      const x = ((this.newest + p) % PARTS) * BINS;
      const w = p * BINS;
      for (let k = 0; k < BINS; k++) expected[k] += cov[w + k] * (xr[x + k] * xr[x + k] + xi[x + k] * xi[x + k]);
    }
    for (let p = 0; p < PARTS; p++) {
      const x = ((this.newest + p) % PARTS) * BINS;
      const w = p * BINS;
      for (let k = 0; k < BINS; k++) {
        const pr = xr[x + k];
        const pi = xi[x + k];
        const gain = cov[w + k] / expected[k];
        const r = (wr[w + k] += gain * (pr * re[k] + pi * im[k]));
        const i = (wi[w + k] += gain * (pr * im[k] - pi * re[k]));
        cov[w + k] = keep * (1 - 0.5 * gain * (pr * pr + pi * pi)) * cov[w + k] + (1 - keep) * (r * r + i * i);
      }
    }
    for (let n = 0; n < CONSTRAIN_PER_BLOCK; n++) {
      this.constrain(this.toConstrain * BINS);
      this.toConstrain = (this.toConstrain + 1) % PARTS;
    }
  }

  /** Fills the upper half of the scratch spectrum, as a real signal has it. */
  private mirror(): void {
    for (let k = 1; k < BLOCK; k++) {
      this.re[FFT - k] = this.re[k];
      this.im[FFT - k] = -this.im[k];
    }
    this.im[0] = this.im[BLOCK] = 0;
  }

  /** Keeps one block of the echo path to `BLOCK` samples, which block convolution needs. */
  private constrain(w: number): void {
    const { re, im, wr, wi } = this;
    for (let k = 0; k < BINS; k++) {
      re[k] = wr[w + k];
      im[k] = wi[w + k];
    }
    this.mirror();
    fft(re, im, 1);
    for (let i = 0; i < BLOCK; i++) re[i] /= FFT;
    re.fill(0, BLOCK);
    im.fill(0);
    fft(re, im, -1);
    for (let k = 0; k < BINS; k++) {
      wr[w + k] = re[k];
      wi[w + k] = im[k];
    }
  }
}

/** Samples the lag is measured over (0.5 s), and how often: every so many blocks. */
const SPAN = 8192;
const MEASURE_EVERY = 16;
/** The same until the lag is confirmed. */
const CONFIRM_EVERY = 4;
/** How far either side of where it is expected the echo is looked for (64 ms). */
const REACH = 1024;
/** The same where nothing is known yet: over 1 s, for an echo up to 2 s late, four times a second. */
const WIDE_SPAN = 16384;
const WIDE_REACH = 16384;
const WIDE_EVERY = 16;
/** Failures to find the echo where it was, before it is looked for everywhere. */
const GIVE_UP = 24;
/** How far the best match must stand out from the average one, and by how much one measurement is
 * enough; else two must agree. By chance it is under 6.5 near the lag, 9 among all lags, and more
 * only while little has been heard yet. */
const MATCH = 7;
const CERTAIN = 9;
const WIDE_MATCH = 10;
const WIDE_CERTAIN = 25;
/** How far apart two that agree may be, in samples (2 ms). */
const AGREE = 32;
/** How much a measurement is off, in samples: at first, and once drift no longer blurs it. */
const MATCH_ERROR = 3;
const STEADY_ERROR = 1;
/** How fast the drift itself changes: the variance each block adds. */
const DRIFT_CHANGE = 2e-5;
/** Measurements elsewhere, in a row and agreeing, that mean the lag has jumped. */
const JUMPED = 3;
/** Samples of the filter kept before the lag found (20 ms). */
const LEAD = 320;
/** Played samples kept: 4 s. */
const PAST = 65536;
/** Samples either side that go into reading between two samples. */
const NEAR = 8;

/** Finds what was played in what the microphone heard, over the last `span` samples, up to `reach`
 * either side of the lag expected. */
class Search {
  private readonly fourier: Fourier;
  private readonly re: Float64Array;
  private readonly im: Float64Array;
  private readonly found: Float64Array;
  /** How far the last match stood out. */
  strength = 0;

  constructor(
    private readonly span: number,
    private readonly reach: number,
  ) {
    const n = 2 ** Math.ceil(Math.log2(span + 2 * reach));
    this.fourier = new Fourier(n);
    this.re = new Float64Array(n);
    this.im = new Float64Array(n);
    this.found = new Float64Array(2 * reach + 1);
  }

  /** Returns the lag in samples, or NaN if nothing stands out. `mic` and `ref` are rings of `PAST`
   * samples whose oldest is at `at`. */
  find(mic: Float32Array, ref: Float32Array, at: number, about: number): number {
    const { fourier, re, im, found, span, reach } = this;
    const n = re.length;
    const first = Math.max(0, Math.round(about) - reach);
    const last = first + 2 * reach;
    re.fill(0);
    im.fill(0);
    for (let i = 0; i < span; i++) re[i] = mic[(at - span + i + PAST) % PAST];
    let loud = 0;
    for (let i = 0, j = at - span - last + 2 * PAST; i < span + 2 * reach; i++) {
      im[i] = ref[(j + i) % PAST];
      loud += im[i] * im[i];
    }
    if (loud < 10 * QUIET_REF * span) return NaN;
    // Both are real, so one transform does for the two. Only their phases are compared.
    fourier.run(re, im, -1);
    const from = Math.round((300 * n) / ECHO_RATE);
    const to = Math.round((5000 * n) / ECHO_RATE);
    for (let k = 1; k <= n / 2; k++) {
      const m = n - k;
      const ar = re[k] + re[m];
      const ai = im[k] - im[m];
      const br = im[k] + im[m];
      const bi = re[m] - re[k];
      const pr = ar * br + ai * bi;
      const pi = ar * bi - ai * br;
      const size = k >= from && k <= to ? Math.sqrt(pr * pr + pi * pi) + 1e-12 : Infinity;
      re[k] = pr / size;
      im[k] = pi / size;
      re[m] = im[m] = 0;
    }
    re[0] = im[0] = 0;
    fourier.run(re, im, 1);
    let best = 0;
    let total = 0;
    for (let i = 0; i <= 2 * reach; i++) {
      // The size of the analytic signal: the peak stands out whatever its phase.
      total += found[i] = Math.sqrt(re[i] * re[i] + im[i] * im[i]);
      if (found[i] > found[best]) best = i;
    }
    this.strength = (found[best] * (2 * reach + 1)) / (total + 1e-12);
    if (this.strength < MATCH || best === 0 || best === 2 * reach) return NaN;
    const a = found[best - 1];
    const c = found[best + 1];
    return last - best - (c - a) / (2 * (2 * found[best] - a - c));
  }

}

/** Follows the lag of a speaker whose clock runs apart from the microphone's: Bluetooth ones drift
 * by a millisecond each second, either way, which is enough to undo the filter. It gives what was
 * played as if it had been played without that lag. */
class LagTracker {
  private readonly near = new Search(SPAN, REACH);
  /** Made when first needed, and dropped once the lag is known. */
  private wide: Search | null = null;
  private readonly ref = new Float32Array(PAST);
  private readonly mic = new Float32Array(PAST);
  private at = 0;
  private blocks = 0;
  /** In samples, and samples per block; NaN for unknown. */
  private lag = NaN;
  private drift = 0;
  private used = 0;
  /** What was given out, a ring like `ref`, and the lag used for each of its blocks. */
  private readonly given = new Float32Array(PAST);
  private readonly usedFor = new Float64Array(PAST / BLOCK);
  /** Blocks given out since the lag was found. */
  private steady = 0;
  private known = false;
  /** How unsure `lag` and `drift` are. */
  private p00 = 0;
  private p01 = 0;
  private p11 = 0;
  private misses = 0;
  /** Measurements since the last silence that have not confirmed the lag. */
  private lost = 0;
  private missedAt = NaN;

  /** The lag in samples; NaN until found. */
  get value(): number {
    return this.lag;
  }

  /** Says where to look first, in samples. */
  expect(lag: number): void {
    this.lag = lag;
  }

  /** Whether the lag is right for what is playing now. */
  get sure(): boolean {
    return this.known;
  }

  reset(): void {
    this.lag = NaN;
    this.rest();
  }

  /** For after a silence: the lag is still about right, but has drifted meanwhile. */
  rest(): void {
    this.ref.fill(0);
    this.mic.fill(0);
    this.blocks = this.misses = this.lost = 0;
    this.known = false;
    this.drift = 0;
    this.missedAt = NaN;
  }

  /** Takes one block of each, and writes what was played, moved to where its echo is, to `due`.
   * Returns true when the lag jumped, so that what was learned at the last one is no use. */
  process(mic: Float32Array, ref: Float32Array, due: Float32Array): boolean {
    this.mic.set(mic, this.at);
    this.ref.set(ref, this.at);
    this.at = (this.at + BLOCK) % PAST;
    this.blocks++;
    let jumped = false;
    if (this.known) {
      this.lag += this.drift;
      this.p00 += 2 * this.p01 + this.p11;
      this.p01 += this.p11;
      this.p11 += DRIFT_CHANGE;
    }
    if (Number.isNaN(this.lag)) {
      if (this.blocks >= WIDE_SPAN / BLOCK && this.blocks % WIDE_EVERY === 0) {
        this.wide ??= new Search(WIDE_SPAN, WIDE_REACH);
        const found = this.wide.find(this.mic, this.ref, this.at, WIDE_REACH);
        const agrees = Math.abs(found - this.missedAt) < AGREE;
        this.missedAt = this.wide.strength >= WIDE_MATCH ? found : NaN;
        if (this.wide.strength >= WIDE_CERTAIN || (agrees && this.wide.strength >= WIDE_MATCH)) this.lag = found;
        if (!Number.isNaN(this.lag)) {
          this.settle(this.lag);
          this.wide = null;
          jumped = true;
        }
      }
    } else if (this.blocks >= SPAN / BLOCK && this.blocks % (this.known ? MEASURE_EVERY : CONFIRM_EVERY) === 0) {
      const measured = this.measure();
      jumped = this.correct(measured);
      if (!this.known && ++this.lost >= GIVE_UP) {
        this.lag = NaN;
        this.lost = 0;
      }
    }
    if (this.known) this.read(due);
    else due.fill(0);
    this.steady = this.known && !jumped ? this.steady + 1 : 0;
    const from = (this.at + PAST - BLOCK) % PAST;
    this.given.set(due, from);
    this.usedFor[from / BLOCK] = this.used;
    return jumped;
  }

  /** Measures the lag about the middle of the last `SPAN` samples. Once it is followed, what was
   * given out is compared rather than what was played: drift blurs the match otherwise. */
  private measure(): number {
    const blocks = SPAN / BLOCK;
    if (this.steady <= blocks) return this.near.find(this.mic, this.ref, this.at, this.lag - (this.drift * blocks) / 2);
    // This block is not given out yet, so look at those before it.
    const end = (this.at + PAST - BLOCK) % PAST;
    const off = this.near.find(this.mic, this.given, end, LEAD) - LEAD;
    const middle = this.usedFor[(end / BLOCK + PAST / BLOCK - blocks / 2) % (PAST / BLOCK)];
    return middle + off + this.drift;
  }

  /** Takes in a measurement, which is about the middle of the last `SPAN` samples. */
  private correct(measured: number): boolean {
    if (Number.isNaN(measured)) return false;
    const back = SPAN / BLOCK / 2;
    if (this.known) {
      const off = measured - (this.lag - back * this.drift);
      const c0 = this.p00 - back * this.p01;
      const c1 = this.p01 - back * this.p11;
      const spread = c0 - back * c1 + (this.steady > SPAN / BLOCK ? STEADY_ERROR : MATCH_ERROR) ** 2;
      if (off * off < 16 * spread + 64) {
        const g0 = c0 / spread;
        const g1 = c1 / spread;
        this.lag += g0 * off;
        this.drift += g1 * off;
        this.p00 -= g0 * c0;
        this.p01 -= g0 * c1;
        this.p11 -= g1 * c1;
        this.misses = 0;
        return false;
      }
    }
    this.misses = Math.abs(measured - this.missedAt) < AGREE ? this.misses + 1 : 1;
    this.missedAt = measured;
    if (this.misses < (this.known ? JUMPED : this.near.strength >= CERTAIN ? 1 : 2)) return false;
    const jumped = this.known;
    this.settle(measured);
    return jumped;
  }

  /** Follows the lag from here on. */
  private settle(lag: number): void {
    this.lag = this.used = lag;
    this.drift = this.misses = 0;
    this.p00 = MATCH_ERROR ** 2;
    this.p01 = 0;
    this.p11 = 0.1;
    this.known = true;
  }

  /** Reads the block due now, between samples where the lag falls between them. */
  private read(due: Float32Array): void {
    const was = this.used;
    // Corrections are spread out, as a sudden one would be heard as an echo again.
    this.used += this.drift + (this.lag - this.used) / 8;
    for (let i = 0; i < BLOCK; i++) {
      const behind = Math.max(0, was + ((this.used - was) * (i + 1)) / BLOCK - LEAD);
      const at = this.at - BLOCK + i - behind + PAST;
      if (behind < NEAR) {
        due[i] = this.ref[Math.round(at) % PAST];
        continue;
      }
      const whole = Math.floor(at);
      const part = at - whole;
      const wave = Math.sin(Math.PI * part) / Math.PI;
      let sum = 0;
      for (let d = 1 - NEAR; d <= NEAR; d++) {
        const u = part - d;
        const w = Math.cos((Math.PI * u) / (2 * NEAR + 2));
        const sinc = Math.abs(u) < 1e-6 ? 1 : ((d & 1 ? -1 : 1) * wave) / u;
        sum += this.ref[(whole + d + PAST) % PAST] * sinc * w * w;
      }
      due[i] = sum;
    }
  }
}

const WINDOW = new Float64Array(FFT);
for (let i = 0; i < FFT; i++) WINDOW[i] = Math.sin((Math.PI * (i + 0.5)) / FFT);

/** How far the suppressor turns down past what it takes the leftover echo to be. */
const SUPPRESS_OVER = 1.5;
/** The least it leaves of any frequency. */
const SUPPRESS_FLOOR = 0.1;
/** How fast its idea of the leftover echo may grow, per block. */
const LEAK_RISE = 1.01;

/** Turns down what is left of the echo, frequency by frequency, where little else is heard. */
class EchoSuppressor {
  private readonly leak = new Float64Array(BINS).fill(0.3);
  private readonly sy = new Float64Array(BINS);
  private readonly se = new Float64Array(BINS);
  private readonly gain = new Float64Array(BINS).fill(1);
  private readonly inPrev = new Float64Array(BLOCK);
  private readonly echoPrev = new Float64Array(BLOCK);
  private readonly tail = new Float64Array(BLOCK);
  private readonly re = new Float64Array(FFT);
  private readonly im = new Float64Array(FFT);
  private readonly xr = new Float64Array(BINS);
  private readonly xi = new Float64Array(BINS);

  /** Forgets the sound before, for after a silence, but not how much echo gets through. */
  rest(): void {
    this.inPrev.fill(0);
    this.echoPrev.fill(0);
    this.tail.fill(0);
    this.sy.fill(0);
    this.se.fill(0);
    this.gain.fill(1);
  }

  /** Replaces `x`, one block, with the block before it, suppressed. */
  process(x: Float32Array, echo: Float32Array): void {
    const { re, im, xr, xi } = this;
    // Both are real, so one transform does for the two.
    for (let i = 0; i < BLOCK; i++) {
      re[i] = this.inPrev[i] * WINDOW[i];
      im[i] = this.echoPrev[i] * WINDOW[i];
      re[BLOCK + i] = x[i] * WINDOW[BLOCK + i];
      im[BLOCK + i] = echo[i] * WINDOW[BLOCK + i];
      this.inPrev[i] = x[i];
      this.echoPrev[i] = echo[i];
    }
    fft(re, im, -1);
    for (let k = 0; k < BINS; k++) {
      const n = (FFT - k) % FFT;
      const er = (re[k] + re[n]) / 2;
      const ei = (im[k] - im[n]) / 2;
      const yr = (im[k] + im[n]) / 2;
      const yi = (re[n] - re[k]) / 2;
      xr[k] = er;
      xi[k] = ei;
      this.se[k] = 0.5 * this.se[k] + 0.5 * (er * er + ei * ei);
      // An echo dies away in the room, so what was just predicted still counts.
      this.sy[k] = Math.max(0.75 * this.sy[k], 0.5 * this.sy[k] + 0.5 * (yr * yr + yi * yi));
      if (this.sy[k] > 1e-5) {
        const now = this.se[k] / this.sy[k];
        this.leak[k] = now < this.leak[k] ? this.leak[k] + 0.1 * (now - this.leak[k]) : Math.min(1, this.leak[k] * LEAK_RISE);
      }
      const want = Math.max(SUPPRESS_FLOOR, 1 - (SUPPRESS_OVER * this.leak[k] * this.sy[k]) / (this.se[k] + 1e-12));
      this.gain[k] = want > this.gain[k] ? 0.5 * this.gain[k] + 0.5 * want : 0.3 * this.gain[k] + 0.7 * want;
    }
    for (let k = 0; k < BINS; k++) {
      re[k] = xr[k] * this.gain[k];
      im[k] = xi[k] * this.gain[k];
    }
    im[0] = im[BLOCK] = 0;
    for (let k = 1; k < BLOCK; k++) {
      re[FFT - k] = re[k];
      im[FFT - k] = -im[k];
    }
    fft(re, im, 1);
    for (let i = 0; i < BLOCK; i++) {
      x[i] = this.tail[i] + (re[i] / FFT) * WINDOW[i];
      this.tail[i] = (re[BLOCK + i] / FFT) * WINDOW[BLOCK + i];
    }
  }
}

/** The canceller's sample rate. */
export const ECHO_RATE = 16000;

/** Brings sound down to `ECHO_RATE` without folding the frequencies above into those below. */
class Decimator {
  private readonly taps: Float64Array;
  private readonly past: Float64Array;
  private at = 0;
  private phase = 0;

  constructor(private readonly ratio: number) {
    const half = 8 * ratio;
    this.taps = new Float64Array(2 * half + 1);
    this.past = new Float64Array(this.taps.length);
    let sum = 0;
    for (let i = -half; i <= half; i++) {
      const x = (0.9 * i) / ratio;
      const sinc = i === 0 ? 1 : Math.sin(Math.PI * x) / (Math.PI * x);
      sum += this.taps[i + half] = sinc * (0.5 + 0.5 * Math.cos((Math.PI * i) / (half + 1)));
    }
    for (let i = 0; i < this.taps.length; i++) this.taps[i] /= sum;
  }

  rest(): void {
    this.past.fill(0);
    this.phase = 0;
  }

  /** Takes one sample; returns one at `ECHO_RATE` when due, else null. */
  push(sample: number): number | null {
    const { taps, past } = this;
    past[this.at] = sample;
    this.at = this.at + 1 === past.length ? 0 : this.at + 1;
    if (++this.phase < this.ratio) return null;
    this.phase = 0;
    let sum = 0;
    for (let i = 0, j = this.at; i < taps.length; i++) {
      sum += taps[i] * past[j];
      j = j + 1 === past.length ? 0 : j + 1;
    }
    return sum;
  }
}

/** Mean square under which a block of played sound counts as silence (-60 dBFS). */
const QUIET_REF = 1e-6;
/** Weight of the newest block in the levels compared: about a quarter of a second. */
const LEVEL_STEP = 0.06;
/** The echo dropping this much (5 dB) for this many more blocks than not (0.3 s) makes the cleaned
 * sound the better one. */
const GOOD_DROP = 3;
const GOOD_BLOCKS = 19;
/** Under this drop (3 dB) for this many blocks (4 s) it no longer is. It is long because someone
 * talking over Jarvis hides the drop just as well. */
const POOR_DROP = 2;
const POOR_BLOCKS = 250;
/** The canceller adding sound, this much for this many blocks (0.5 s), means that the echo path
 * changed, and it starts over. */
const WORSE = 1.25;
const WORSE_BLOCKS = 31;
/** Someone talks over Jarvis when the microphone hears more than what is played by this much
 * (-3 dB), or than its usual echo by `TALK_MARGIN` (11 dB) on a loud speaker, and at least
 * `TALK_FLOOR` (-36 dBFS), for `TALK_BLOCKS` (32 ms). Once the echo is taken out, what is left
 * counts from less: `CLEAN_OVER` (-9 dB), or `CLEAN_MARGIN` (2.5 dB).
 * Lowering his voice for nothing costs less than not lowering it for someone. */
const TALK_OVER = 0.5;
const TALK_MARGIN = 12;
const CLEAN_OVER = 0.12;
const CLEAN_MARGIN = 1.8;
const TALK_FLOOR = 2.5e-4;
const TALK_BLOCKS = 2;
/** What is played counts for a while after, as the room rings on: 20 dB less each second. */
const RING_KEEP = 0.93;
/** They still do for this long after (1.5 s), so between tries too; but no longer than `TALK_MAX`
 * (10 s) at a stretch, as it may be a television. */
const TALK_HOLD = 94;
const TALK_MAX = 625;

/** What one stretch of playing showed, for the log. */
export interface EchoReport {
  playedMs: number;
  /** From the first sound played until the cleaned sound was the better one; -1 for never. */
  cleanedMs: number;
  /** How late the echo comes; -1 when not found. */
  delayMs: number;
  /** The most the echo dropped, and how loud the microphone was then. */
  removedDb: number;
  micDb: number;
  /** How often someone was heard talking over it. */
  talks: number;
}

/** Takes Jarvis's own voice out of the microphone's sound, and tells by `better` whether that works
 * well enough to use the result instead. */
export class EchoRemover {
  private readonly tracker = new LagTracker();
  private readonly canceller = new EchoCanceller();
  private readonly suppressor = new EchoSuppressor();
  private readonly micIn: Decimator;
  private readonly refIn: Decimator;
  private readonly mic = new Float32Array(BLOCK);
  private readonly ref = new Float32Array(BLOCK);
  private readonly echo = new Float32Array(BLOCK);
  private readonly due = new Float32Array(BLOCK);
  private playedBlocks = 0;
  private cleanedAt = -1;
  private bestDrop = 1;
  private bestMic = 0;
  private fill = 0;
  private micLevel = 0;
  private outLevel = 0;
  private good = 0;
  private poor = 0;
  private worse = 0;
  private works = false;
  /** It has worked with the echo path now learned. */
  private trained = false;
  private tracked = false;
  /** Power of the echo for that of the sound played. */
  private path = 0;
  private ringing = 0;
  private loud = 0;
  private sinceTalk = TALK_HOLD;
  private talkedFor = 0;
  private talks = 0;

  /** Whether sound at `sampleRate` can be cancelled: a whole multiple of `ECHO_RATE`. */
  static supports(sampleRate: number): boolean {
    return sampleRate >= ECHO_RATE && sampleRate <= 6 * ECHO_RATE && sampleRate % ECHO_RATE === 0;
  }

  /** `delay` is the speaker's lag when last measured, in seconds, or 0. */
  constructor(sampleRate: number, delay = 0) {
    if (delay > 0) this.tracker.expect(delay * ECHO_RATE);
    this.micIn = new Decimator(sampleRate / ECHO_RATE);
    this.refIn = new Decimator(sampleRate / ECHO_RATE);
  }

  get better(): boolean {
    return this.works;
  }

  /** Whether someone is talking over what is played. Known once the lag is. */
  get talking(): boolean {
    return this.sinceTalk < TALK_HOLD && this.talkedFor <= TALK_MAX;
  }

  /** How long after playing it a sound comes back, in seconds; 0 until measured. */
  get delay(): number {
    return (this.tracker.value || 0) / ECHO_RATE;
  }

  /** What was seen since the last `rest()`. */
  get report(): EchoReport {
    const ms = (blocks: number) => (blocks < 0 ? -1 : Math.round((blocks * BLOCK * 1000) / ECHO_RATE));
    const db = (ratio: number) => Math.round(10 * Math.log10(ratio + 1e-12));
    return {
      playedMs: ms(this.playedBlocks),
      cleanedMs: ms(this.cleanedAt),
      delayMs: this.delay ? Math.round(this.delay * 1000) : -1,
      removedDb: db(this.bestDrop),
      micDb: db(this.bestMic),
      talks: this.talks,
    };
  }

  /** Forgets the echo path, for another speaker. */
  reset(): void {
    this.tracker.reset();
    this.canceller.reset();
    this.trained = false;
    this.path = 0;
    this.rest();
  }

  /** Ends one stretch of playing. The echo path is kept, and shown to be right again next time. */
  rest(): void {
    this.tracker.rest();
    this.canceller.rest();
    this.suppressor.rest();
    this.playedBlocks = 0;
    this.cleanedAt = -1;
    this.bestDrop = 1;
    this.bestMic = 0;
    this.micIn.rest();
    this.refIn.rest();
    this.fill = 0;
    this.micLevel = this.outLevel = 0;
    this.good = this.poor = this.worse = 0;
    this.tracked = false;
    this.works = false;
    this.ringing = this.loud = this.talkedFor = this.talks = 0;
    this.sinceTalk = TALK_HOLD;
  }

  /** Takes what the microphone heard and what was played meanwhile (null for nothing), and returns
   * the microphone without the echo, at `ECHO_RATE`, in whole blocks. */
  process(mic: Float32Array, ref: Float32Array | null): Float32Array {
    const out = new Float32Array(Math.ceil(mic.length / BLOCK + 1) * BLOCK);
    let written = 0;
    for (let i = 0; i < mic.length; i++) {
      const m = this.micIn.push(mic[i]);
      const r = this.refIn.push(ref ? ref[i] : 0);
      if (m === null || r === null) continue;
      this.mic[this.fill] = m;
      this.ref[this.fill] = r;
      if (++this.fill < BLOCK) continue;
      this.fill = 0;
      const block = out.subarray(written, (written += BLOCK));
      if (this.playedBlocks || power(this.ref) >= QUIET_REF) this.playedBlocks++;
      if (this.tracker.process(this.mic, this.ref, this.due)) this.startOver();
      if (this.tracker.sure) {
        if (!this.tracked && this.trained) this.use();
        this.canceller.process(this.mic, this.due, block, this.echo);
      } else {
        block.set(this.mic);
        this.echo.fill(0);
      }
      this.tracked = this.tracker.sure;
      this.judge(power(this.tracker.sure ? this.due : this.ref), power(this.mic), power(block));
      this.listen(power(this.due), power(this.mic), power(block), power(this.echo));
      this.suppressor.process(block, this.echo);
    }
    return out.subarray(0, written);
  }

  private use(): void {
    this.works = true;
    if (this.cleanedAt < 0) this.cleanedAt = this.playedBlocks;
  }

  private startOver(): void {
    this.trained = false;
    this.path = 0;
    this.canceller.reset();
    this.good = this.poor = this.worse = 0;
    this.works = false;
  }

  /** Tells someone talking from the echo of what was `played`. */
  private listen(played: number, heard: number, cleaned: number, echo: number): void {
    this.ringing = Math.max(played, this.ringing * RING_KEEP);
    if (this.works && played >= QUIET_REF) this.path += LEVEL_STEP * (echo / this.ringing - this.path);
    const above = (level: number, over: number, margin: number) =>
      level > Math.max(TALK_FLOOR, this.ringing * Math.max(over, this.path * margin));
    const loud =
      this.tracked && (above(heard, TALK_OVER, TALK_MARGIN) || (this.works && above(cleaned, CLEAN_OVER, CLEAN_MARGIN)));
    this.loud = loud ? Math.min(TALK_BLOCKS, this.loud + 1) : Math.max(0, this.loud - 2);
    if (this.loud === TALK_BLOCKS) {
      if (this.sinceTalk >= TALK_HOLD) this.talks++;
      this.sinceTalk = 0;
    } else {
      this.sinceTalk++;
    }
    this.talkedFor = this.sinceTalk < TALK_HOLD ? this.talkedFor + 1 : 0;
  }

  private judge(played: number, before: number, after: number): void {
    if (played < QUIET_REF) return;
    this.micLevel += LEVEL_STEP * (before - this.micLevel);
    this.outLevel += LEVEL_STEP * (after - this.outLevel);
    const drop = this.micLevel / (this.outLevel + 1e-12);
    this.good = drop >= GOOD_DROP ? this.good + 1 : Math.max(0, this.good - 1);
    this.poor = drop < POOR_DROP ? this.poor + 1 : 0;
    this.worse = this.outLevel > WORSE * this.micLevel ? this.worse + 1 : 0;
    if (drop > this.bestDrop) {
      this.bestDrop = drop;
      this.bestMic = this.micLevel;
    }
    if (this.worse >= WORSE_BLOCKS) {
      this.startOver();
    } else if (this.good >= GOOD_BLOCKS) {
      this.trained = true;
      this.use();
    } else if (this.poor >= POOR_BLOCKS) {
      this.works = false;
    }
  }
}

function power(x: Float32Array): number {
  let sum = 0;
  for (let i = 0; i < x.length; i++) sum += x[i] * x[i];
  return sum / x.length;
}
