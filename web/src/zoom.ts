// Pinch to zoom and pan, for wide content (tables, code, diffs, screens) and for the terminal.
//
// A zoomer owns a box and the content inside it. The content keeps its natural size and is
// scaled with a CSS transform. It opens at a readable scale (never smaller than needed to fit
// the box's width, never larger than its natural size), so text stays legible on a phone and wide
// content is panned sideways rather than shrunk. Two fingers zoom around the point between them
// and pan, down to the whole width. A double tap switches between the readable scale and the
// whole width. On a desktop, ctrl + wheel (a trackpad pinch) zooms and a sideways wheel pans.

import { extractBoxCopy } from "./boxcopy";
import { copyRendered, copyText, h } from "./dom";
import { checkIcon, copyIcon } from "./icons";
import { zoomLocked } from "./zoomlock";

const MAX_SCALE = 5;
const DOUBLE_TAP_MS = 300;
const TAP_SLOP = 10;

interface ZoomOptions {
  /** The box's height follows the content's scaled height (chat), rather than being fixed. */
  autoHeight: boolean;
  /** One finger pans in any direction while the content is taller than the box (full screen and
   * terminal). Otherwise a sideways drag pans and an up-or-down drag scrolls the page, or calls
   * `onDrag`. */
  oneFingerPan: boolean;
  /** The scale the content opens at, and that a double tap returns to. */
  readableScale: number;
  /** One finger dragging up or down while the content is not taller than the box (terminal
   * scrollback). */
  onDrag?: (dy: number) => void;
  /** The page should scroll by this much to keep the pinched point under the fingers. */
  onVerticalShift?: (dy: number) => void;
  /** Called when the user finishes changing the zoom. */
  onZoomEnd?: (scale: number) => void;
  /** How far a pinch can zoom out when that is past the whole width: content that is laid out
   * again at the scale the pinch ends on (a terminal fitted to the screen). */
  minScale?: number;
}

interface Point {
  x: number;
  y: number;
}

/** What was under a point, to keep it there while the page around it changes size. A text anchor
 * follows its caret through rewrapping; an element anchor follows the element's top left. */
export type FocalAnchor =
  | { kind: "text"; node: Text; offset: number; dy: number }
  | { kind: "element"; el: HTMLElement; dy: number };

function caretAt(x: number, y: number): { node: Node; offset: number } | null {
  const pos = document.caretPositionFromPoint?.(x, y);
  if (pos) return { node: pos.offsetNode, offset: pos.offset };
  const range = document.caretRangeFromPoint?.(x, y);
  return range ? { node: range.startContainer, offset: range.startOffset } : null;
}

function focalRect(anchor: FocalAnchor): DOMRect | null {
  if (anchor.kind === "element") return anchor.el.isConnected ? anchor.el.getBoundingClientRect() : null;
  if (!anchor.node.isConnected) return null;
  const range = document.createRange();
  range.setStart(anchor.node, Math.min(anchor.offset, anchor.node.data.length));
  range.collapse(true);
  const rect = range.getBoundingClientRect();
  return rect.width || rect.height ? rect : null;
}

/** Captures the text caret or element under (`x`, `y`) inside `root`, for `keepFocal`. */
export function captureFocal(root: HTMLElement, x: number, y: number): FocalAnchor | null {
  const caret = caretAt(x, y);
  if (caret?.node.nodeType === Node.TEXT_NODE && root.contains(caret.node)) {
    const range = document.createRange();
    range.setStart(caret.node, caret.offset);
    range.collapse(true);
    const rect = range.getBoundingClientRect();
    if (rect.width || rect.height) {
      return { kind: "text", node: caret.node as Text, offset: caret.offset, dy: rect.top - y };
    }
  }
  const hit = document.elementFromPoint(x, y);
  if (!(hit instanceof HTMLElement) || hit === root || !root.contains(hit)) return null;
  const el = hit.closest<HTMLElement>(".turn") ?? hit;
  const rect = el.getBoundingClientRect();
  return { kind: "element", el, dy: rect.top - y };
}

/** Scrolls `scroller` so the captured point stays at the same height under `y`. False when it has gone away. */
export function keepFocal(scroller: HTMLElement, anchor: FocalAnchor | null, y: number): boolean {
  if (!anchor) return false;
  const rect = focalRect(anchor);
  if (!rect) return false;
  scroller.scrollTop += rect.top - (y + anchor.dy);
  return true;
}

