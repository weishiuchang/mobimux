// Gestures on a home page row: swipe it left to show its actions, swipe it right for its own
// action (rename), hold it to select it (and then tap others), and hold it then drag it onto a
// label chip to label it.

import { h } from "./dom";
import { gearIcon, tagIcon } from "./icons";

export interface RowAction {
  label: string;
  icon: Node;
  /** Styles the button: `new`, `rename`, `free` or `end`. */
  kind: string;
  /** With this set, the first tap only arms the button, showing this label; the second runs it. */
  confirm?: string;
  run: () => void;
}

export type DropTarget = { kind: "label"; label: string } | { kind: "pane"; pane: string };

interface Options {
  /** What the row is called, shown under the finger while it is dragged. */
  name: string;
  /** Shown under the row when it is swiped left. */
  actions: RowAction[];
  /** Shown under the row when it is swiped right. */
  rightActions: RowAction[];
  /** The row's menu, for a right click. */
  menu: () => void;
  /** Whether the page is in selection mode: a tap then selects, and rows do not swipe. */
  selecting: () => boolean;
  /** Whether a hold selects the row and a drag moves it (default true). Off for rows that only
   * have swipe actions, such as a subprocess. */
  hold?: boolean;
  /** Selects the row, or unselects it if it was: for a hold that does not move, and a tap while
   * selecting. */
  select: () => void;
  /** Whether this screen can move into an agent session on a drop. */
  movable?: boolean;
  /** Accepts a shell dropped on this agent row (the target pane's key). */
  dropPane?: string;
  /** Labels a chip, or moves this shell into the agent row it was dropped on. */
  drop: (target: DropTarget) => void;
  /** The user swiped a row open or used its right-hand action. */
  swiped: () => void;
}

/** How long a finger rests before the row is selected or lifts for a drag. */
const HOLD_MS = 450;
/** How far a finger moves before it counts as a swipe, a scroll or a drag. */
const SLOP = 10;
/** Each action button's width. */
const ACTION_W = 76;
/** How far above the finger a dragged row's name rides, so the chip under the finger shows. */
const GHOST_LIFT = 56;
/** A swipe that starts this close to the screen's side belongs to the phone's back gesture. */
const EDGE = 24;

/** The open gear menu, so a second gear (or an outside tap) closes the first. */
let closeActions: (() => void) | null = null;

/** A small menu beside a row's gear: the row's swipe actions, for a mouse. */
function actionPopover(anchor: HTMLElement, name: string, items: RowAction[], closed: () => void) {
  closeActions?.();
  const pop = h(
    "div",
    { class: "row-actions", role: "menu", "aria-label": `Actions for ${name}` },
    ...items.map((a) => {
      let armed = false;
      const label = h("span", null, a.label);
      const button: HTMLButtonElement = h(
        "button",
        {
          class: `row-actions-item ${a.kind}`,
          role: "menuitem",
          onclick: () => {
            if (a.confirm && !armed) {
              armed = true;
              label.textContent = a.confirm;
              button.classList.add("armed");
              return;
            }
            closeActions?.();
            a.run();
          },
        },
        a.icon.cloneNode(true),
        label,
      );
      return button;
    }),
  );
  document.body.append(pop);
  const place = () => {
    const r = anchor.getBoundingClientRect();
    const left = Math.max(8, Math.min(r.right - pop.offsetWidth, window.innerWidth - pop.offsetWidth - 8));
    let top = r.bottom + 4;
    if (top + pop.offsetHeight > window.innerHeight - 8) top = Math.max(8, r.top - pop.offsetHeight - 4);
    pop.style.left = `${left}px`;
    pop.style.top = `${top}px`;
  };
  place();
  const onDown = (e: PointerEvent) => {
    if (e.target instanceof Node && !pop.contains(e.target) && !anchor.contains(e.target)) closeActions?.();
  };
  const onKey = (e: KeyboardEvent) => {
    if (e.key === "Escape") closeActions?.();
  };
  const onLeave = () => closeActions?.();
  document.addEventListener("pointerdown", onDown, true);
  document.addEventListener("keydown", onKey, true);
  window.addEventListener("scroll", onLeave, true);
  window.addEventListener("resize", onLeave);
  window.addEventListener("hashchange", onLeave);
  closeActions = () => {
    document.removeEventListener("pointerdown", onDown, true);
    document.removeEventListener("keydown", onKey, true);
    window.removeEventListener("scroll", onLeave, true);
    window.removeEventListener("resize", onLeave);
    window.removeEventListener("hashchange", onLeave);
    pop.remove();
    closed();
    closeActions = null;
  };
}

