// When the server runs a newer build than the page, a bar across the top of the screen offers to
// reload, on every page and over anything open, until tapped.

import { conn } from "./conn";
import { h } from "./dom";

/** Shows the reload bar once an update is available. Called once, at start. */
export function watchForUpdate() {
  conn.onUpdate(() => {
    if (document.querySelector(".update-banner")) return;
    const bar = h(
      "button",
      {
        class: "update-banner",
        onclick: async () => {
          // Fetch the new service worker too, so the reload gets the new files.
          await navigator.serviceWorker?.getRegistration().then((r) => r?.update()).catch(() => {});
          location.reload();
        },
      },
      "⟳ Update available. Tap to reload",
    );
    document.body.append(bar);
    document.body.classList.add("has-update");
    // The page moves down by the bar's height, which the phone's status bar inset sets.
    const room = () => document.documentElement.style.setProperty("--update-h", `${bar.offsetHeight}px`);
    room();
    window.addEventListener("resize", room);
  });
}