export class Zoomer {
  scale = 1;
  x = 0;
  y = 0;
  /** The scale that shows the content's whole width. */
  private fit = 1;
  /** Whether the user chose the current scale, rather than the zoomer. */
  private chosen = false;
  private observer: ResizeObserver;
  private ac = new AbortController();
  private wheelEnd = 0;

  constructor(
    readonly box: HTMLElement,
    readonly content: HTMLElement,
    readonly opts: ZoomOptions,
  ) {
    box.classList.add("zoom-box");
    content.classList.add("zoom-content");
    this.observer = new ResizeObserver(() => this.layout());
    this.observer.observe(box);
    this.observer.observe(content);
    this.listen();
  }

  dispose() {
    clearTimeout(this.wheelEnd);
    this.wheelEnd = 0;
    this.observer.disconnect();
    this.ac.abort();
    this.box.classList.remove("zoom-box", "zoomed", "more-left", "more-right");
  }

  /** True when the user has a non-collapsed text selection inside this box, so single-finger
   * touches do not fight selection handles or reset the selection. */
  private hasSelection(): boolean {
    const sel = window.getSelection();
    if (!sel || sel.isCollapsed) return false;
    return (
      (sel.anchorNode !== null && this.box.contains(sel.anchorNode)) ||
      (sel.focusNode !== null && this.box.contains(sel.focusNode))
    );
  }

  private natural() {
    return { w: Math.max(this.content.offsetWidth, 1), h: Math.max(this.content.offsetHeight, 1) };
  }

  /** The scale the content opens at. */
  private readable() {
    return Math.max(this.fit, Math.min(1, this.opts.readableScale));
  }

  /** Recomputes the scales after the box or the content changed size. */
  layout() {
    const bw = this.box.clientWidth;
    if (bw === 0) return;
    this.fit = Math.min(1, bw / this.natural().w);
    if (!this.chosen) this.scale = this.readable();
    else if (this.scale < this.fit) this.scale = this.fit;
    this.apply();
  }

  /** Returns to the readable scale at the content's top left. */
  reset() {
    this.chosen = false;
    this.x = 0;
    this.y = 0;
    this.layout();
  }

  /** Shows the content at `scale` with the content point (`cx`, `cy`) in the middle of the box. */
  view(scale: number, cx: number, cy: number) {
    this.scale = Math.min(MAX_SCALE, Math.max(this.fit, scale));
    this.x = this.box.clientWidth / 2 - cx * this.scale;
    this.y = this.box.clientHeight / 2 - cy * this.scale;
    this.apply();
  }

  /** Pans just enough to bring the content point (`cx`, `cy`) into view, keeping the scale and a
   * view that already shows it. */
  reveal(cx: number, cy: number) {
    const px = cx * this.scale;
    const py = cy * this.scale;
    const w = this.box.clientWidth;
    const h = this.box.clientHeight;
    if (px + this.x >= 0 && px + this.x <= w && py + this.y >= 0 && py + this.y <= h) return;
    this.x = w / 2 - px;
    this.y = h / 2 - py;
    this.apply();
  }

  private overflowsX() {
    return this.natural().w * this.scale > this.box.clientWidth + 1;
  }

  private overflowsY() {
    return !this.opts.autoHeight && this.natural().h * this.scale > this.box.clientHeight + 1;
  }

  private doubleTap(at: Point) {
    if (zoomLocked()) return;
    const from = { scale: this.scale, x: this.x, y: this.y };
    const readable = this.readable();
    // At the readable scale: show the whole width. Anywhere else: back to readable, at the tap.
    const target = Math.abs(this.scale - readable) < 0.01 && readable > this.fit + 0.01 ? this.fit : readable;
    if (Math.abs(target - this.scale) < 0.01) return;
    this.chosen = true;
    this.zoomTo(target, from, at, at);
    this.opts.onZoomEnd?.(this.scale);
  }

  private clamp() {
    const { w, h } = this.natural();
    const bw = this.box.clientWidth;
    const bh = this.opts.autoHeight ? h * this.scale : this.box.clientHeight;
    this.x = Math.min(0, Math.max(this.x, Math.min(0, bw - w * this.scale)));
    this.y = Math.min(0, Math.max(this.y, Math.min(0, bh - h * this.scale)));
  }

