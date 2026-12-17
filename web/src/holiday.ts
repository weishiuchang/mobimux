// Secret seasonal looks for the 8 bit theme, by the device's local calendar. Each runs from the
// 1st of its month through the holiday itself.

export type Holiday = "christmas" | "halloween";

export function holidayFor(date: Date): Holiday | null {
  const month = date.getMonth() + 1;
  const day = date.getDate();
  if (month === 12 && day >= 1 && day <= 25) return "christmas";
  if (month === 10 && day >= 1 && day <= 31) return "halloween";
  return null;
}