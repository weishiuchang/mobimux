// Agent text as Markdown. Agent output is untrusted: raw HTML is off, and the result is
// sanitized before it reaches the page.

import DOMPurify from "dompurify";
import MarkdownIt from "markdown-it";
import { hasLoadedMath, hydrateMath, loadMath, mathPlugin } from "./math";
import { disposeZoomBox, zoomBox } from "./zoom";

const md = new MarkdownIt({ html: false, linkify: true, breaks: false });
md.use(mathPlugin);

const pendingMath = new WeakMap<HTMLElement, Promise<void>>();
const sanitize = (html: string) => DOMPurify.sanitize(html);

let mathStyleText = "";
let mathStylePromise: Promise<void> | null = null;

/** Loads Temml's local-font MathML CSS lazily once and injects a single `<style>` sheet. */
function loadMathStyle(): Promise<void> {
  if (mathStyleText) return Promise.resolve();
  if (mathStylePromise) return mathStylePromise;
  mathStylePromise = import("./math.css?raw")
    .then((mod) => {
      mathStyleText = mod.default;
      if (typeof document !== "undefined" && !document.getElementById("mobimux-math-css")) {
        const style = document.createElement("style");
        style.id = "mobimux-math-css";
        style.textContent = mathStyleText;
        document.head.append(style);
      }
    })
    .catch(() => {
      mathStylePromise = null;
    });
  return mathStylePromise;
}

/** Ensures both Temml and its MathML styles are loaded (used before sharing a reply that still has
 * pending math placeholders). */
export async function ensureMathLoaded(): Promise<boolean> {
  const [engine] = await Promise.all([loadMath(), loadMathStyle()]);
  return engine !== null;
}

/** Loaded MathML runtime CSS for standalone exported HTML, empty when no math was rendered. */
export function mathExportCss(): string {
  return mathStyleText;
}

export { hasLoadedMath };

/** Resolves once lazy-loaded math inside `el` has hydrated, or null when already ready. */
export function whenMathReady(el: HTMLElement): Promise<void> | null {
  return pendingMath.get(el) ?? null;
}

/** The sanitized rendered Markdown, with the chat's links and images, in `div`. */
function renderBody(div: HTMLElement, text: string) {
  div.innerHTML = sanitize(md.render(text));
  // A web address written as code (`https://…`) is still a link: agents often write them so.
  for (const code of div.querySelectorAll("code")) {
    if (code.closest("pre, a")) continue;
    const url = webAddress(code.textContent ?? "");
    if (!url) continue;
    const link = document.createElement("a");
    link.href = url;
    code.replaceWith(link);
    link.append(code);
  }
  for (const a of div.querySelectorAll("a")) {
    a.target = "_blank";
    a.rel = "noopener noreferrer";
  }
  // An image named by a path is a file on the server: `linkFiles` loads it once it knows the path
  // is one. Web images are left to the page's policy (which blocks them).
  for (const img of div.querySelectorAll("img")) {
    const src = img.getAttribute("src") ?? "";
    if (!src || /^[a-z][\w+.-]*:/i.test(src)) continue;
    img.removeAttribute("src");
    try {
      img.dataset.path = decodeURI(src);
    } catch {
      img.replaceWith(img.alt);
    }
  }
  if (!hasLoadedMath() && div.querySelector(".math-pending")) {
    const done = Promise.all([hydrateMath(div, sanitize, disposeZoomBox), loadMathStyle()])
      .then(() => {})
      .finally(() => {
        if (pendingMath.get(div) === done) pendingMath.delete(div);
      });
    pendingMath.set(div, done);
  } else if (hasLoadedMath() && !mathStyleText && div.querySelector("math")) {
    void loadMathStyle();
  }
}

export function renderMarkdown(text: string, scroller: () => HTMLElement | null): HTMLElement {
  const div = document.createElement("div");
  div.className = "md";
  renderBody(div, text);
  for (const el of div.querySelectorAll<HTMLElement>("table, pre, .math-block")) {
    const parent = el.parentNode;
    if (!parent) continue;
    const marker = document.createComment("");
    parent.replaceChild(marker, el);
    parent.replaceChild(
      zoomBox(el, scroller, (copy) => {
        if (copy.classList.contains("math-pending") || copy.querySelector(".math-pending")) {
          void Promise.all([hydrateMath(copy, sanitize), loadMathStyle()]);
        }
      }),
      marker,
    );
  }
  return div;
}

/** A reply as it is shown, for sharing: the same rendered HTML without the chat's zoom boxes, and
 * images as their alt text, since a shared copy cannot reach mobimux's files or load what the
 * page's policy blocks. */
export function renderSharedMarkdown(text: string): HTMLElement {
  const div = document.createElement("div");
  div.className = "md";
  renderBody(div, text);
  for (const img of div.querySelectorAll("img")) img.replaceWith(img.alt || "");
  return div;
}

/** The text as a web address when it is exactly one (http or https), else null. */
function webAddress(text: string): string | null {
  const t = text.trim();
  if (!/^https?:\/\/\S+$/i.test(t)) return null;
  try {
    const u = new URL(t);
    return u.protocol === "http:" || u.protocol === "https:" ? u.href : null;
  } catch {
    return null;
  }
}
