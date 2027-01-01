import assert from "node:assert/strict";
import { test } from "node:test";
import { contrast, lightRuns, MIN_CONTRAST } from "./ansi.ts";

type Rgb = [number, number, number];
const rgb = (s: string) => s.match(/\d+/g)!.map(Number) as Rgb;

test("colours and styles become runs, and carry over lines", () => {
  const runs = lightRuns("a\x1b[38;5;131mb\nc\x1b[39;1md\x1b[0;3;4me\x1b[mf");
  assert.deepEqual(
    runs.map((r) => r.text),
    ["a", "b\nc", "d", "e", "f"],
  );
  assert.equal(runs[1]!.color, "rgb(175, 95, 95)");
  assert.equal(runs[2]!.bold, true);
  assert.equal(runs[2]!.color, runs[0]!.color);
  assert.deepEqual([runs[3]!.italic, runs[3]!.underline, runs[3]!.bold], [true, true, false]);
  assert.deepEqual(runs[4], { ...runs[0]!, text: "f" });
});

test("every colour is readable on its background", () => {
  const codes = ["2", "7", "97", "93", "30;40", "37;47", "38;2;255;255;255", "48;2;20;20;20", "2;90", "7;2"];
  for (let n = 0; n < 256; n += 5) codes.push(`38;5;${n}`, `48;5;${n}`, `38;5;${n};48;5;${255 - n}`);
  for (const code of codes) {
    const [run] = lightRuns(`\x1b[${code}mx`);
    assert.ok(contrast(rgb(run!.color), rgb(run!.background ?? "255 255 255")) >= MIN_CONTRAST, code);
  }
});

test("odd sequences do not throw or show", () => {
  assert.equal(lightRuns("\x1b[38;5m\x1b[38m\x1b[4:3m\x1b[999mx").map((r) => r.text).join(""), "x");
  assert.equal(lightRuns("\x1b[4:3mx")[0]!.underline, true);
  assert.equal(lightRuns("\x1b[4m\x1b[4:0mx")[0]!.underline, false);
  assert.equal(lightRuns("\x1b[38;5;999mx").length, 1);
});
