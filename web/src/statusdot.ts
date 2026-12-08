// The home page's connection dot, shared with the drawer so both show the same live state.

import { conn } from "./conn";
import { h } from "./dom";

export function connectionDot(): { el: HTMLElement; stop: () => void } {
  const el = h("span", { class: "dot", "aria-hidden": "true" });
  const off = conn.onStatus((online) => el.classList.toggle("online", online));
  return { el, stop: off };
}
