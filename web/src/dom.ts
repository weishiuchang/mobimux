// Small DOM helpers. Text is always set as text, never parsed as HTML.

type Child = Node | string | null | undefined | false;
type Attrs = Record<string, string | boolean | number | ((e: Event) => void) | undefined>;

/** A labelled on/off switch, the whole row tappable. `differs` marks a session's switch that is
 * not at the default from Settings; with `reset`, the mark is a button that puts it back. */
export function switchRow(
  label: string,
  hint: string,
  on: boolean,
  disabled: boolean,
  change: (on: boolean) => void,
  differs = false,
  reset?: () => void,
): HTMLElement {
  const mark = differs
    ? reset
      ? h(
          "button",
          {
            type: "button",
            class: "differs",
            title: "Reset to the default from Settings",
            onclick: (e: Event) => {
              e.preventDefault();
              e.stopPropagation();
              reset();
            },
          },
          "≠ default",
        )
      : h("span", { class: "differs", title: "Not the default from Settings" }, "≠ default")
    : null;
  const row = h(
    "label",
    { class: `switch-row${disabled ? " off" : ""}` },
    h(
      "span",
      { class: "switch-text" },
      h("div", null, label, mark),
      hint ? h("div", { class: "hint" }, hint) : null,
    ),
    h("input", {
      type: "checkbox",
      role: "switch",
      class: "switch",
      checked: on,
      disabled,
      onchange: (e: Event) => change((e.target as HTMLInputElement).checked),
    }),
  );
  // Settings search indexes switches by their label and hint wherever they appear.
  row.dataset.settingsSearch = `${label} ${hint}`;
  return row;
}

export function h<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  attrs?: Attrs | null,
  ...children: Child[]
): HTMLElementTagNameMap[K] {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs ?? {})) {
    if (v === undefined || v === false) continue;
    if (typeof v === "function") el.addEventListener(k.replace(/^on/, ""), v);
    else if (v === true) el.setAttribute(k, "");
    else el.setAttribute(k, String(v));
  }
  for (const c of children) {
    if (c === null || c === undefined || c === false) continue;
    el.append(typeof c === "string" ? document.createTextNode(c) : c);
  }
  return el;
}

/** `field` with ✕ at its end, shown while it holds text (the stylesheet tells by its placeholder
 * showing): a tap empties it as typing would, so whatever follows its typing follows, and keeps the
 * focus (and a phone's keyboard) in it. Put this in the page in the field's place. */
export function clearable(field: HTMLInputElement | HTMLTextAreaElement): HTMLElement {
  field.classList.add("clearable-field");
  if (!field.placeholder) field.placeholder = " ";
  const clear = h("button", { type: "button", class: "icon clear-field", tabindex: "-1", title: "Clear", "aria-label": "Clear" }, "✕");
  const keepFocus = (e: Event) => e.preventDefault();
  clear.addEventListener("pointerdown", keepFocus);
  clear.addEventListener("mousedown", keepFocus);
  clear.addEventListener("click", () => {
    field.value = "";
    field.dispatchEvent(new Event("input", { bubbles: true }));
    field.focus();
  });
  return h("span", { class: `clearable ${field.tagName === "TEXTAREA" ? "multi" : "single"}` }, field, clear);
}

export function toast(text: string, kind: "info" | "error" = "info") {
  const box = document.getElementById("toasts");
  if (!box || !text) return;
  const t = h("div", { class: `toast ${kind}` }, text);
  box.append(t);
  setTimeout(() => t.remove(), kind === "error" ? 6000 : 3000);
}

/** A length of time in seconds, to the minute past an hour: "4m 12s", "3h 5m", "2d 4h". */
export function duration(s: number): string {
  const d = Math.floor(s / 86400);
  const hrs = Math.floor((s % 86400) / 3600);
  const m = Math.floor((s % 3600) / 60);
  if (d) return `${d}d ${hrs}h`;
  if (hrs) return `${hrs}h ${m}m`;
  if (!m) return `${Math.floor(s % 60)}s`;
  return `${m}m ${Math.floor(s % 60)}s`;
}