/** The row swiped open, by its key, so it stays open when the page draws the rows again. */
let openKey: string | null = null;
let openSide: "left" | "right" | null = null;
let closeOpen: (() => void) | null = null;
/** A finger or the mouse is on a row: the page waits to redraw until it lifts. */
let pressed = false;
const settled = new Set<() => void>();

// A tap anywhere but on the open row's actions closes it.
document.addEventListener(
  "pointerdown",
  (e) => {
    if (closeOpen && !(e.target instanceof Element && e.target.closest(".swipe-actions"))) closeOpen();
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
  const disarms: (() => void)[] = [];
  const buttons = (items: RowAction[], side: "left" | "right") =>
    h(
      "div",
      { class: `swipe-actions ${side}-actions` },
      ...items.map((a) => {
        let armed = false;
        const label = h("span", null, a.label);
        const button: HTMLButtonElement = h(
          "button",
          {
            class: `swipe-act ${a.kind}`,
            onclick: () => {
              if (a.confirm && !armed) {
                armed = true;
                label.textContent = a.confirm;
                button.classList.add("armed");
                return;
              }
              close(true);
              a.run();
            },
          },
          a.icon,
          label,
        );
        if (a.confirm) {
          disarms.push(() => {
            armed = false;
            label.textContent = a.label;
            button.classList.remove("armed");
          });
        }
        return button;
      }),
    );
  const left = o.actions.length ? buttons(o.actions, "left") : null;
  const right = o.rightActions.length ? buttons(o.rightActions, "right") : null;
  const wrap = h("div", { class: "swipe", "data-key": key, "data-drop-pane": o.dropPane }, right, left, row);
  // A mouse has no swipe: a small gear at the bottom right opens the same actions.
  const gearItems = [...o.rightActions, ...o.actions];
  if (gearItems.length) {
    const gear = h(
      "button",
      {
        class: "row-gear",
        title: "Actions",
        "aria-label": `Actions for ${o.name}`,
        "aria-haspopup": "menu",
        "aria-expanded": "false",
        onclick: (e: Event) => {
          e.preventDefault();
          e.stopPropagation();
          if (gear.getAttribute("aria-expanded") === "true") {
            closeActions?.();
            return;
          }
          actionPopover(gear, o.name, gearItems, () => {
            gear.setAttribute("aria-expanded", "false");
            wrap.classList.remove("actions-open");
          });
          gear.setAttribute("aria-expanded", "true");
          wrap.classList.add("actions-open");
        },
      },
      gearIcon(),
    );
    wrap.append(gear);
    wrap.classList.add("has-gear");
  }
  const leftWidth = ACTION_W * o.actions.length;
  const rightWidth = ACTION_W * o.rightActions.length;
  let x = 0;

  const place = (v: number, animate: boolean) => {
    x = v;
    row.style.transition = animate ? "transform .18s ease-out" : "none";
    row.style.transform = v ? `translateX(${v}px)` : "";
    wrap.classList.toggle("left", v < 0);
    wrap.classList.toggle("right", v > 0);
    wrap.classList.toggle("right-ready", rightWidth > 0 && v >= rightWidth / 2);
  };
  function close(animate: boolean) {
    place(0, animate);
    for (const disarm of disarms) disarm();
    if (openKey === key) {
      openKey = null;
      openSide = null;
      closeOpen = null;
    }
  }
  const open = (side: "left" | "right") => {
    if (openKey !== key) closeOpen?.();
    place(side === "left" ? -leftWidth : rightWidth, true);
    openKey = key;
    openSide = side;
    closeOpen = () => close(true);
  };
  if (openKey === key && openSide) {
    place(openSide === "left" ? -leftWidth : rightWidth, false);
    closeOpen = () => close(true);
  }

  type Mode = "maybe" | "swipe" | "scroll" | "held" | "drag";
  let g: { id: number; x0: number; y0: number; base: number; edge: boolean; mode: Mode } | null = null;
  let holdTimer = 0;
  let ghost: HTMLElement | null = null;
  let over: HTMLElement | null = null;
  let eatClick = false;

  const dropTarget = (e: PointerEvent) => {
    const el = document.elementFromPoint(e.clientX, e.clientY)?.closest<HTMLElement>("[data-drop-label], [data-drop-pane]") ?? null;
    if (el?.dataset.dropPane && (!o.movable || el.dataset.dropPane === key)) return null;
    return el;
  };

  const clearOver = () => {
    // A new gesture can start over the last drop target, before the first pointermove.
    document.querySelectorAll<HTMLElement>(".drop-over").forEach((el) => el.classList.remove("drop-over"));
    over = null;
  };
  const startDrag = (e: PointerEvent) => {
    clearOver();
    ghost = h("div", { class: "drag-ghost", "aria-hidden": "true" }, tagIcon(), o.name);
    document.body.append(ghost);
    document.body.classList.add("dragging-row");
    document.body.classList.toggle("moving-screen", !!o.movable);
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
    } else {
      const list = wrap.closest<HTMLElement>(".tree");
      const bounds = list?.getBoundingClientRect();
      if (bounds) {
        const margin = Math.min(96, bounds.height / 4);
        if (e.clientY < bounds.top + margin) list?.scrollBy({ top: -18 });
        else if (e.clientY > bounds.bottom - margin) list?.scrollBy({ top: 18 });
      }
    }
  };
  const endDrag = (drop: boolean) => {
    const label = drop ? over?.dataset.dropLabel : undefined;
    const paneKey = drop ? over?.dataset.dropPane : undefined;
    clearOver();
    ghost?.remove();
    ghost = null;
    document.body.classList.remove("dragging-row", "moving-screen");
    wrap.classList.remove("dragging");
    if (label !== undefined) o.drop({ kind: "label", label });
    else if (paneKey !== undefined) o.drop({ kind: "pane", pane: paneKey });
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
      const min = leftWidth > 0 ? -leftWidth - 24 : 0;
      const max = rightWidth > 0 ? rightWidth + 24 : 0;
      place(Math.max(min, Math.min(max, g.base + dx)), false);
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
      if (!cancelled && leftWidth > 0 && x <= -leftWidth / 2) {
        open("left");
        o.swiped();
      } else if (!cancelled && rightWidth > 0 && x >= rightWidth / 2) {
        open("right");
        o.swiped();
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
    if (o.hold !== false) {
      holdTimer = window.setTimeout(() => {
        if (g?.mode !== "maybe") return;
        g.mode = "held";
        wrap.classList.add("held");
        navigator.vibrate?.(15);
      }, HOLD_MS);
    }
  });
  // Once the row is held, swiped or dragged, the finger moves it, not the page.
  row.addEventListener(
    "touchmove",
    (e) => {
      if (g && (g.mode === "held" || g.mode === "drag" || g.mode === "swipe")) e.preventDefault();
    },
    { passive: false },
  );
  // The row is a link, which the browser would drag itself after a hold (Chrome does on large
  // Android screens, to drop it into another app; and with a mouse): its drag would take the
  // pointer away (`pointercancel`) and end ours.
  row.draggable = false;
  row.addEventListener("dragstart", (e) => e.preventDefault());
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