  private apply() {
    this.clamp();
    const { w, h } = this.natural();
    if (this.opts.autoHeight) this.box.style.height = `${Math.ceil(h * this.scale)}px`;
    this.content.style.transform = `translate(${this.x}px, ${this.y}px) scale(${this.scale})`;
    this.box.classList.toggle("zoomed", this.scale > this.readable() + 0.01);
    this.box.classList.toggle("more-left", this.x < -1);
    this.box.classList.toggle("more-right", this.x + w * this.scale > this.box.clientWidth + 1);
  }

  /** Zooms to `scale`, keeping the content point that was under `at` (box coordinates, when
   * the content was at `from`) under `to`. */
  private zoomTo(scale: number, from: { scale: number; x: number; y: number }, at: Point, to: Point) {
    const cx = (at.x - from.x) / from.scale;
    const cy = (at.y - from.y) / from.scale;
    this.scale = Math.min(MAX_SCALE, Math.max(Math.min(this.fit, this.opts.minScale ?? this.fit), scale));
    this.x = to.x - cx * this.scale;
    this.y = to.y - cy * this.scale;
    // Lay the box out at its new height first: scrolling before that can clamp against the old
    // height. The midpoint is in box coordinates, so this also pans with the fingers.
    this.apply();
    if (this.opts.autoHeight && this.opts.onVerticalShift) {
      this.opts.onVerticalShift(cy * this.scale - to.y);
    }
  }

  private local(t: { clientX: number; clientY: number }): Point {
    const r = this.box.getBoundingClientRect();
    return { x: t.clientX - r.left, y: t.clientY - r.top };
  }

  private listen() {
    let pinch: { d0: number; m0: Point; s0: number; x0: number; y0: number } | null = null;
    type Axis = "x" | "y" | "both" | null;
    let single: { start: Point; last: Point; time: number; moved: boolean; axis: Axis } | null = null;
    let lastTap = 0;
    // The inline touch-action before a pinch took the gesture away from the browser. One finger
    // keeps the browser's native scrolling; a second finger claims the gesture for the zoomer.
    let claimedTouch: string | null = null;

    const two = (e: TouchEvent) => {
      const a = this.local(e.touches[0]);
      const b = this.local(e.touches[1]);
      return { d: Math.hypot(a.x - b.x, a.y - b.y) || 1, m: { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 } };
    };
    const claimTouch = () => {
      if (claimedTouch !== null) return;
      claimedTouch = this.box.style.touchAction;
      this.box.style.touchAction = "none";
    };
    const releaseTouch = () => {
      if (claimedTouch === null) return;
      this.box.style.touchAction = claimedTouch;
      claimedTouch = null;
    };

    const sig = this.ac.signal;

    this.box.addEventListener(
      "touchstart",
      (e) => {
        if (e.touches.length >= 2) {
          if (zoomLocked()) {
            pinch = null;
            single = null;
            releaseTouch();
            return;
          }
          const { d, m } = two(e);
          pinch = { d0: d, m0: m, s0: this.scale, x0: this.x, y0: this.y };
          single = null;
          claimTouch();
          if (e.cancelable) e.preventDefault();
        } else if (e.touches.length === 1) {
          if (this.hasSelection()) {
            single = null;
            return;
          }
          const p = this.local(e.touches[0]);
          single = { start: p, last: p, time: Date.now(), moved: false, axis: null };
        }
      },
      { passive: false, signal: sig },
    );

    this.box.addEventListener(
      "touchmove",
      (e) => {
        if (pinch && e.touches.length >= 2) {
          if (zoomLocked()) {
            pinch = null;
            releaseTouch();
            return;
          }
          if (e.cancelable) e.preventDefault();
          const { d, m } = two(e);
          this.chosen = true;
          this.zoomTo(pinch.s0 * (d / pinch.d0), { scale: pinch.s0, x: pinch.x0, y: pinch.y0 }, pinch.m0, m);
          return;
        }
        if (!single || e.touches.length !== 1 || this.hasSelection()) return;
        const p = this.local(e.touches[0]);
        const dx = p.x - single.last.x;
        const dy = p.y - single.last.y;
        const tx = p.x - single.start.x;
        const ty = p.y - single.start.y;
        if (Math.hypot(tx, ty) > TAP_SLOP) single.moved = true;
        single.last = p;
        if (single.axis === null && single.moved) {
          if (this.opts.oneFingerPan && this.overflowsY()) single.axis = "both";
          else single.axis = Math.abs(tx) > Math.abs(ty) ? "x" : "y";
        }
        if (single.axis === "both") {
          if (e.cancelable) e.preventDefault();
          this.x += dx;
          this.y += dy;
          this.apply();
        } else if (single.axis === "x") {
          if (e.cancelable) e.preventDefault();
          this.x += dx;
          this.apply();
        } else if (single.axis === "y" && this.opts.onDrag) {
          if (e.cancelable) e.preventDefault();
          this.opts.onDrag(dy);
        }
      },
      { passive: false, signal: sig },
    );

    this.box.addEventListener(
      "touchend",
      (e) => {
        if (pinch && e.touches.length < 2) {
          pinch = null;
          releaseTouch();
          if (!zoomLocked()) this.opts.onZoomEnd?.(this.scale);
        } else if (e.touches.length < 2) {
          releaseTouch();
        }
        if (e.touches.length === 0 && single && !single.moved && !this.hasSelection() && Date.now() - single.time < 250) {
          const now = Date.now();
          if (now - lastTap < DOUBLE_TAP_MS) {
            this.doubleTap(single.start);
            lastTap = 0;
            if (e.cancelable) e.preventDefault();
          } else {
            lastTap = now;
          }
        }
        if (e.touches.length === 0) single = null;
      },
      { signal: sig },
    );
    this.box.addEventListener(
      "touchcancel",
      () => {
        if (pinch && !zoomLocked()) this.opts.onZoomEnd?.(this.scale);
        pinch = null;
        single = null;
        releaseTouch();
      },
      { signal: sig },
    );

    this.box.addEventListener(
      "wheel",
      (e) => {
        if (e.ctrlKey) {
          if (zoomLocked()) return;
          e.preventDefault();
          const at = this.local(e);
          const from = { scale: this.scale, x: this.x, y: this.y };
          this.chosen = true;
          this.zoomTo(this.scale * Math.exp(-e.deltaY * 0.01), from, at, at);
          clearTimeout(this.wheelEnd);
          this.wheelEnd = window.setTimeout(() => this.opts.onZoomEnd?.(this.scale), 300);
        } else if (Math.abs(e.deltaX) > Math.abs(e.deltaY) && this.overflowsX()) {
          e.preventDefault();
          this.x -= e.deltaX;
          this.apply();
        }
      },
      { passive: false, signal: sig },
    );
  }
}

