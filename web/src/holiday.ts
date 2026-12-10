// Secret seasonal looks for the 8 bit theme, by the device's local calendar. Each week ends on
// its holiday, so Christmas Day and Halloween are included.

export type Holiday = "christmas" | "halloween";

export function holidayFor(date: Date): Holiday | null {
  const month = date.getMonth() + 1;
  const day = date.getDate();
  if (month === 12 && day >= 19 && day <= 25) return "christmas";
  if (month === 10 && day >= 25 && day <= 31) return "halloween";
  return null;
}