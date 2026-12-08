// The per-device lock on user-controlled text sizing and zooming. It covers mobimux's own
// controls and gestures, not the browser's or operating system's accessibility settings.

const KEY = "mobimux.zoomLock";
const EVENT = "mobimux:zoomlock";

let locked = localStorage.getItem(KEY) === "1";

/** Whether text-size and zoom controls are locked on this device. */
export function zoomLocked(): boolean {
  return locked;
}

/** Marks a button as a text-size/zoom control and disables it while locked. */
export function zoomControl<T extends HTMLButtonElement>(button: T): T {
  button.dataset.zoomControl = "";
  button.disabled = locked;
  return button;
}

/** Disables every marked control under `root` while locked. */
export function syncZoomControls(root: ParentNode = document) {
  for (const el of root.querySelectorAll<HTMLButtonElement>("[data-zoom-control]")) el.disabled = locked;
}

/** Calls `fn` whenever the lock changes, here or in another tab. */
export function onZoomLock(fn: () => void): () => void {
  window.addEventListener(EVENT, fn);
  return () => window.removeEventListener(EVENT, fn);
}

function changed() {
  syncZoomControls();
  window.dispatchEvent(new Event(EVENT));
}

/** Turns the lock on or off; off forgets the choice, so the default is off. */
export function setZoomLocked(on: boolean) {
  locked = on;
  if (on) localStorage.setItem(KEY, "1");
  else localStorage.removeItem(KEY);
  changed();
}

window.addEventListener("storage", (e) => {
  if (e.key !== KEY) return;
  locked = e.newValue === "1";
  changed();
});