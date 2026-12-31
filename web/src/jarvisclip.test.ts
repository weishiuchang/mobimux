import assert from "node:assert/strict";
import { test } from "node:test";
import { RecentSound, sendClip } from "./jarvisclip.ts";
import { noteText } from "./jarvisnotes.ts";
import { base64ToInt16 } from "./voiceaudio.ts";

const block = (value: number, n = 1600) => new Float32Array(n).fill(value);

test("nothing is held before any sound, or after it is cleared", () => {
  const recent = new RecentSound();
  assert.equal(recent.take(), null);
  recent.push(block(0.5), null, 16_000, false, false);
  assert.equal(recent.take()?.mic.length, 1600);
  recent.clear();
  assert.equal(recent.take(), null);
});

test("the last half minute is held, oldest first, with what was going on", () => {
  const recent = new RecentSound();
  for (let i = 0; i < 350; i++) {
    const over = i >= 340;
    recent.push(block(i / 1000), over ? block(-0.5) : null, 16_000, over, i >= 200);
  }
  const clip = recent.take()!;
  assert.equal(clip.mic.length, 480_000);
  assert.ok(Math.abs(clip.mic[0] / 32767 - 0.05) < 1e-3, "300 blocks back");
  assert.ok(Math.abs(clip.mic[479_999] / 32767 - 0.349) < 1e-3);
  assert.equal(clip.played[289 * 1600], 0);
  assert.equal(clip.played[290 * 1600], -16384);
  assert.deepEqual(clip.marks, [
    { at: 0, over: false, call: false },
    { at: 150 * 1600, over: false, call: true },
    { at: 290 * 1600, over: true, call: true },
  ]);
});

test("a clip is sent whole, in pieces small enough for one message", async () => {
  const recent = new RecentSound();
  for (let i = 0; i < 65; i++) recent.push(block(i / 100), block(0.1), 48_000, true, false);
  const clip = recent.take()!;
  const sent: Array<Record<string, unknown>> = [];
  await sendClip({ send: (m) => sent.push(m as Record<string, unknown>), buffered: () => 0 }, clip, { delay: 0.8 });
  const parts = sent.filter((m) => m.t === "jarvis_clip_part");
  const all = parts.filter((m) => m.sound === "mic").flatMap((m) => [...base64ToInt16(m.data as string)]);
  assert.deepEqual(all, [...clip.mic]);
  assert.ok(parts.every((m) => (m.data as string).length < 200_000));
  const last = sent.at(-1)!;
  assert.equal(last.t, "jarvis_clip_save");
  assert.deepEqual(last.about, { delay: 0.8, rate: 16_000, marks: clip.marks });
  assert.equal(new Set(sent.map((m) => m.id)).size, 1);
});

test("the history reads as sentences", () => {
  const at = 0;
  assert.equal(noteText({ at, kind: "cut", text: "computer", why: "wake" }), "Heard “computer” and went quiet");
  assert.equal(noteText({ at, kind: "did", why: "send_prompt" }), "Sent it to the agent");
  assert.equal(noteText({ at, kind: "ignored", why: "no_words" }), "Heard a sound with no words in it");
  assert.match(noteText({ at, kind: "ignored", text: "yes", why: "over_speech" }), /^Heard “yes”, ignored: Jarvis was speaking/);
  assert.equal(noteText({ at, kind: "said", text: "Sure", why: "cut" }), "Began to say “Sure”");
  assert.equal(noteText({ at, kind: "something_new" }), "something_new");
});
