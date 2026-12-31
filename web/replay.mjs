// Prepares a saved Jarvis clip as the page would for the voice service: `node replay.mjs <clip,
// without its ending> <out>`, after `tsc -p tsconfig.test.json`. voice/replay.sh runs it.
import { readFileSync, writeFileSync } from "node:fs";
import { ECHO_RATE, EchoRemover } from "./.test-build/echocancel.js";
import { MicAutoGain, micGain, prepareMic } from "./.test-build/voiceaudio.js";

const [clip, out] = process.argv.slice(2);
const { page } = JSON.parse(readFileSync(`${clip}.json`, "utf8")).about;
const sound = (kind) => {
  const b = readFileSync(`${clip}.${kind}`);
  return Float32Array.from(new Int16Array(b.buffer.slice(b.byteOffset, b.byteOffset + b.length)), (v) => v / 32768);
};
const mic = sound("mic");
const played = sound("played");
const BLOCK = 512;
/** How long after the last sound played its echo may still come. */
const TAIL = 2 * page.rate;

const result = new Int16Array(mic.length);
let remover = null;
let agc = null;
let halfDuplex = null;
let lastPlayed = -Infinity;
const over = [];
for (let at = 0; at + BLOCK <= mic.length; at += BLOCK) {
  const mark = page.marks.findLast((m) => m.at <= at + BLOCK - 1) ?? { over: false, call: false };
  if (halfDuplex !== !mark.call) {
    halfDuplex = !mark.call;
    agc = new MicAutoGain(micGain(halfDuplex));
    remover = halfDuplex ? new EchoRemover(ECHO_RATE, page.delay) : null;
  }
  const ref = played.subarray(at, at + BLOCK);
  const sounding = ref.some((v) => v !== 0);
  if (sounding) lastPlayed = at;
  const removing = remover && (mark.over || at - lastPlayed < TAIL);
  if (remover && !removing) remover.rest();
  const heard = mic.subarray(at, at + BLOCK);
  const { pcm } = prepareMic(removing ? remover : null, agc, heard, sounding ? ref : null, page.rate, mark.over || sounding);
  result.set(pcm, at);
  over.push([mark.over, sounding]);
}
writeFileSync(`${out}.pcm`, Buffer.from(result.buffer));
writeFileSync(`${out}.json`, JSON.stringify({ block: BLOCK, over }));
