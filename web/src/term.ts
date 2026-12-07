// Terminal mode: the pane's real screen in xterm.js, with scrollback by dragging and a key bar. A
// session mobimux started is fitted to the screen, and a pinch changes its text size and fits it
// again; any other opens at a readable zoom at the cursor, with pinch zoom and sideways panning.

import { Terminal } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import { conn } from "./conn";
import { h, toast } from "./dom";
import { renameSession, sessionOf } from "./tree";
import type { ServerMsg, TermFrame, TermMeta } from "./types";
import { Zoomer } from "./zoom";

const FONT_SIZE = 15;
const FONT_FAMILY = "ui-monospace, 'DejaVu Sans Mono', Menlo, Consolas, monospace";
/** Pixels of finger travel per line of scrollback. */
const DRAG_LINE = 18;
/** Characters measured for the width of a cell. */
const PROBE_CHARS = 64;
/** The zoom a terminal opens at on a narrow screen, unless the user chose another. */
const READABLE_SCALE = 1;
const SCALE_KEY = "mobimux.termScale";
/** The text size this device fits sessions mobimux started at, chosen by pinching. */
const FONT_KEY = "mobimux.termFont";
const MIN_FONT = 6;
const MAX_FONT = 40;

function fittedFont(): number {
  const px = Number(localStorage.getItem(FONT_KEY));
  return px >= MIN_FONT && px <= MAX_FONT ? px : FONT_SIZE;
}

/** How long after asking for a fit the window's size is judged again. */
const FIT_SETTLE_MS = 1000;

