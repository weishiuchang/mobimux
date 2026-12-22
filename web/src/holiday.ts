// Secret seasonal looks for the 8 bit theme, by the device's local calendar, with an optional
// manual override cycled by long-pressing the 8 bit option. Each automatic window runs from the
// 1st of its month through the holiday itself.

export type Holiday = "christmas" | "halloween";
export type HolidayOverride = Holiday | "none" | null;

export function holidayFor(date: Date): Holiday | null {
  const month = date.getMonth() + 1;
  const day = date.getDate();
  if (month === 12 && day >= 1 && day <= 25) return "christmas";
  if (month === 10 && day >= 1 && day <= 31) return "halloween";
  return null;
}

export function parseHolidayOverride(raw: string | null): HolidayOverride {
  return raw === "christmas" || raw === "halloween" || raw === "none" ? raw : null;
}

export function effectiveHoliday(date: Date, override: HolidayOverride): Holiday | null {
  if (override === "none") return null;
  if (override === "christmas" || override === "halloween") return override;
  return holidayFor(date);
}

/** Advances the active 8 bit look around `null -> christmas -> halloween -> null`, clearing the
 * override when cycling back to the local calendar's own look. */
export function nextHolidayOverride(date: Date, override: HolidayOverride): HolidayOverride {
  const calendar = holidayFor(date);
  const current = effectiveHoliday(date, override);
  const next: Holiday | null = current === null ? "christmas" : current === "christmas" ? "halloween" : null;
  if (next === calendar) return null;
  return next ?? "none";
}