const COPY_FEEDBACK_MS = 1500;
const zoomDisposers = new WeakMap<HTMLElement, () => void>();

/** Copies a wide box's content cleanly to the clipboard. */
function copyBoxContent(content: HTMLElement): Promise<boolean> {
  const payload = extractBoxCopy(content);
  if (payload.kind === "rendered") {
    return copyRendered({ html: payload.html, text: payload.text }, payload.label);
  }
  return copyText(payload.text, payload.label);
}

/** Disconnects the `Zoomer` and timers attached to a `zoomBox` before removing it from the DOM. */
export function disposeZoomBox(wrap: HTMLElement) {
  zoomDisposers.get(wrap)?.();
  zoomDisposers.delete(wrap);
}

/** Disposes every `zoomBox` inside `root` before replacing or removing its DOM subtree. */
export function disposeZoomBoxes(root: ParentNode) {
  for (const wrap of root.querySelectorAll<HTMLElement>(".zwrap")) disposeZoomBox(wrap);
}

/** Puts wide content in a zoomable box with Copy and Full screen buttons, for the chat. */
export function zoomBox(
  content: HTMLElement,
  scroller: () => HTMLElement | null,
  onFullscreen?: (copy: HTMLElement) => void,
): HTMLElement {
  const box = document.createElement("div");
  box.className = "zbox";
  let copyTimer = 0;
  const copyBtn = h(
    "button",
    {
      type: "button",
      class: "zbox-btn zbox-copy",
      title: "Copy",
      "aria-label": "Copy",
      onclick: (e: Event) => {
        e.stopPropagation();
        void copyBoxContent(content).then((ok) => {
          if (!ok || !copyBtn.isConnected) return;
          clearTimeout(copyTimer);
          copyBtn.classList.add("copied");
          copyBtn.replaceChildren(checkIcon());
          copyTimer = window.setTimeout(() => {
            copyBtn.classList.remove("copied");
            copyBtn.replaceChildren(copyIcon());
          }, COPY_FEEDBACK_MS);
        });
      },
    },
    copyIcon(),
  );
  const expand = h(
    "button",
    {
      type: "button",
      class: "zbox-btn zbox-expand",
      title: "Full screen",
      "aria-label": "Full screen",
      onclick: (e: Event) => {
        e.stopPropagation();
        openFullscreen(content, onFullscreen);
      },
    },
    "⤢",
  );
  const actions = h("div", { class: "zbox-actions" }, copyBtn, expand);
  box.append(content);
  const wrap = document.createElement("div");
  wrap.className = "zwrap";
  wrap.append(box, actions);
  const z = new Zoomer(box, content, {
    autoHeight: true,
    oneFingerPan: false,
    readableScale: 1,
    onVerticalShift: (dy) => {
      const s = scroller();
      if (s) s.scrollTop += dy;
    },
  });
  zoomDisposers.set(wrap, () => {
    clearTimeout(copyTimer);
    z.dispose();
  });
  return wrap;
}

