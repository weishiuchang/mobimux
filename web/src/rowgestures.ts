// Gestures on a home page row: swipe it left to show its actions, swipe it right for its own
// action (follow-ups), hold it to select it (and then tap others), and hold it then drag it onto
// a label chip to label it.

import { h } from "./dom";
import { tagIcon } from "./icons";

export interface RowAction {
  label: string;
  icon: Node;
  /** Styles the button: `new`, `pin`, `rename` or `end`. */
  kind: string;
  run: () => void;
}

interface Options {
  /** What the row is called, shown under the finger while it is dragged. */
  name: string;
  /** Shown under the row when it is swiped left. */
  actions: RowAction[];
  /** What a swipe to the right offers (follow-ups); null when the row has none. */
  right: { label: string; icon: Node; run: () => void } | null;
  /** The row's menu, for a right click. */
  menu: () => void;
  /** Whether the page is in selection mode: a tap then selects, and rows do not swipe. */
  selecting: () => boolean;
  /** Selects the row, or unselects it if it was: for a hold that does not move, and a tap while
   * selecting. */
  select: () => void;
  /** Gives the row's session the label it was dropped on (an element with `data-drop-label`). */
  drop: (label: string) => void;
  /** The user swiped a row open or used its right-hand action. */
  swiped: () => void;
}

/** How long a finger rests before the row is selected or lifts for a drag. */
const HOLD_MS = 450;
/** How far a finger moves before it counts as a swipe, a scroll or a drag. */
const SLOP = 10;
/** A swipe to the right past this far runs its action. */
const RIGHT_AT = 96;
/** Each action button's width. */
const ACTION_W = 76;
/** How far above the finger a dragged row's name rides, so the chip under the finger shows. */
const GHOST_LIFT = 56;
/** A swipe that starts this close to the screen's side belongs to the phone's back gesture. */
const EDGE = 24;

/** The row swiped open, by its key, so it stays open when the page draws the rows again. */
let openKey: string | null = null;
let closeOpen: (() => void) | null = null;
/** A finger or the mouse is on a row: the page waits to redraw until it lifts. */
let pressed = false;
const settled = new Set<() => void>();

// A tap anywhere but on the open row's actions closes it.
document.addEventListener(
  "pointerdown",
  (e) => {
    if (closeOpen && !(e.target instanceof Element && e.target.closest(".swipe.left"))) closeOpen();
  },
  true,
);

/** Whether a gesture on a row is under way, so the rows must not be drawn again yet. */
export function rowBusy(): boolean {
  return pressed;
}

/** Calls `fn` each time a gesture on a row ends. */
export function onRowSettled(fn: () => void): () => void {
  settled.add(fn);
  return () => settled.delete(fn);
}

