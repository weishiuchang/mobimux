// The board an agent designs for its session: canvases of its own, steps shown one at a time in
// large text, and checklists. It covers the conversation until put aside; the composer stays below
// it. The page reports the room the board has and how its canvases came out, for the agent.

import { boardCanvas, flash, type Canvas } from "./boardcanvas";
import { conn } from "./conn";
import { h, toast } from "./dom";
import { boardIcon } from "./icons";
import type { Board, BoardView } from "./types";

/** Boards put aside on this device, by pane: which, and how often it had been moved by then.
 * Moved again since, by its agent or by words said to it, it shows again; so does another board. */
const aside = new Map<string, { id: number; opened: number }>();

/** How long after a tap the server's board is taken as it is: a slow phone connection's answer. */
const SETTLE_MS = 800;
/** How long the words of a tapped button show before they go, for a canvas can hide some of them. */
const ASK_MS = 2000;
/** How long the screen must hold still before it is reported. */
const REPORT_MS = 150;

export interface BoardPanel {
  el: HTMLElement;
  /** Shown above the conversation while the board is put aside. */
  bar: HTMLElement;
  /** Opens a closed board again; in the chat's header, only while there is one. */
  reopen: HTMLElement;
  update(board: Board | null): void;
  /** Tells the server of this screen again, as after a new connection. */
  report(): void;
  stop(): void;
}

/** This device's model where the browser gives it, else its kind. */
let device = matchMedia("(pointer: coarse)").matches ? (Math.min(screen.width, screen.height) < 600 ? "phone" : "tablet") : "computer";
type Hints = { getHighEntropyValues?: (hints: string[]) => Promise<{ model?: string }> };
void (navigator as { userAgentData?: Hints }).userAgentData
  ?.getHighEntropyValues?.(["model"])
  .then((v) => {
    if (v.model) device = `${device}, ${v.model}`;
  })
  .catch(() => {});

/** Where a view is, in a few words. */
function progress(v: BoardView): string {
  return v.type === "steps" ? `Step ${v.at + 1} of ${v.items.length}` : `${v.items.filter((i) => i.done).length} of ${v.items.length} ticked`;
}

interface Shown {
  el: HTMLElement;
  /** What it was last drawn from. */
  drawn: string;
  canvas: Canvas | null;
}

