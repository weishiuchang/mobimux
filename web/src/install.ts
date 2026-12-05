// Adding mobimux to the phone's home screen, from the drawer. Chrome offers its own install prompt
// only once the page asks at a moment of the user's choosing, so the offer is caught early (this
// module is loaded at start) and kept for the drawer's entry.

import { h } from "./dom";
import { openSheet } from "./sheet";

interface InstallPrompt extends Event {
  prompt(): Promise<void>;
  userChoice: Promise<{ outcome: "accepted" | "dismissed" }>;
}

let offer: InstallPrompt | null = null;

window.addEventListener("beforeinstallprompt", (e) => {
  e.preventDefault();
  offer = e as InstallPrompt;
});
window.addEventListener("appinstalled", () => (offer = null));

/** Whether the page is running as an installed app. */
function installed(): boolean {
  return matchMedia("(display-mode: standalone)").matches;
}

/** Chrome's install prompt when it offers one, otherwise how to install from Chrome's menu. */
function installNow() {
  if (offer) {
    const o = offer;
    offer = null;
    void o.prompt();
    return;
  }
  const close = openSheet(
    h("h2", null, "Install as app"),
    h("p", { class: "sheet-text" }, "In Chrome, open the ⋮ menu and choose ", h("b", null, "Add to Home screen"), " (or ", h("b", null, "Install app"), "). mobimux then opens from the home screen, full screen, like an app."),
    h("div", { class: "sheet-actions" }, h("button", { class: "primary", onclick: () => close() }, "Done")),
  );
}

/** The drawer's entry for installing mobimux, or null when it already runs as an app. `leave`
 * closes the drawer first. */
export function installItem(leave: () => Promise<void>): HTMLElement | null {
  if (installed()) return null;
  return h(
    "button",
    { class: "drawer-item", onclick: () => leave().then(installNow) },
    h("span", { class: "drawer-icon" }, "⤓"),
    h("span", { class: "drawer-name" }, "Install as app"),
  );
}
