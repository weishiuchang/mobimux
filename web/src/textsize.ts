// The chat's text size, per device: kept in local storage and applied as a CSS variable.

const KEY = "mobimux.chatFont";
export const DEFAULT_FONT = 18;
const MIN = 12;
const MAX = 32;

let size = Number(localStorage.getItem(KEY)) || DEFAULT_FONT;

function apply() {
  document.documentElement.style.setProperty("--chat-font", `${size}px`);
}

export function chatFont(): number {
  return size;
}

/** Sets the size (clamped and rounded) and returns it. `save` keeps it for next time; resetting
 * to the default forgets the choice. */
export function setChatFont(px: number, save = true): number {
  size = Math.round(Math.min(MAX, Math.max(MIN, px)));
  apply();
  if (!save) return size;
  if (size === DEFAULT_FONT) localStorage.removeItem(KEY);
  else localStorage.setItem(KEY, String(size));
  return size;
}

/** Sets the size without rounding, while a pinch is under way. */
export function previewChatFont(px: number) {
  size = Math.min(MAX, Math.max(MIN, px));
  apply();
}

apply();