export function boardPanel(pane: string): BoardPanel {
  const asking = h("div", { class: "board-asking", role: "status", hidden: true });
  const head = h("div", { class: "board-head" });
  const tabs = h("div", { class: "board-tabs" });
  const viewsEl = h("div", { class: "board-views" });
  const el = h("section", { class: "board", hidden: true, "aria-label": "Board" }, head, tabs, viewsEl, asking);
  const bar = h("div", { class: "board-bar", hidden: true });
  let board: Board | null = null;
  /** The board as the server last sent it, which a tap runs ahead of for a moment. */
  let latest: Board | null = null;
  let settling = 0;
  /** The canvases' HTML, which the server sends once. */
  let htmls = new Map<number, string>();
  /** The views drawn, by name: one that did not change is left alone, scrolled as it is. */
  const shown = new Map<string, Shown>();
  let pointed: number | null = null;
  let reporting = 0;
  let askTimer = 0;
  /** The report the server has; empty when it has none. */
  let reported = "";

  function act(op: Record<string, unknown>) {
    if (!board) return;
    if (!conn.online) {
      toast("Not connected", "error");
      return;
    }
    conn.send({ t: "board", pane, id: board.id, ...op });
  }

  /** Shows a tap at once. What the server sends waits until the taps stop, so an answer to an
   * earlier one does not undo a later one. */
  function tap(op: Record<string, unknown>, change: (b: Board) => void) {
    if (!board || !conn.online) return act(op);
    act(op);
    board = structuredClone(board);
    change(board);
    render();
    clearTimeout(settling);
    settling = window.setTimeout(() => {
      settling = 0;
      board = latest;
      render();
    }, SETTLE_MS);
  }

  function putAside() {
    if (board) aside.set(pane, { id: board.id, opened: board.opened });
    render();
  }

  function open() {
    aside.delete(pane);
    render();
  }

  function close() {
    act({ op: "close" });
    if (conn.online) toast("Board closed. The board button at the top opens it again.");
  }

  /** Sends the agent a button's words, after showing them where no canvas can. */
  function ask(text: string) {
    if (!text) return;
    dropAsk();
    asking.replaceChildren(h("span", null, `Sending: ${text}`), h("button", { onclick: dropAsk }, "Cancel"));
    asking.hidden = false;
    askTimer = window.setTimeout(() => {
      dropAsk();
      if (conn.online) conn.send({ t: "board_ask", pane, text });
      else toast("Not connected", "error");
    }, ASK_MS);
  }

  function dropAsk() {
    clearTimeout(askTimer);
    asking.hidden = true;
  }

  const closeBtn = () => h("button", { class: "icon", title: "Close the board", "aria-label": "Close the board", onclick: close }, "✕");

  const goView = (view: number) => tap({ op: "view", view }, (b) => (b.view = view));

  function goStep(view: number, step: number) {
    if (!board || step < 0 || step >= board.views[view].items.length) return;
    tap({ op: "step", view, step }, (b) => {
      b.view = view;
      b.views[view].at = step;
    });
  }

  function checklist(v: BoardView, view: number): HTMLElement {
    return h(
      "ul",
      { class: "board-list" },
      ...v.items.map((item, i) =>
        h(
          "li",
          null,
          h(
            "button",
            {
              class: "board-item",
              "data-k": `item ${view} ${i}`,
              role: "checkbox",
              "aria-checked": String(Boolean(item.done)),
              onclick: () => tap({ op: "check", view, item: i, on: !item.done }, (b) => (b.views[view].items[i].done = !item.done)),
            },
            h("span", { class: "board-tick", "aria-hidden": "true" }, item.done ? "✓" : ""),
            h("span", { class: "board-text" }, item.text, item.detail ? h("span", { class: "board-detail" }, item.detail) : ""),
          ),
        ),
      ),
    );
  }

  function steps(v: BoardView, view: number): HTMLElement {
    const item = v.items[v.at];
    const after = v.items[v.at + 1];
    return h(
      "div",
      { class: "board-steps" },
      h("progress", { class: "board-progress", max: String(v.items.length), value: String(v.at + 1), "aria-label": progress(v) }),
      h(
        "div",
        { class: "board-step", "aria-live": "polite" },
        h("div", { class: "board-count" }, progress(v)),
        h("p", { class: "board-now" }, item.text),
        item.detail ? h("p", { class: "board-detail" }, item.detail) : "",
        after ? h("button", { class: "board-peek", onclick: () => goStep(view, v.at + 1) }, h("span", null, "Then: "), after.text) : "",
      ),
      h(
        "div",
        { class: "board-moves" },
        h("button", { "data-k": `back ${view}`, disabled: v.at === 0, onclick: () => goStep(view, v.at - 1) }, "Back"),
        h("button", { class: "primary", "data-k": `next ${view}`, disabled: !after, onclick: () => goStep(view, v.at + 1) }, "Next"),
      ),
    );
  }

  function canvas(v: BoardView, view: number): Canvas {
    const { rev } = v.canvas!;
    return boardCanvas(htmls.get(rev) ?? "", rev, {
      toggle: (key, on) =>
        tap({ op: "toggle", view, key, on }, (b) => {
          const c = b.views[view].canvas!;
          c.on = on ? [...c.on, key] : c.on.filter((k) => k !== key);
        }),
      step: (at) => goStep(view, at),
      view: (name) => {
        const i = board?.views.findIndex((x) => x.name.toLowerCase() === name.toLowerCase()) ?? -1;
        if (i >= 0) goView(i);
      },
      ask,
    });
  }

  /** Draws a view, or only what changed in it. */
  function draw(v: BoardView, i: number): HTMLElement {
    const key = `${board!.id}/${v.name}`;
    let s = shown.get(key);
    if (!s) {
      s = { el: h("div", { role: "group", "aria-label": v.name }), drawn: "", canvas: null };
      shown.set(key, s);
    }
    s.el.className = `board-view ${v.type}${i === board!.view ? " on" : ""}`;
    // Where it is counts too: its buttons name their view by number.
    const now = v.canvas ? `${i} ${v.canvas.rev}` : `${i} ${JSON.stringify(v)}`;
    if (now !== s.drawn) {
      s.drawn = now;
      const at = s.el.dataset.at;
      const top = s.el.scrollTop;
      s.canvas = v.canvas ? canvas(v, i) : null;
      s.el.replaceChildren(...(s.canvas ? [s.canvas.el] : [h("h3", { class: "board-name" }, v.name), v.type === "steps" ? steps(v, i) : checklist(v, i)]));
      s.el.scrollTop = at === String(v.at) ? top : 0;
      s.el.dataset.at = String(v.at);
    }
    s.canvas?.apply(v);
    return s.el;
  }

  const reopen = h("button", { class: "icon", hidden: true, onclick: () => act({ op: "open" }) }, boardIcon());

  function render() {
    const b = board;
    const away = aside.get(pane);
    const showing = b !== null && !b.closed && !(away && away.id === b.id && away.opened >= b.opened);
    el.hidden = !showing;
    bar.hidden = !b || b.closed || showing;
    reopen.hidden = !b?.closed;
    if (b) reopen.title = `Open the board: ${b.title}`;
    reopen.setAttribute("aria-label", reopen.title);
    reportSoon();
    if (!showing) dropAsk();
    if (!b) {
      shown.clear();
      viewsEl.replaceChildren();
      bar.replaceChildren();
      return;
    }
    if (!showing) {
      pointed ??= b.focus?.n ?? 0;
      bar.replaceChildren(
        h("button", { class: "board-open", onclick: open }, h("span", { class: "board-open-title" }, b.title), h("span", { class: "board-open-go" }, "Open board ›")),
        closeBtn(),
      );
      return;
    }
    const focused = el.contains(document.activeElement) ? (document.activeElement as HTMLElement).dataset.k : undefined;
    head.replaceChildren(h("h2", null, b.title), h("button", { class: "board-aside", onclick: putAside }, "Chat"), closeBtn());
    tabs.hidden = b.views.length < 2;
    tabs.replaceChildren(...b.views.map((v, i) => h("button", { "data-k": `tab ${i}`, "aria-pressed": String(i === b.view), onclick: () => goView(i) }, v.name)));
    el.dataset.layout = b.layout;
    el.dataset.views = String(b.views.length);
    const views = b.views.map(draw);
    const keys = new Set(b.views.map((v) => `${b.id}/${v.name}`));
    for (const key of shown.keys()) if (!keys.has(key)) shown.delete(key);
    // Moved in the page, a view would lose its place and start its motion again.
    if (views.length !== viewsEl.children.length || views.some((x, i) => x !== viewsEl.children[i])) viewsEl.replaceChildren(...views);
    if (focused && !el.contains(document.activeElement)) [...el.querySelectorAll("button")].find((x) => x.dataset.k === focused)?.focus({ preventScroll: true });
    const f = b.focus;
    if (f && pointed !== null && f.n > pointed) {
      const s = shown.get(`${b.id}/${b.views[f.view].name}`);
      requestAnimationFrame(() => {
        if (s?.canvas) s.canvas.point(f.target);
        else {
          const item = s?.el.querySelectorAll(".board-item")[Number(f.target) - 1];
          if (item) flash(item);
        }
      });
    }
    pointed = f?.n ?? 0;
  }

  function report() {
    clearTimeout(reporting);
    const room = el.parentElement;
    // The board's room changes with the composer while the board itself is out of sight.
    if (room) sized.observe(room);
    if (!room?.clientWidth || document.hidden || !conn.online) return;
    const canvases = [...shown.values()].flatMap(({ el: view, canvas }) =>
      canvas && !el.hidden && view.clientWidth
        ? [
            {
              rev: canvas.rev,
              name: view.getAttribute("aria-label"),
              width: view.clientWidth,
              height: view.clientHeight,
              content_width: view.scrollWidth,
              content_height: view.scrollHeight,
              removed: canvas.removed,
              fix: canvas.check(),
            },
          ]
        : [],
    );
    const now = {
      t: "screen",
      pane,
      device,
      width: room.clientWidth,
      height: room.clientHeight,
      touch: matchMedia("(pointer: coarse)").matches,
      theme: document.documentElement.dataset.theme ?? "",
      text: Math.round(parseFloat(getComputedStyle(viewsEl).fontSize)) || 0,
      showing: !el.hidden,
      held: [...htmls.keys()],
      canvases,
    };
    if (JSON.stringify(now) === reported) return;
    reported = JSON.stringify(now);
    conn.send(now);
  }

  function reportSoon() {
    clearTimeout(reporting);
    reporting = window.setTimeout(report, REPORT_MS);
  }

  /** After a time out of sight or off line, when the server forgot this screen. */
  function reportAgain() {
    reported = "";
    reportSoon();
  }

  const sized = new ResizeObserver(reportSoon);
  sized.observe(el);
  sized.observe(bar);
  const themed = new MutationObserver(reportSoon);
  themed.observe(document.documentElement, { attributeFilter: ["data-theme"] });
  document.addEventListener("visibilitychange", reportAgain);
  window.addEventListener("resize", reportSoon);

  return {
    el,
    bar,
    reopen,
    report: reportAgain,
    update(next) {
      const kept = new Map<number, string>();
      for (const { canvas } of next?.views ?? []) {
        if (canvas) kept.set(canvas.rev, canvas.html ?? htmls.get(canvas.rev) ?? "");
      }
      htmls = kept;
      latest = next;
      if (!next) {
        aside.delete(pane);
        pointed ??= 0;
      }
      // Another board, or a view added, taken away or redesigned, leaves nothing for a tap to settle.
      const shape = (b: Board | null) => b && `${b.id} ${b.views.map((v) => `${v.name}/${v.items.length}/${v.canvas?.rev}`).join()}`;
      if (settling && shape(next) === shape(board)) return;
      clearTimeout(settling);
      settling = 0;
      board = next;
      render();
    },
    stop() {
      dropAsk();
      clearTimeout(settling);
      clearTimeout(reporting);
      sized.disconnect();
      themed.disconnect();
      document.removeEventListener("visibilitychange", reportAgain);
      window.removeEventListener("resize", reportSoon);
    },
  };
}
