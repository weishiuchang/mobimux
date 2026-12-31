// When the server runs a newer build than the page: opening mobimux (starting it, or coming back to
// it) moves onto the new build by itself. While the user is using the page, a bar across the top of
// the screen offers to reload instead, on every page and over anything open, until tapped or until
// mobimux is next opened.

import { conn } from "./conn";
import { h } from "./dom";

/** How long after opening mobimux an update still reloads by itself, unless the user acts first. */
const OPENING_MS = 10_000;
/** The update this tab last reloaded for by itself: if the page is still out of date after that,
 * it shows the bar instead of reloading again. */
const RELOADED_KEY = "mobimux.reloadedFor";

let leaving = false;

/** Whether the page is about to reload by itself: a passkey asked for now would be asked for again
 * by the page that follows. */
export const reloading = () => leaving;

/** Moves onto an update as mobimux opens, else shows the reload bar. Called once, at start. */
export function watchForUpdate() {
  let opening = false;
  let openTimer = 0;
  const opened = () => {
    opening = true;
    clearTimeout(openTimer);
    openTimer = window.setTimeout(() => (opening = false), OPENING_MS);
  };
  // A touch or a key: the user is using the page now, so it is not pulled from under them.
  const acted = () => (opening = false);
  window.addEventListener("pointerdown", acted, true);
  window.addEventListener("keydown", acted, true);
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState !== "visible") return;
    opened();
    if (conn.updated) void reload(true);
  });
  opened();
  conn.onUpdate(() => (opening ? void reload(true) : showBar()));
}

/** Reloads onto the new build; `auto`: by itself, once per update. */
async function reload(auto: boolean) {
  if (auto) {
    if (sessionStorage.getItem(RELOADED_KEY) === conn.updateTarget) return showBar();
    sessionStorage.setItem(RELOADED_KEY, conn.updateTarget);
    leaving = true;
  }
  // Fetch the new service worker too, so the reload gets the new files.
  await navigator.serviceWorker
    ?.getRegistration()
    .then((r) => r?.update())
    .catch(() => {});
  location.reload();
}

function showBar() {
  if (document.querySelector(".update-banner")) return;
  const bar = h("button", { class: "update-banner", onclick: () => void reload(false) }, "⟳ Update available. Tap to reload");
  document.body.append(bar);
  document.body.classList.add("has-update");
  // The page moves down by the bar's height, which the phone's status bar inset sets.
  const room = () => document.documentElement.style.setProperty("--update-h", `${bar.offsetHeight}px`);
  room();
  window.addEventListener("resize", room);
}