/** Shortens a path: the home folder becomes `~`, and the middle gives way past `max`. */
export function shortPath(path: string, home: string, max = 40): string {
  let p = home && (path === home || path.startsWith(home + "/")) ? "~" + path.slice(home.length) : path;
  if (p.length > max) {
    const keep = Math.floor((max - 1) / 2);
    p = p.slice(0, keep) + "…" + p.slice(p.length - keep);
  }
  return p;
}

// A second finger anywhere starts a pinch, not a long press on whichever element the first finger
// touched. Tracked for the document because the two touches can have different targets.
let touchGesture = 0;
let multiTouch = false;
if (typeof document !== "undefined") {
  document.addEventListener(
    "touchstart",
    (e) => {
      if (e.touches.length === 1) multiTouch = false;
      else if (e.touches.length > 1) {
        multiTouch = true;
        touchGesture++;
      }
    },
    { capture: true, passive: true },
  );
  document.addEventListener("touchcancel", () => (multiTouch = false), { capture: true, passive: true });
  document.addEventListener(
    "pointerdown",
    (e) => {
      // A primary pointer starts a new gesture; a second finger's pointerdown is not primary.
      if (e.pointerType !== "touch" || e.isPrimary) multiTouch = false;
    },
    true,
  );
}

let clearTrailingClick: (() => void) | null = null;

/** Swallows the single synthetic click a browser may dispatch when a long-pressed finger lifts,
 * even if the long-press action shifted layout or moved another control under the finger. */
function suppressTrailingClick() {
  clearTrailingClick?.();
  let timer = 0;
  const done = () => {
    clearTimeout(timer);
    if (clearTrailingClick === done) clearTrailingClick = null;
    document.removeEventListener("click", stop, true);
    document.removeEventListener("pointerdown", onDown, true);
    window.removeEventListener("pointerup", arm, true);
    window.removeEventListener("pointercancel", arm, true);
  };
  const stop = (e: MouseEvent) => {
    e.preventDefault();
    e.stopPropagation();
    done();
  };
  const onDown = (e: PointerEvent) => {
    if (e.isPrimary) done();
  };
  const arm = () => {
    clearTimeout(timer);
    timer = window.setTimeout(done, 400);
  };
  clearTrailingClick = done;
  document.addEventListener("click", stop, true);
  document.addEventListener("pointerdown", onDown, true);
  window.addEventListener("pointerup", arm, true);
  window.addEventListener("pointercancel", arm, true);
}

/** Calls `fn` after the user holds a finger or the mouse on `el` for half a second without
 * moving it, and not when the hold is part of a two-finger gesture. */
export function onLongPress(el: HTMLElement, fn: () => void) {
  let timer = 0;
  let fired = false;
  let gesture = 0;
  let start = { x: 0, y: 0 };
  const cancel = () => clearTimeout(timer);
  el.addEventListener("pointerdown", (e) => {
    fired = false;
    cancel();
    if (multiTouch) {
      // Suppress the click that may follow the gesture, but never open the menu.
      fired = true;
      return;
    }
    gesture = touchGesture;
    start = { x: e.clientX, y: e.clientY };
    timer = window.setTimeout(() => {
      fired = true;
      if (multiTouch || gesture !== touchGesture) return;
      suppressTrailingClick();
      navigator.vibrate?.(15);
      fn();
    }, 500);
  });
  el.addEventListener("pointermove", (e) => {
    if (Math.hypot(e.clientX - start.x, e.clientY - start.y) > 10) cancel();
  });
  el.addEventListener("pointerup", cancel);
  el.addEventListener("pointercancel", cancel);
  el.addEventListener("pointerleave", cancel);
  // The browser's own long-press menu (for links) would cover ours.
  el.addEventListener("contextmenu", (e) => e.preventDefault());
  // A long press, or a two-finger gesture, is not also a tap.
  el.addEventListener("click", (e) => {
    if (fired || multiTouch) {
      e.preventDefault();
      e.stopPropagation();
    }
  }, true);
}

/** Copies text to the clipboard and says so. */
export async function copyText(text: string, what = "Copied"): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    const area = h("textarea", { readonly: true, style: "position:fixed;opacity:0" });
    area.value = text;
    document.body.append(area);
    area.select();
    const ok = document.execCommand("copy");
    area.remove();
    if (!ok) {
      toast("Could not copy", "error");
      return false;
    }
  }
  toast(what);
  return true;
}