/** Shows a copy of `content` full screen, with Copy (and Wrap for preformatted text) in its top
 * bar and background page selection isolated so Select all captures only this content. */
function openFullscreen(content: HTMLElement, onOpen?: (copy: HTMLElement) => void) {
  const copy = content.cloneNode(true) as HTMLElement;
  copy.style.transform = "";
  let copyTimer = 0;
  const copyLabel = h("span", null, "Copy");
  const copyBtn = h(
    "button",
    {
      type: "button",
      class: "fullscreen-btn",
      title: "Copy",
      "aria-label": "Copy",
      onclick: () => {
        void copyBoxContent(copy).then((ok) => {
          if (!ok || !copyBtn.isConnected) return;
          clearTimeout(copyTimer);
          copyBtn.classList.add("copied");
          copyLabel.textContent = "Copied";
          copyBtn.replaceChildren(checkIcon(), copyLabel);
          copyTimer = window.setTimeout(() => {
            copyBtn.classList.remove("copied");
            copyLabel.textContent = "Copy";
            copyBtn.replaceChildren(copyIcon(), copyLabel);
          }, COPY_FEEDBACK_MS);
        });
      },
    },
    copyIcon(),
    copyLabel,
  );
  let wrapped = false;
  let handle: FullscreenHandle | null = null;
  const wrapBtn =
    copy.tagName === "PRE"
      ? h(
          "button",
          {
            type: "button",
            class: "fullscreen-btn",
            "aria-pressed": "false",
            title: "Wrap long lines",
            onclick: () => {
              wrapped = !wrapped;
              wrapBtn?.setAttribute("aria-pressed", String(wrapped));
              wrapBtn?.classList.toggle("on", wrapped);
              copy.classList.toggle("wrapped", wrapped);
              handle?.setZoom(!wrapped);
            },
          },
          "Wrap",
        )
      : null;
  const bar = h("div", { class: "fullscreen-actions" }, copyBtn, wrapBtn);
  handle = showFullscreen(copy, {
    zoom: true,
    readableScale: 1,
    bar,
    onClose: () => clearTimeout(copyTimer),
  });
  onOpen?.(copy);
}

interface FullscreenOptions {
  /** Pan and pinch (true), or scroll like a page (false). */
  zoom: boolean;
  /** The scale it opens at, when zoomed, as for `Zoomer`. */
  readableScale?: number;
  /** A bar along the top, beside the close button. */
  bar?: HTMLElement;
  /** Called once when the overlay closes. */
  onClose?: () => void;
}

interface FullscreenHandle {
  setZoom(on: boolean): void;
}

/** Fullscreen views opened, numbering each one's history entry. */
let fullscreens = 0;
const fullscreenStack: HTMLElement[] = [];
const hiddenInert = new Map<HTMLElement, boolean>();

/** Keeps background layers inert and non-selectable while a modal overlay (lock screen or
 * fullscreen view) is open, so Select all and keyboard focus stay within the active overlay. */
