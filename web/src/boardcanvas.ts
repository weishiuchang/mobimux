// A board's canvas: HTML an agent designed, sanitized and drawn inside a shadow root, so its styles
// stay its own. Nothing in it runs, loads or leads elsewhere; its data- attributes are what makes
// it live.

import DOMPurify from "dompurify";
import { checkCanvas } from "./boardcheck";
import { cleanStyles, leadsOut } from "./boardstyle";
import { h } from "./dom";
import type { BoardView } from "./types";

/** Its own sanitizer, so its rules do not reach the chat's. */
const purify = DOMPurify(window);
/** The attributes that name an address: only a place in the canvas or a picture carried in it. */
const ADDRESSES = new Set(["href", "xlink:href", "src", "srcset", "poster", "background", "action", "formaction"]);
/** Words for people or for us, which no style reads. */
const WORDS = /^(data-|aria-|class$|id$|title$|alt$|style$)/;
purify.addHook("uponSanitizeAttribute", (_node, data) => {
  const { attrName: name, attrValue: value } = data;
  // `#/…` is one of mobimux's own pages, not a place in the drawing.
  if (ADDRESSES.has(name) ? !/^\s*(#(?!\/)|data:image\/)/i.test(value) : !WORDS.test(name) && leadsOut(value)) data.keepAttr = false;
});

/** What an agent's design starts from: the theme's text, buttons a thumb can hit that answer to it,
 * and no motion for those who asked for none. */
const BASE = `
:host { display: block; min-height: 100%; }
*, ::before, ::after { box-sizing: border-box; }
button { font: inherit; color: inherit; min-height: 48px; padding: .5em 1em; border: 1px solid var(--line); border-radius: 12px; background: var(--panel2); cursor: pointer; }
button:active { filter: brightness(1.2); }
button:focus-visible { outline: 3px solid var(--accent); outline-offset: 2px; }
h1, h2, h3, p { margin: 0; overflow-wrap: anywhere; }
h1, h2, h3 { line-height: 1.15; text-wrap: balance; }
img, svg { max-width: 100%; }
@media (prefers-reduced-motion: reduce) { *, ::before, ::after { animation: none !important; transition: none !important; } }
`;

function clean(html: string): { content: DocumentFragment; removed: string[] } {
  const content: DocumentFragment | null = purify.sanitize(html, {
    RETURN_DOM_FRAGMENT: true,
    // Keeps a <style> that comes first.
    FORCE_BODY: true,
    // Links and fields lead out or take what is typed; media elements load; popovers would leave
    // the board's box and cover the page.
    FORBID_TAGS: ["a", "form", "input", "textarea", "select", "option", "audio", "video", "source", "track", "dialog", "area", "map"],
    FORBID_ATTR: ["popover", "popovertarget", "popovertargetaction", "autofocus", "usemap"],
  });
  const removed = purify.removed.map((r) => ("element" in r ? `<${r.element.nodeName.toLowerCase()}>` : `${r.attribute?.name ?? "attribute"}=`));
  if (content && cleanStyles(content)) removed.push("url() in CSS");
  // FORCE_BODY's own marker is not the agent's.
  return { content: content ?? document.createDocumentFragment(), removed: [...new Set(removed)].filter((r) => r !== "<remove>").slice(0, 12) };
}

/** A key as the server keeps it. */
const keyOf = (key: string | undefined) => (key ?? "").split(/\s+/).filter(Boolean).join(" ");

export interface CanvasActs {
  toggle(key: string, on: boolean): void;
  step(at: number): void;
  view(name: string): void;
  ask(text: string): void;
}

export interface Canvas {
  el: HTMLElement;
  rev: number;
  removed: string[];
  /** What is hard to read or tap here. */
  check(): string[];
  /** Shows the view's step, toggles and values. */
  apply(v: BoardView): void;
  /** Scrolls to the place an agent points at, and flashes it. */
  point(id: string): void;
}

const calm = matchMedia("(prefers-reduced-motion: reduce)");

/** Brings an element into sight and flashes it. */
export function flash(el: Element) {
  el.scrollIntoView({ block: "center", behavior: calm.matches ? "auto" : "smooth" });
  const lit = { boxShadow: "0 0 0 4px var(--accent), 0 0 24px 6px var(--accent)" };
  const dark = { boxShadow: "0 0 0 4px transparent, 0 0 24px 6px transparent" };
  el.animate([dark, lit, dark, lit, dark], { duration: 1800 });
}

export function boardCanvas(html: string, rev: number, acts: CanvasActs): Canvas {
  const el = h("div", { class: "board-canvas" });
  const root = el.attachShadow({ mode: "open" });
  const { content, removed } = clean(html);
  root.append(h("style", null, BASE), content);
  const all = (attr: string) => [...root.querySelectorAll<HTMLElement>(`[${attr}]`)];
  const stops = all("data-stop");
  const toggles = all("data-toggle");
  const values = all("data-value");
  let shown: BoardView | null = null;
  const born = performance.now();

  root.addEventListener("click", (e) => {
    const hit = (e.target as Element).closest<HTMLElement>("[data-toggle], [data-do], [data-view], button[data-ask]");
    if (!hit || !shown) return;
    const { do: move, view } = hit.dataset;
    const toggle = keyOf(hit.dataset.toggle);
    if (toggle) acts.toggle(toggle, !shown.canvas?.on.includes(toggle));
    else if (move === "next" || move === "back") acts.step(shown.at + (move === "next" ? 1 : -1));
    else if (view !== undefined) acts.view(view);
    // A board that came up under a finger already on its way down is not asked anything.
    else if (hit.dataset.ask !== undefined && performance.now() - born > 600) acts.ask(hit.innerText.replace(/\s+/g, " ").trim().slice(0, 300));
  });

  return {
    el,
    rev,
    removed,
    check: () => checkCanvas(root),
    apply(v) {
      const moved = v.at !== (shown?.at ?? 0);
      shown = v;
      for (const x of stops) {
        const n = Number(x.dataset.stop) - 1;
        x.toggleAttribute("data-now", n === v.at);
        x.toggleAttribute("data-past", n < v.at);
      }
      const on = new Set(v.canvas?.on);
      for (const x of toggles) {
        const lit = on.has(keyOf(x.dataset.toggle));
        x.toggleAttribute("data-on", lit);
        x.setAttribute("aria-pressed", String(lit));
      }
      for (const x of values) {
        const text = v.canvas?.values[keyOf(x.dataset.value)];
        if (text !== undefined && x.textContent !== text) x.textContent = text;
      }
      if (moved)
        requestAnimationFrame(() => stops.find((x) => x.hasAttribute("data-now"))?.scrollIntoView({ block: "center", behavior: calm.matches ? "auto" : "smooth" }));
    },
    point(id) {
      const x = all("data-id").find((x) => x.dataset.id === id);
      if (x) flash(x);
    },
  };
}
