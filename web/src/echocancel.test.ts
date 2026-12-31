import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { ECHO_RATE, EchoRemover } from "./echocancel.ts";

/** Repeatable noise, -1 to 1. */
function noise(seed: number): () => number {
  let s = seed;
  return () => {
    s = (Math.imul(s, 1664525) + 1013904223) | 0;
    return s / 2 ** 31;
  };
}

/** Noise that swells and fades as syllables do. */
function speech(seconds: number, level: number, seed: number, rate = ECHO_RATE): Float32Array {
  const next = noise(seed);
  let low = 0;
  return Float32Array.from({ length: seconds * rate }, (_, i) => {
    low += 0.4 * (next() - low);
    return 2 * level * low * Math.sin((Math.PI * 3 * i) / rate) ** 2;
  });
}

/** `played` as a microphone hears it from a speaker `delay` seconds away, in a room, with a hiss. */
function echoOf(played: Float32Array, delay: number, rate = ECHO_RATE): Float32Array {
  const hiss = noise(99);
  const taps = [0, 0.004, 0.011, 0.023, 0.041].map((t, i) => [Math.round((delay + t) * rate), 0.5 / (i + 1)]);
  return played.map((_, i) => taps.reduce((sum, [d, g]) => sum + g * (played[i - d] ?? 0), 0.0003 * hiss()));
}

const level = (x: Float32Array) => 10 * Math.log10(x.reduce((sum, v) => sum + v * v, 0) / x.length + 1e-12);

/** Runs it as the page does; returns its sound and when that was better, by batch. */
function run(remover: EchoRemover, mic: Float32Array, ref: Float32Array | null, batch = 512) {
  const out: number[] = [];
  const better: boolean[] = [];
  for (let i = 0; i + batch <= mic.length; i += batch) {
    out.push(...remover.process(mic.subarray(i, i + batch), ref && ref.subarray(i, i + batch)));
    better.push(remover.better);
  }
  return { out: Float32Array.from(out), better, since: (better.indexOf(true) * batch) / ECHO_RATE };
}

