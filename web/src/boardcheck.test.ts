import assert from "node:assert/strict";
import { test } from "node:test";
import { contrast, over, parseColour } from "./boardcheck.ts";

test("contrast is WCAG's, for colours as the browser writes them", () => {
  const black = parseColour("rgb(0, 0, 0)")!;
  const white = parseColour("color(srgb 1 1 1)")!;
  assert.equal(Math.round(contrast(black, white)), 21);
  assert.equal(contrast(white, white), 1);
  // #777 on white is the known near miss of 4.5.
  assert.equal(contrast(parseColour("rgb(119, 119, 119)")!, white).toFixed(2), "4.48");
  assert.equal(parseColour("oklch(0.5 0.1 200)"), null);
});

test("a see-through colour counts as it looks over what is behind", () => {
  assert.deepEqual(over(parseColour("rgba(0, 0, 0, 0.5)")!, [255, 255, 255, 1]), [127.5, 127.5, 127.5, 1]);
});
