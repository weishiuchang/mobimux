import assert from "node:assert/strict";
import { test } from "node:test";
import { holidayFor } from "./holiday.ts";

const localDate = (month: number, day: number) => new Date(2026, month - 1, day, 12);

test("Christmas runs from 1 through 25 December, local time", () => {
  assert.equal(holidayFor(localDate(11, 30)), null);
  for (let day = 1; day <= 25; day++) {
    assert.equal(holidayFor(localDate(12, day)), "christmas");
  }
  assert.equal(holidayFor(localDate(12, 26)), null);
});

test("Halloween runs from 1 through 31 October, local time", () => {
  assert.equal(holidayFor(localDate(9, 30)), null);
  for (let day = 1; day <= 31; day++) {
    assert.equal(holidayFor(localDate(10, day)), "halloween");
  }
  assert.equal(holidayFor(localDate(11, 1)), null);
});

test("the rest of the year keeps the ordinary 8 bit theme", () => {
  assert.equal(holidayFor(localDate(1, 1)), null);
  assert.equal(holidayFor(localDate(7, 4)), null);
  assert.equal(holidayFor(localDate(12, 31)), null);
});