describe("EchoRemover", () => {
  it("takes out a Bluetooth speaker's echo, and sooner in the next reply", () => {
    const remover = new EchoRemover(ECHO_RATE);
    const first = speech(8, 0.2, 1);
    const mic = echoOf(first, 0.25);
    const one = run(remover, mic, first);
    assert.equal(one.better[10], false);
    assert.ok(one.better.at(-1), "works during the first reply");
    const end = -2 * ECHO_RATE;
    assert.ok(level(mic.subarray(end)) - level(one.out.subarray(end)) > 20);

    remover.rest();
    assert.equal(remover.better, false);
    const second = speech(4, 0.2, 2);
    const two = run(remover, echoOf(second, 0.25), second);
    assert.ok(two.better.at(-1));
    assert.ok(two.since > 0 && two.since < 2, `${two.since}`);
    assert.ok(two.since < one.since);
  });

  it("keeps the words of someone talking over Jarvis", () => {
    const remover = new EchoRemover(ECHO_RATE);
    const played = speech(12, 0.2, 3);
    const mic = echoOf(played, 0.05);
    const at = 9 * ECHO_RATE;
    const user = speech(2, 0.1, 4);
    for (let i = 0; i < user.length; i++) mic[at + i] += user[i];
    const { out, better } = run(remover, mic, played);
    assert.ok(better.slice(Math.ceil(at / 512)).every(Boolean));
    // The suppressor holds the sound back by one block, and the filter before it by eight samples.
    const heard = out.subarray(at + 264, at + 264 + user.length);
    let both = 0;
    for (let i = 0; i < user.length; i++) both += heard[i] * user[i];
    const alike = both / Math.sqrt(heard.reduce((s, v) => s + v * v, 0) * user.reduce((s, v) => s + v * v, 0));
    assert.ok(alike > 0.9, `${alike}`);
  });

  it("tells someone talking over Jarvis from his echo, for as long as they go on", () => {
    const remover = new EchoRemover(ECHO_RATE);
    const played = speech(32, 0.2, 21);
    const mic = echoOf(played, 0.25);
    const add = (from: number, seconds: number, seed: number) =>
      speech(seconds, 0.9, seed).forEach((v, i) => (mic[from * ECHO_RATE + i] += v));
    add(8, 1, 22);
    add(14, 15, 23);
    const talking: boolean[] = [];
    for (let i = 0; i + 512 <= mic.length; i += 512) {
      remover.process(mic.subarray(i, i + 512), played.subarray(i, i + 512));
      talking.push(remover.talking);
    }
    const during = (from: number, to: number) => talking.slice((from * ECHO_RATE) / 512, (to * ECHO_RATE) / 512);
    assert.ok(!during(0, 8).includes(true), "his echo alone is not someone");
    assert.ok(during(8, 8.5).includes(true));
    assert.ok(during(8.5, 10).every(Boolean), "holds between two tries");
    assert.ok(!during(11, 14).includes(true));
    assert.ok(during(15, 23).every(Boolean));
    assert.ok(!during(25, 29).includes(true), "gives up on talk that goes on");
    assert.equal(remover.report.talks, 2);
    remover.rest();
    assert.equal(remover.talking, false);
  });

  it("finds a slow speaker's echo, and says how late it is", () => {
    for (const delay of [0.05, 0.7, 1.2]) {
      const remover = new EchoRemover(ECHO_RATE);
      const played = speech(9, 0.2, 11);
      const { better, since } = run(remover, echoOf(played, delay), played);
      assert.ok(better.at(-1), `${delay}`);
      assert.ok(Math.abs(remover.delay - delay) < 0.04, `${delay}: ${remover.delay}`);
      assert.ok(remover.report.removedDb > 20);
      assert.ok(Math.abs(remover.report.cleanedMs / 1000 - since) < 0.2);
      remover.rest();
      assert.equal(remover.report.cleanedMs, -1);
      assert.ok(remover.delay > 0, "still known for the next reply");
      remover.reset();
      assert.equal(remover.delay, 0);
    }
  });

  it("makes no claim for an echo it cannot take out", () => {
    // Later than any echo it looks for, and nothing to do with what was played.
    for (const mic of [echoOf(speech(8, 0.2, 5), 2.5), speech(8, 0.1, 6)]) {
      assert.ok(run(new EchoRemover(ECHO_RATE), mic, speech(8, 0.2, 5)).better.every((o) => !o));
    }
  });

  it("notices when the echo path changes, then learns the new one", () => {
    const remover = new EchoRemover(ECHO_RATE);
    const played = speech(8, 0.2, 7);
    assert.ok(run(remover, echoOf(played, 0.2), played).better.at(-1));
    const { better } = run(remover, echoOf(played, 0.23), played);
    assert.ok(better.slice(0, 60).includes(false), "notices within two seconds");
    assert.ok(better.at(-1), "works again");
  });

  it("starts sooner from the lag measured last time, and finds another all the same", () => {
    const played = speech(9, 0.2, 13);
    const mic = echoOf(played, 0.78);
    const [fresh, told, misled] = [0, 0.8, 0.1].map((delay) => run(new EchoRemover(ECHO_RATE, delay), mic, played));
    assert.ok(told.since > 0 && told.since <= fresh.since, `${told.since} ${fresh.since}`);
    assert.ok(misled.better.at(-1));
  });

  it("follows a speaker whose clock runs apart from the microphone's, either way", () => {
    for (const drift of [0.001, -0.001]) {
      const remover = new EchoRemover(ECHO_RATE);
      const played = speech(14, 0.2, 12);
      const steady = echoOf(played, 0.8);
      // A millisecond more, or less, late with each second.
      const mic = Float32Array.from(steady, (_, i) => {
        const at = i - drift * i;
        const whole = Math.floor(at);
        return (steady[whole] ?? 0) * (1 - at + whole) + (steady[whole + 1] ?? 0) * (at - whole);
      });
      const { out } = run(remover, mic, played);
      const from = 6 * ECHO_RATE;
      const removed = level(mic.subarray(from, out.length)) - level(out.subarray(from));
      assert.ok(removed > 12, `${drift}: ${removed}`);
      assert.ok(Math.abs(remover.delay - (0.8 + drift * 14)) < 0.002, `${drift}: ${remover.delay}`);
    }
  });

  it("makes no claim while nothing is played", () => {
    assert.ok(run(new EchoRemover(ECHO_RATE), speech(3, 0.1, 9), null).better.every((o) => !o));
  });

  it("works at a device's rate and gives whole blocks at its own", () => {
    assert.equal(EchoRemover.supports(48000), true);
    assert.equal(EchoRemover.supports(44100), false);
    const remover = new EchoRemover(48000);
    const played = speech(6, 0.2, 10, 48000);
    const { out, better } = run(remover, echoOf(played, 0.1, 48000), played, 1536);
    assert.equal(out.length, Math.floor(played.length / 1536) * 512);
    assert.ok(better.at(-1));
  });
});
