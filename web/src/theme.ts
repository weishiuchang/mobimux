// The colour theme, chosen on the settings page for this device and kept in its local storage.

import { holidayFor, type Holiday } from "./holiday";
import type { Theme } from "./types";

const KEY = "mobimux.theme";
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
let holidayTimer: number | undefined;

function apply() {
  const resolved = chosen === "system" ? (systemLight.matches ? "light" : "dark") : chosen;
  const holiday = resolved === "8bit" ? holidayFor(new Date()) : null;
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

export function currentTheme(): Theme {
  return chosen;
}

systemLight.addEventListener("change", apply);
apply();
scheduleHolidayCheck();