/** Wraps `row` (the link that opens it) with its gestures. `key` names it across redraws. */
export function swipeRow(key: string, row: HTMLElement, o: Options): HTMLElement {
  const actions = h(
    "div",
    { class: "swipe-actions" },
    ...o.actions.map((a) =>
      h(
        "button",
        {
          class: `swipe-act ${a.kind}`,
          onclick: () => {
            close(true);
            a.run();
          },
        },
        a.icon,
        h("span", null, a.label),
      ),
    ),
  );
  const rightBg = o.right
    ? h("div", { class: "swipe-right", "aria-hidden": "true" }, o.right.icon, h("span", null, o.right.label))
    : null;
  const wrap = h("div", { class: "swipe", "data-key": key }, rightBg, actions, row);
  const width = ACTION_W * o.actions.length;
  let x = 0;

  const place = (v: number, animate: boolean) => {
    x = v;
    row.style.transition = animate ? "transform .18s ease-out" : "none";
    row.style.transform = v ? `translateX(${v}px)` : "";
    wrap.classList.toggle("left", v < 0);
    wrap.classList.toggle("right", v > 0);
    wrap.classList.toggle("right-ready", v >= RIGHT_AT);
  };
  function close(animate: boolean) {
    place(0, animate);
    if (openKey === key) {
      openKey = null;
      closeOpen = null;
    }
  }
  const open = () => {
    if (openKey !== key) closeOpen?.();
    place(-width, true);
    openKey = key;
    closeOpen = () => close(true);
  };
  if (openKey === key) {
    place(-width, false);
    closeOpen = () => close(true);
  }

  type Mode = "maybe" | "swipe" | "scroll" | "held" | "drag";
  let g: { id: number; x0: number; y0: number; base: number; edge: boolean; mode: Mode } | null = null;
  let holdTimer = 0;
  let ghost: HTMLElement | null = null;
  let over: HTMLElement | null = null;
  let eatClick = false;

  const dropTarget = (e: PointerEvent) => document.elementFromPoint(e.clientX, e.clientY)?.closest<HTMLElement>("[data-drop-label]") ?? null;

  const startDrag = (e: PointerEvent) => {
    ghost = h("div", { class: "drag-ghost", "aria-hidden": "true" }, tagIcon(), o.name);
    document.body.append(ghost);
    document.body.classList.add("dragging-row");
    wrap.classList.add("dragging");
    moveDrag(e);
  };
  const moveDrag = (e: PointerEvent) => {
    if (!ghost || !g) return;
    ghost.style.transform = `translate(${e.clientX}px, ${e.clientY - GHOST_LIFT}px) translateX(-50%)`;
    const t = dropTarget(e);
    if (t !== over) {
      over?.classList.remove("drop-over");
      t?.classList.add("drop-over");
      over = t;
    }
    // Near either end of the label chips, they scroll to show more.
    const bar = document.elementFromPoint(e.clientX, e.clientY)?.closest<HTMLElement>(".label-bar");
    if (bar) {
      const b = bar.getBoundingClientRect();
      if (e.clientX < b.left + 40) bar.scrollLeft -= 8;
      else if (e.clientX > b.right - 40) bar.scrollLeft += 8;
    }
  };
  const endDrag = (drop: boolean) => {
    const label = drop ? over?.dataset.dropLabel : undefined;
    over?.classList.remove("drop-over");
    over = null;
    ghost?.remove();
    ghost = null;
    document.body.classList.remove("dragging-row");
    wrap.classList.remove("dragging");
    if (label !== undefined) o.drop(label);
  };

  const onMove = (e: PointerEvent) => {
    if (!g || e.pointerId !== g.id) return;
    const dx = e.clientX - g.x0;
    const dy = e.clientY - g.y0;
    if (g.mode === "maybe") {
      if (!g.edge && !o.selecting() && Math.abs(dx) > SLOP && Math.abs(dx) > Math.abs(dy) * 1.2) {
        g.mode = "swipe";
        clearTimeout(holdTimer);
      } else if (Math.hypot(dx, dy) > SLOP) {
        g.mode = "scroll";
        clearTimeout(holdTimer);
      }
    } else if (g.mode === "held" && Math.hypot(dx, dy) > SLOP) {
      g.mode = "drag";
      wrap.classList.remove("held");
      startDrag(e);
    }
    if (g.mode === "swipe") {
      const most = o.right ? RIGHT_AT + 40 : 0;
      place(Math.max(-width - 24, Math.min(most, g.base + dx)), false);
    } else if (g.mode === "drag") moveDrag(e);
  };
  const onUp = (e: PointerEvent) => finish(e, false);
  const onCancel = (e: PointerEvent) => finish(e, true);
  const finish = (e: PointerEvent, cancelled: boolean) => {
    if (!g || e.pointerId !== g.id) return;
    clearTimeout(holdTimer);
    window.removeEventListener("pointermove", onMove);
    window.removeEventListener("pointerup", onUp);
    window.removeEventListener("pointercancel", onCancel);
    const mode = g.mode;
    g = null;
    wrap.classList.remove("held");
    eatClick = mode !== "maybe" && mode !== "scroll";
    if (mode === "swipe") {
      if (!cancelled && x <= -width / 2) {
        open();
        o.swiped();
      } else if (!cancelled && x >= RIGHT_AT && o.right) {
        close(true);
        o.swiped();
        o.right.run();
      } else close(true);
    } else if (mode === "held" && !cancelled) o.select();
    else if (mode === "drag") endDrag(!cancelled);
    pressed = false;
    for (const fn of settled) fn();
  };

  row.addEventListener("pointerdown", (e) => {
    if (e.pointerType === "mouse" && e.button !== 0) return;
    if (openKey && openKey !== key) closeOpen?.();
    g = { id: e.pointerId, x0: e.clientX, y0: e.clientY, base: x, edge: e.clientX < EDGE || e.clientX > innerWidth - EDGE, mode: "maybe" };
    pressed = true;
    eatClick = false;
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", onCancel);
    clearTimeout(holdTimer);
    holdTimer = window.setTimeout(() => {
      if (g?.mode !== "maybe") return;
      g.mode = "held";
      wrap.classList.add("held");
      navigator.vibrate?.(15);
    }, HOLD_MS);
  });
  // Once the row is held, swiped or dragged, the finger moves it, not the page.
  row.addEventListener(
    "touchmove",
    (e) => {
      if (g && (g.mode === "held" || g.mode === "drag" || g.mode === "swipe")) e.preventDefault();
    },
    { passive: false },
  );
  // The browser's own long-press menu (for links) would cover ours; a right click opens ours.
  row.addEventListener("contextmenu", (e) => {
    e.preventDefault();
    if (!g) o.menu();
  });
  // A swipe, hold or drag is not also a tap; a tap on a row swiped open closes it, and one while
  // selecting selects.
  row.addEventListener(
    "click",
    (e) => {
      if (eatClick || x !== 0 || o.selecting()) {
        e.preventDefault();
        e.stopPropagation();
        if (!eatClick && x !== 0) close(true);
        else if (!eatClick) o.select();
      }
      eatClick = false;
    },
    true,
  );
  return wrap;
}