export function termView(root: HTMLElement, pane: string): () => void {
  let meta: TermMeta | null = null;
  let ctrl = false;
  let rows: string[] = [];
  /** Whether the user has zoomed or panned since the view opened. */
  let adjusted = false;

  const title = h("div", { class: "title" }, "…");
  const subtitle = h("div", { class: "subtitle" }, "terminal");
  /** Shown while the window is not this screen's size (another device set it): a tap takes it
   * back. */
  const fitBtn = h("button", { class: "icon fit-btn", hidden: true, title: "Fit the window to this screen", onclick: () => fitToScreen() }, "⤡ Fit");
  const header = h(
    "header",
    null,
    h("button", { class: "icon", title: "Back", onclick: () => (location.hash = meta?.agent ? `#/chat/${pane}` : "#/") }, "‹"),
    h("button", { class: "titles tappable", title: "Rename session", onclick: () => meta && renameSession(pane, meta.session) }, title, subtitle),
    fitBtn,
    h("a", { class: "icon chat-link", hidden: true, title: "Chat", href: `#/chat/${pane}` }, "💬"),
  );
  const inner = h("div", { class: "term-inner" });
  const box = h("div", { class: "term-box" }, inner);

  const keyBtn = (label: string, data: string, title?: string, cls?: string) =>
    h("button", { class: cls, title: title ?? label, onclick: () => sendKeys(data) }, label);
  const ctrlBtn = h("button", { class: "toggle", title: "Ctrl: applies to the next key", onclick: () => setCtrl(!ctrl) }, "Ctrl");
  const keybar = h(
    "div",
    { class: "keybar" },
    keyBtn("Esc", "\x1b"),
    keyBtn("Tab", "\t"),
    keyBtn("⇧Tab", "\x1b[Z", "Shift+Tab"),
    ctrlBtn,
    keyBtn("↑", "\x1b[A", "Up"),
    keyBtn("↓", "\x1b[B", "Down"),
    keyBtn("←", "\x1b[D", "Left"),
    keyBtn("→", "\x1b[C", "Right"),
    keyBtn("⏎", "\r", "Enter", "glyph"),
    h("button", { class: "glyph", title: "Keyboard", onclick: () => term.focus() }, "⌨"),
  );
  root.append(header, box, keybar);

  const term = new Terminal({
    fontSize: FONT_SIZE,
    fontFamily: FONT_FAMILY,
    scrollback: 5000,
    cursorBlink: false,
    allowProposedApi: false,
    theme: { background: "#0d0f14" },
  });
  term.open(inner);
  const probe = h("span", { class: "term-probe", "aria-hidden": "true" }, "W".repeat(PROBE_CHARS));
  probe.style.fontFamily = FONT_FAMILY;
  inner.append(probe);

  function setCtrl(on: boolean) {
    ctrl = on;
    ctrlBtn.classList.toggle("on", on);
  }

  function sendKeys(data: string) {
    if (ctrl && data.length === 1) {
      const c = data.toLowerCase().charCodeAt(0);
      if (c >= 97 && c <= 122) data = String.fromCharCode(c - 96);
      setCtrl(false);
    }
    conn.send({ t: "keys", pane, data });
  }
  term.onData(sendKeys);

  const zoomer = new Zoomer(box, inner, {
    autoHeight: false,
    oneFingerPan: true,
    readableScale: READABLE_SCALE,
    onZoomEnd: (scale) => {
      if (meta?.owned) return resizeText(scale);
      adjusted = true;
      localStorage.setItem(SCALE_KEY, String(scale));
    },
    onDrag: (() => {
      let acc = 0;
      return (dy: number) => {
        acc += dy;
        const lines = Math.trunc(acc / DRAG_LINE);
        if (lines !== 0) {
          term.scrollLines(-lines);
          acc -= lines * DRAG_LINE;
        }
      };
    })(),
  });

  function cellSize() {
    const screen = inner.querySelector<HTMLElement>(".xterm-screen");
    if (!screen || term.cols === 0) return null;
    // A cell is as wide as the font's characters, measured as xterm does, over a run of them: the
    // screen's width is rounded to the pixel, so a width from it changes with the columns.
    probe.style.fontSize = `${term.options.fontSize}px`;
    return { w: probe.getBoundingClientRect().width / zoomer.scale / PROBE_CHARS, h: screen.offsetHeight / term.rows };
  }

  /** A pinch on a fitted session: its text size by the pinch's scale, then the window fitted to the
   * screen at that size. */
  function resizeText(scale: number) {
    const px = Math.min(MAX_FONT, Math.max(MIN_FONT, Math.round(fittedFont() * scale)));
    localStorage.setItem(FONT_KEY, String(px));
    term.options.fontSize = px;
    zoomer.opts.minScale = MIN_FONT / px;
    zoomer.reset();
    // Measured once xterm has drawn at the new size.
    const drawn = term.onRender(() => {
      drawn.dispose();
      requestAnimationFrame(fitToScreen);
    });
  }

  /** The window size that fills this screen at its text size, for a session mobimux started. */
  function screenFit(): { cols: number; rows: number } | null {
    const cell = cellSize();
    if (!cell || !meta?.owned) return null;
    // The room inside the terminal's own padding.
    const xterm = inner.querySelector<HTMLElement>(".xterm");
    const screen = inner.querySelector<HTMLElement>(".xterm-screen");
    const padX = xterm && screen ? xterm.offsetWidth - screen.offsetWidth : 0;
    const padY = xterm && screen ? xterm.offsetHeight - screen.offsetHeight : 0;
    const cols = Math.floor((box.clientWidth - padX) / cell.w);
    const rows = Math.floor((box.clientHeight - padY) / cell.h);
    return cols > 0 && rows > 0 ? { cols, rows } : null;
  }

  /** Asks for the session's window to be resized to fill this screen at its text size. */
  function fitToScreen() {
    const fit = screenFit();
    if (!fit) return;
    conn.send({ t: "fit", pane, ...fit });
    // Judged again once the resize has had time to land, so Fit does not flash up meanwhile.
    fitBtn.hidden = true;
    clearTimeout(settleTimer);
    settleTimer = window.setTimeout(() => {
      settleTimer = 0;
      showFit();
    }, FIT_SETTLE_MS);
  }

  /** Offers Fit only while the window is not this screen's size. */
  let settleTimer = 0;
  function showFit() {
    if (settleTimer) return;
    const fit = screenFit();
    fitBtn.hidden = !fit || (fit.cols === term.cols && fit.rows === term.rows);
  }

  let fitTimer = 0;
  const onResize = () => {
    clearTimeout(fitTimer);
    fitTimer = window.setTimeout(() => {
      if (meta?.owned) fitToScreen();
    }, 300);
  };
  window.addEventListener("resize", onResize);

  function showMeta(m: TermMeta) {
    meta = m;
    title.textContent = m.agent?.title || m.session;
    subtitle.textContent = `${m.session} · terminal`;
    fitBtn.hidden = true;
    term.options.fontSize = m.owned ? fittedFont() : FONT_SIZE;
    // Fitted again at the size a pinch ends on, so it can make the text smaller than fits now.
    zoomer.opts.minScale = m.owned ? MIN_FONT / fittedFont() : undefined;
    header.querySelector<HTMLElement>(".chat-link")!.hidden = !m.agent;
    term.reset();
    if (m.history) {
      term.write(m.history.replace(/\n/g, "\r\n"));
      // Push the history above the screen, where the first frame cannot overwrite it.
      term.write("\r\n".repeat(term.rows));
    }
    if (m.owned) setTimeout(fitToScreen, 200);
  }

  /** Opens at the user's zoom (or a readable one) around the cursor, until they move it. */
  function focusCursor() {
    if (adjusted) return;
    zoomer.layout();
    const cell = cellSize();
    if (!cell) return;
    // A fitted session fills the screen at its own text size; any other opens at the user's zoom.
    const scale = meta?.owned ? 1 : Number(localStorage.getItem(SCALE_KEY)) || READABLE_SCALE;
    const last = rows.length ? rows.length - 1 : 0;
    zoomer.view(scale, (cursorX + 0.5) * cell.w, Math.min(cursorY, last) * cell.h);
  }

  let cursorX = 0;
  let cursorY = 0;
  function showFrame(f: TermFrame) {
    const resized = f.w !== term.cols || f.h !== term.rows;
    if (resized) {
      term.resize(f.w, f.h);
      // Once drawn at the new size, whose cells the fit is measured by.
      requestAnimationFrame(showFit);
    }
    let out = "\x1b[?25l";
    if (f.rows) {
      rows = f.rows.slice(0, f.h);
      out += `\x1b[H${rows.map((r) => r + "\x1b[0m\x1b[K").join("\r\n")}\x1b[0m\x1b[J`;
    }
    for (const [i, row] of f.changed ?? []) {
      rows[i] = row;
      out += `\x1b[${i + 1};1H${row}\x1b[0m\x1b[K`;
    }
    cursorX = f.cx;
    cursorY = f.cy;
    out += `\x1b[${f.cy + 1};${f.cx + 1}H${f.cursor ? "\x1b[?25h" : ""}`;
    term.write(out);
    if (resized || f.rows) requestAnimationFrame(focusCursor);
  }

  const off = conn.on((m: ServerMsg) => {
    if (m.t === "term.meta" && m.pane === pane) showMeta(m);
    else if (m.t === "tree" && meta) {
      const session = sessionOf(pane);
      if (session && session.name !== meta.session) {
        meta.session = session.name;
        subtitle.textContent = `${session.name} · terminal`;
        if (!meta.agent?.title) title.textContent = session.name;
      }
    }
    else if (m.t === "term.frame") showFrame(m);
    else if (m.t === "gone" && m.pane === pane) {
      toast("That pane has closed", "error");
      location.hash = "#/";
    }
  });
  conn.open({ t: "term", pane });

  return () => {
    off();
    conn.open(null);
    window.removeEventListener("resize", onResize);
    clearTimeout(fitTimer);
    clearTimeout(settleTimer);
    zoomer.dispose();
    term.dispose();
  };
}
