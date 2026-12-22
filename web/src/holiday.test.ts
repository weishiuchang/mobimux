import assert from "node:assert/strict";
import test from "node:test";
import { effectiveHoliday, holidayFor, nextHolidayOverride, parseHolidayOverride, type HolidayOverride } from "./holiday.ts";

const localDate = (month: number, day: number) => new Date(2026, month - 1, day, 12, 0, 0);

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

test("parseHolidayOverride accepts known overrides and ignores invalid values", () => {
  assert.equal(parseHolidayOverride("christmas"), "christmas");
  assert.equal(parseHolidayOverride("halloween"), "halloween");
  assert.equal(parseHolidayOverride("none"), "none");
  assert.equal(parseHolidayOverride(null), null);
  assert.equal(parseHolidayOverride("easter"), null);
});

test("nextHolidayOverride cycles plain 8 bit, Christmas and Halloween from any calendar date", () => {
  // Outside a seasonal window: plain -> christmas -> halloween -> auto (plain)
  const july = localDate(7, 4);
  let over: HolidayOverride = null;
  assert.equal(effectiveHoliday(july, over), null);
  over = nextHolidayOverride(july, over);
  assert.equal(over, "christmas");
  assert.equal(effectiveHoliday(july, over), "christmas");
  over = nextHolidayOverride(july, over);
  assert.equal(over, "halloween");
  assert.equal(effectiveHoliday(july, over), "halloween");
  over = nextHolidayOverride(july, over);
  assert.equal(over, null);
  assert.equal(effectiveHoliday(july, over), null);

  // During Christmas: christmas -> halloween -> none (plain) -> auto (christmas)
  const dec = localDate(12, 22);
  over = null;
  assert.equal(effectiveHoliday(dec, over), "christmas");
  over = nextHolidayOverride(dec, over);
  assert.equal(over, "halloween");
  assert.equal(effectiveHoliday(dec, over), "halloween");
  over = nextHolidayOverride(dec, over);
  assert.equal(over, "none");
  assert.equal(effectiveHoliday(dec, over), null);
  over = nextHolidayOverride(dec, over);
  assert.equal(over, null);
  assert.equal(effectiveHoliday(dec, over), "christmas");

  // During Halloween: halloween -> none (plain) -> christmas -> auto (halloween)
  const oct = localDate(10, 15);
  over = null;
  assert.equal(effectiveHoliday(oct, over), "halloween");
  over = nextHolidayOverride(oct, over);
  assert.equal(over, "none");
  assert.equal(effectiveHoliday(oct, over), null);
  over = nextHolidayOverride(oct, over);
  assert.equal(over, "christmas");
  assert.equal(effectiveHoliday(oct, over), "christmas");
  over = nextHolidayOverride(oct, over);
  assert.equal(over, null);
  assert.equal(effectiveHoliday(oct, over), "halloween");
});