export function syncModalIsolation() {
  const lock = document.body.querySelector<HTMLElement>(":scope > .lock-screen");
  const top = lock ?? fullscreenStack.at(-1) ?? null;
  if (!top) {
    for (const [el, prev] of hiddenInert) {
      el.inert = prev;
      delete el.dataset.fullscreenHidden;
    }
    hiddenInert.clear();
    return;
  }
  if (hiddenInert.has(top)) {
    top.inert = hiddenInert.get(top)!;
    delete top.dataset.fullscreenHidden;
    hiddenInert.delete(top);
  }
  if (lock) {
    const sel = window.getSelection();
    if (sel && !sel.isCollapsed && sel.anchorNode && !lock.contains(sel.anchorNode)) {
      sel.removeAllRanges();
    }
  }
  for (const child of Array.from(document.body.children)) {
    if (!(child instanceof HTMLElement) || child === top) continue;
    const isHiddenUnderTop = lock
      ? child.id !== "toasts"
      : child.id === "app" ||
        child.classList.contains("session-page") ||
        child.classList.contains("fullscreen");
    if (!isHiddenUnderTop) {
      if (hiddenInert.has(child)) {
        child.inert = hiddenInert.get(child)!;
        delete child.dataset.fullscreenHidden;
        hiddenInert.delete(child);
      }
      continue;
    }
    if (!hiddenInert.has(child)) hiddenInert.set(child, child.inert);
    child.inert = true;
    child.dataset.fullscreenHidden = "1";
  }
}

/** Shows `content` over the whole page until the close button or the phone's back gesture. */
export function showFullscreen(content: HTMLElement, opts: FullscreenOptions): FullscreenHandle {
  const overlay = h("div", { class: "fullscreen", role: "dialog", "aria-modal": "true" });
  const close = h("button", { type: "button", class: "fullscreen-close", "aria-label": "Close" }, "✕");
  const box = h("div", { class: opts.zoom ? "fullscreen-box" : "fullscreen-box scrolls" }, content);
  overlay.append(box);
  if (opts.bar) {
    opts.bar.classList.add("fullscreen-bar");
    overlay.append(opts.bar);
    overlay.classList.add("has-bar");
  }
  overlay.append(close);
  document.body.append(overlay);
  fullscreenStack.push(overlay);
  syncModalIsolation();

  let z: Zoomer | null = null;
  const setZoom = (on: boolean) => {
    if (on) {
      box.classList.remove("scrolls");
      if (!z) {
        z = new Zoomer(box, content, { autoHeight: false, oneFingerPan: true, readableScale: opts.readableScale ?? 1 });
        // Scaled before the first paint, not a frame later when the size observer reports.
        z.layout();
      }
    } else {
      z?.dispose();
      z = null;
      content.style.transform = "";
      box.classList.add("scrolls");
      box.scrollTop = 0;
      box.scrollLeft = 0;
    }
  };
  setZoom(opts.zoom);

  const onKeyDown = (e: KeyboardEvent) => {
    if (fullscreenStack.at(-1) !== overlay) return;
    if ((e.ctrlKey || e.metaKey) && !e.altKey && e.key.toLowerCase() === "a") {
      const active = document.activeElement;
      if (active instanceof HTMLInputElement || active instanceof HTMLTextAreaElement) return;
      if (document.querySelector(".lock-screen, .sheet-backdrop")) return;
      const sel = window.getSelection();
      if (!sel) return;
      e.preventDefault();
      const range = document.createRange();
      range.selectNodeContents(content);
      sel.removeAllRanges();
      sel.addRange(range);
    }
  };
  window.addEventListener("keydown", onKeyDown);

  // The phone's back gesture closes it rather than leaving the page; going back to its own history
  // entry (a sheet opened over it closing) leaves it open.
  const id = ++fullscreens;
  const shut = () => {
    if ((history.state as { fullscreen?: number } | null)?.fullscreen === id) return;
    z?.dispose();
    z = null;
    opts.onClose?.();
    overlay.remove();
    const idx = fullscreenStack.lastIndexOf(overlay);
    if (idx >= 0) fullscreenStack.splice(idx, 1);
    syncModalIsolation();
    window.removeEventListener("popstate", shut);
    window.removeEventListener("keydown", onKeyDown);
  };
  close.addEventListener("click", () => history.back());
  history.pushState({ fullscreen: id }, "");
  window.addEventListener("popstate", shut);
  return { setZoom };
}
