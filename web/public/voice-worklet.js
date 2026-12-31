class MobimuxPcmCapture extends AudioWorkletProcessor {
  constructor() {
    super();
    // Batch ~32 ms of mic audio (1536 frames at 48 kHz) on the audio thread so Standby doesn't
    // post ~375 tiny messages/sec onto the main thread.
    this.buf = new Float32Array(1536);
    this.len = 0;
    // What the page plays, on the second input: its echo is taken out of the microphone.
    this.ref = new Float32Array(1536);
    this.played = false;
  }

  process(inputs) {
    const ch = inputs[0]?.[0];
    if (!ch || !ch.length) return true;
    const ref = inputs[1]?.[0];
    let off = 0;
    while (off < ch.length) {
      const take = Math.min(ch.length - off, this.buf.length - this.len);
      this.buf.set(ch.subarray(off, off + take), this.len);
      for (let i = 0; i < take; i++) {
        const s = ref ? ref[off + i] : 0;
        this.ref[this.len + i] = s;
        if (s !== 0) this.played = true;
      }
      this.len += take;
      off += take;
      if (this.len >= this.buf.length) {
        const out = this.buf;
        this.buf = new Float32Array(1536);
        this.len = 0;
        if (this.played) {
          const played = this.ref;
          this.ref = new Float32Array(1536);
          this.played = false;
          this.port.postMessage({ mic: out, ref: played }, [out.buffer, played.buffer]);
        } else {
          this.port.postMessage(out, [out.buffer]);
        }
      }
    }
    return true;
  }
}

/**
 * Continuous audio-thread PCM16 player with sample-accurate resampling across chunk boundaries.
 * Avoids main-thread AudioBufferSourceNode rescheduling jitter and per-node resampler clicks on
 * mobile browsers during long replies.
 */
class MobimuxPcmPlayback extends AudioWorkletProcessor {
  constructor() {
    super();
    this.queue = [];
    this.queuedSamples = 0;
    this.cur = null;
    this.curRate = 24000;
    this.curIdx = 0;
    this.s0 = 0;
    this.s1 = 0;
    this.hasSample = false;
    this.frac = 0;
    this.started = false;
    this.eos = false;
    this.playing = false;
    this.gain = 0;

    this.port.onmessage = (ev) => {
      const m = ev.data;
      if (!m || typeof m !== "object") return;
      if (m.t === "chunk" && m.pcm instanceof Int16Array && m.pcm.length > 0) {
        const rate = Number.isFinite(m.rate) && m.rate >= 8000 && m.rate <= 96000 ? m.rate : 24000;
        if (this.queuedSamples + m.pcm.length <= rate * 600) {
          this.queue.push({ pcm: m.pcm, rate });
          this.queuedSamples += m.pcm.length;
        }
        this.eos = false;
      } else if (m.t === "eos") {
        this.eos = true;
      } else if (m.t === "clear") {
        this.queue.length = 0;
        this.queuedSamples = 0;
        this.cur = null;
        this.curIdx = 0;
        this.hasSample = false;
        this.frac = 0;
        this.started = false;
        this.eos = false;
        if (this.playing) {
          this.playing = false;
          this.port.postMessage({ t: "state", playing: false });
        }
      }
    };
  }

  _nextInputSample() {
    while (true) {
      if (this.cur && this.curIdx < this.cur.length) {
        return this.cur[this.curIdx++] / 32768;
      }
      if (this.queue.length === 0) return null;
      const next = this.queue.shift();
      this.queuedSamples = Math.max(0, this.queuedSamples - next.pcm.length);
      this.cur = next.pcm;
      this.curRate = next.rate;
      this.curIdx = 0;
    }
  }

  _availableInputSamples() {
    const remCur = this.cur ? this.cur.length - this.curIdx : 0;
    return remCur + this.queuedSamples;
  }

  process(_inputs, outputs) {
    const out = outputs[0]?.[0];
    if (!out) return true;
    const len = out.length;

    // Wait for a small 120 ms jitter cushion before starting from idle, unless EOS arrived.
    if (!this.started) {
      const avail = this._availableInputSamples();
      const rate = this.cur ? this.curRate : (this.queue[0]?.rate ?? 24000);
      const minSamples = Math.floor(rate * 0.12);
      if (avail === 0) {
        if (this.gain > 0) {
          const rampStep = 1 / 32;
          for (let i = 0; i < len; i++) {
            this.gain = Math.max(0, this.gain - rampStep);
            out[i] = this.s1 * this.gain;
          }
        } else {
          out.fill(0);
        }
        if (this.eos) {
          this.eos = false;
          this.port.postMessage({ t: "ended" });
        }
        return true;
      }
      if (avail < minSamples && !this.eos) {
        if (this.gain > 0) {
          const rampStep = 1 / 32;
          for (let i = 0; i < len; i++) {
            this.gain = Math.max(0, this.gain - rampStep);
            out[i] = this.s1 * this.gain;
          }
        } else {
          out.fill(0);
        }
        return true;
      }
      const first = this._nextInputSample();
      if (first === null) {
        out.fill(0);
        return true;
      }
      this.s0 = first;
      const second = this._nextInputSample();
      this.s1 = second === null ? first : second;
      this.hasSample = true;
      this.frac = 0;
      this.started = true;
      if (!this.playing) {
        this.playing = true;
        this.port.postMessage({ t: "state", playing: true });
      }
    }

    const rampStep = 1 / 32;
    let drained = false;
    for (let i = 0; i < len; i++) {
      if (!this.hasSample) {
        this.gain = Math.max(0, this.gain - rampStep);
        out[i] = this.s1 * this.gain;
        drained = true;
        continue;
      }
      this.gain = Math.min(1, this.gain + rampStep);
      out[i] = (this.s0 + (this.s1 - this.s0) * this.frac) * this.gain;
      this.frac += this.curRate / sampleRate;
      while (this.frac >= 1) {
        this.frac -= 1;
        this.s0 = this.s1;
        const nxt = this._nextInputSample();
        if (nxt === null) {
          this.hasSample = false;
          drained = true;
          break;
        }
        this.s1 = nxt;
      }
    }

    if (drained) {
      this.started = false;
      if (this.playing) {
        this.playing = false;
        this.port.postMessage({ t: "state", playing: false });
      }
      if (this.eos) {
        this.eos = false;
        this.port.postMessage({ t: "ended" });
      }
    }
    return true;
  }
}

registerProcessor("mobimux-pcm-capture", MobimuxPcmCapture);
registerProcessor("mobimux-pcm-playback", MobimuxPcmPlayback);
