// The colour theme, chosen on the server's settings page and the same on every device. The last
// one seen is kept locally so the page opens in it before the server answers.

import type { Theme } from "./types";

const KEY = "mobimux.theme";
const BARS: Record<string, string> = { dark: "#14171f", light: "#f6f7f9", contrast: "#000000", "8bit": "#9cc2f5" };
const systemLight = matchMedia("(prefers-color-scheme: light)");
let chosen: Theme = (localStorage.getItem(KEY) as Theme | null) ?? "system";

function apply() {
  const resolved = chosen === "system" ? (systemLight.matches ? "light" : "dark") : chosen;
  document.documentElement.dataset.theme = resolved;
  document.querySelector('meta[name="theme-color"]')?.setAttribute("content", BARS[resolved]);
}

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
