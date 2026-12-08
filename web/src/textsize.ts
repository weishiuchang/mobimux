// The app's text size, per device: chat's size in px, and the scale of everything else, as a
// percentage of the browser's default font size. Kept in local storage and applied as CSS variables.

import { zoomLocked } from "./zoomlock";

const KEY = "mobimux.chatFont";
export const DEFAULT_TEXT = 18;
const MIN = 12;
const MAX = 32;

const clamp = (px: number) => Math.min(MAX, Math.max(MIN, px));
let size = clamp(Number(localStorage.getItem(KEY)) || DEFAULT_TEXT);

function apply() {
  const root = document.documentElement.style;
  root.setProperty("--chat-font", `${size}px`);
  root.setProperty("--ui-font", `${Math.round((size / DEFAULT_TEXT) * 10000) / 100}%`);
  window.dispatchEvent(new Event("mobimux:textsize"));
}

/** Chat's text size in px; the rest of the UI scales from it. */
export function textPx(): number {
  return size;
}

/** Sets the size (clamped and rounded) and returns it. `save` keeps it for next time; resetting
 * to the default forgets the choice. */
export function setTextPx(px: number, save = true): number {
  if (zoomLocked()) return size;
  size = Math.round(clamp(px));
  apply();
  if (!save) return size;
  if (size === DEFAULT_TEXT) localStorage.removeItem(KEY);
  else localStorage.setItem(KEY, String(size));
  return size;
}

/** Sets the size without rounding, while a pinch is under way. */
export function previewTextPx(px: number) {
  if (zoomLocked()) return;
  size = clamp(px);
  apply();
}

/** Two-finger pinch changes the text size on every page except the terminal, chat's conversation
 * (which has its own pinch), zoomable content and form fields. */
export function textSizeGestures() {
  let pinch: { d0: number; size: number } | null = null;
  const distance = (e: TouchEvent) =>
    Math.hypot(e.touches[0].clientX - e.touches[1].clientX, e.touches[0].clientY - e.touches[1].clientY) || 1;
  const allowed = (target: EventTarget | null) => {
    const el = target instanceof Element ? target : null;
    return !el?.closest(".chat, .zbox, .zoom-box, .term-box, .keybar, input, textarea, select, [contenteditable]");
  };
  document.addEventListener(
    "touchstart",
    (e) => {
      if (zoomLocked() || e.touches.length !== 2 || !allowed(e.target)) return;
      pinch = { d0: distance(e), size: textPx() };
      if (e.cancelable) e.preventDefault();
    },
    { passive: false },
  );
  document.addEventListener(
    "touchmove",
    (e) => {
      if (zoomLocked()) {
        pinch = null;
        return;
      }
      if (!pinch || e.touches.length < 2) return;
      if (e.cancelable) e.preventDefault();
      previewTextPx(pinch.size * (distance(e) / pinch.d0));
    },
    { passive: false },
  );
  const end = (e: TouchEvent) => {
    if (!pinch || e.touches.length >= 2) return;
    setTextPx(textPx());
    pinch = null;
  };
  document.addEventListener("touchend", end);
  document.addEventListener("touchcancel", end);
}

apply();
