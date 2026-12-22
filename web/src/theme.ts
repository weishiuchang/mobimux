// The colour theme, chosen on the settings page for this device and kept in its local storage.

import { effectiveHoliday, nextHolidayOverride, parseHolidayOverride, type Holiday, type HolidayOverride } from "./holiday";
import type { Theme } from "./types";

const KEY = "mobimux.theme";
const HOLIDAY_KEY = "mobimux.holiday";
const BARS: Record<Exclude<Theme, "system">, string> = {
  dark: "#14171f",
  light: "#f6f7f9",
  contrast: "#000000",
  lcars: "#000000",
  "8bit": "#9cc2f5",
};
const HOLIDAY_BARS: Record<Holiday, string> = { christmas: "#a9cfe8", halloween: "#5b527d" };
const systemLight = matchMedia("(prefers-color-scheme: light)");
let chosen: Theme = (localStorage.getItem(KEY) as Theme | null) ?? "system";
let holidayOverride: HolidayOverride = parseHolidayOverride(localStorage.getItem(HOLIDAY_KEY));
let holidayTimer: number | undefined;

function apply() {
  const resolved = chosen === "system" ? (systemLight.matches ? "light" : "dark") : chosen;
  const holiday = resolved === "8bit" ? effectiveHoliday(new Date(), holidayOverride) : null;
  document.documentElement.dataset.theme = resolved;
  if (holiday) document.documentElement.dataset.holiday = holiday;
  else delete document.documentElement.dataset.holiday;
  const bar = holiday ? HOLIDAY_BARS[holiday] : BARS[resolved];
  document.querySelector('meta[name="theme-color"]')?.setAttribute("content", bar);
}

// A page left open across midnight changes season without a reload. A hidden page catches up when
// it comes back, since browsers may hold its timer until then.
function scheduleHolidayCheck() {
  if (holidayTimer !== undefined) window.clearTimeout(holidayTimer);
  const now = new Date();
  const nextMidnight = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1, 0, 0, 1);
  holidayTimer = window.setTimeout(() => {
    holidayTimer = undefined;
    apply();
    scheduleHolidayCheck();
  }, nextMidnight.getTime() - now.getTime());
}

document.addEventListener("visibilitychange", () => {
  if (!document.hidden) apply();
});

export function setTheme(theme: Theme) {
  if (theme === chosen && document.documentElement.dataset.theme) return;
  chosen = theme;
  localStorage.setItem(KEY, theme);
  apply();
}

/** Switches to 8 bit if needed and cycles its seasonal look (plain 8 bit, Christmas, Halloween). */
export function cycleHoliday(): Holiday | null {
  const now = new Date();
  chosen = "8bit";
  localStorage.setItem(KEY, "8bit");
  holidayOverride = nextHolidayOverride(now, holidayOverride);
  if (holidayOverride) localStorage.setItem(HOLIDAY_KEY, holidayOverride);
  else localStorage.removeItem(HOLIDAY_KEY);
  apply();
  return effectiveHoliday(now, holidayOverride);
}

export function currentTheme(): Theme {
  return chosen;
}

systemLight.addEventListener("change", apply);
apply();
scheduleHolidayCheck();
