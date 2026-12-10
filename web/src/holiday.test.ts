import assert from "node:assert/strict";
import { test } from "node:test";
import { holidayFor } from "./holiday.ts";

const localDate = (month: number, day: number) => new Date(2026, month - 1, day, 12);

test("Christmas runs from 19 through 25 December, local time", () => {
  assert.equal(holidayFor(localDate(12, 18)), null);
  for (let day = 19; day <= 25; day++) {
    assert.equal(holidayFor(localDate(12, day)), "christmas");
  }
  assert.equal(holidayFor(localDate(12, 26)), null);
});

test("Halloween runs from 25 through 31 October, local time", () => {
  assert.equal(holidayFor(localDate(10, 24)), null);
  for (let day = 25; day <= 31; day++) {
    assert.equal(holidayFor(localDate(10, day)), "halloween");
  }
  assert.equal(holidayFor(localDate(11, 1)), null);
});

test("the rest of the year keeps the ordinary 8 bit theme", () => {
  assert.equal(holidayFor(localDate(1, 1)), null);
  assert.equal(holidayFor(localDate(7, 4)), null);
  assert.equal(holidayFor(localDate(12, 31)), null);
});