/** Opens the phone's share sheet for `text`, as a file when it is long; copies it where sharing
 * is not available. */
export async function shareText(title: string, text: string, fileName: string) {
  const file = new File([text], fileName, { type: "text/markdown" });
  const data: ShareData =
    text.length > 4000 && navigator.canShare?.({ files: [file] }) ? { title, files: [file] } : { title, text };
  if (navigator.share) {
    try {
      await navigator.share(data);
      return;
    } catch (e) {
      if ((e as DOMException).name === "AbortError") return;
    }
  }
  await copyText(text, "Copied to the clipboard");
}

/** A reply or turn for another app: its rendered HTML, and the same words as plain text. */
export interface RenderedShare {
  html: string;
  text: string;
  /** Optional extra CSS (such as MathML runtime rules) for standalone exported HTML. */
  css?: string;
}

/** Copies rendered content: its formatting where the clipboard takes HTML, the plain text
 * elsewhere. */
export async function copyRendered(content: RenderedShare, what = "Copied"): Promise<boolean> {
  if (navigator.clipboard?.write && typeof ClipboardItem !== "undefined") {
    try {
      await navigator.clipboard.write([
        new ClipboardItem({
          "text/html": new Blob([content.html], { type: "text/html" }),
          "text/plain": new Blob([content.text], { type: "text/plain" }),
        }),
      ]);
      toast(what);
      return true;
    } catch {
      // A browser may refuse HTML on the clipboard: the rendered words still copy below.
    }
  }
  return copyText(content.text, what);
}

/** A whole HTML document, so a long shared reply opens as it was rendered. */
function htmlDocument(title: string, body: string, extraCss = ""): string {
  const doc = document.implementation.createHTMLDocument(title);
  const style = doc.createElement("style");
  const mathCss = body.includes("<math")
    ? [
        extraCss || "math{font-family:math;font-style:normal;font-weight:normal}math.tml-display{display:block;display:block math}",
        ".math-block,.math-display{overflow-x:auto;overflow-y:hidden;padding:2px 0;margin:.5em 0;text-align:center}",
      ].join("\n")
    : "";
  style.textContent = [
    "body{font:16px/1.45 system-ui,sans-serif;max-width:52em;margin:1em auto;padding:0 12px}",
    "code,pre{font-family:ui-monospace,monospace}",
    "pre{white-space:pre-wrap}",
    "table{border-collapse:collapse}",
    "th,td{border:1px solid;padding:4px 8px;text-align:left;vertical-align:top}",
    mathCss,
  ].join("");
  doc.head.append(style);
  doc.body.innerHTML = body;
  return `<!doctype html>\n${doc.documentElement.outerHTML}\n`;
}

/** Opens the phone's share sheet with a rendered reply or turn as text, as an HTML file when it
 * is long; where sharing is not available, copies it with its formatting. */
export async function shareRendered(title: string, content: RenderedShare, fileName: string) {
  const file = new File([htmlDocument(title, content.html, content.css)], fileName, { type: "text/html" });
  const data: ShareData =
    content.text.length > 4000 && navigator.canShare?.({ files: [file] }) ? { title, files: [file] } : { title, text: content.text };
  if (navigator.share) {
    try {
      await navigator.share(data);
      return;
    } catch (e) {
      if ((e as DOMException).name === "AbortError") return;
    }
  }
  await copyRendered(content, "Copied to the clipboard");
}

/** An address to read, with a button to copy it and, when `open`, one to open it. */
export function copyField(label: string, value: string, open: boolean): HTMLElement {
  return h(
    "div",
    { class: "copy-field" },
    h("div", { class: "copy-label" }, label),
    h("input", { type: "text", readonly: true, value, onfocus: (e: Event) => (e.target as HTMLInputElement).select() }),
    h(
      "div",
      { class: "copy-actions" },
      h("button", { class: "primary", onclick: () => copyText(value, `${label} copied`) }, "Copy"),
      open ? h("a", { class: "button", href: value, target: "_blank", rel: "noopener noreferrer" }, "Open") : null,
    ),
  );
}
