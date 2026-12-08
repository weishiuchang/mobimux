// Terminal mode: the pane's real screen in xterm.js, with scrollback by dragging and a key bar. The
// pane's window is fitted to the screen while the view shows it, and a pinch changes the text size
// and fits it again. While another terminal has set the window's size, it shows at the cursor, with
// sideways panning, and Fit takes the window back.

import { Terminal } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import { conn } from "./conn";
import { h, toast } from "./dom";
import { gearIcon } from "./icons";
import { clearNotifications } from "./notifications";
import { openShellSettings, type ShellSize } from "./shellpage";
import { renameSession, sessionOf } from "./tree";
import type { ServerMsg, TermFrame, TermMeta } from "./types";
import { Zoomer } from "./zoom";
import { zoomLocked } from "./zoomlock";

const FONT_SIZE = 15;
const FONT_FAMILY = "ui-monospace, 'DejaVu Sans Mono', Menlo, Consolas, monospace";
/** Pixels of finger travel per line of scrollback. */
const DRAG_LINE = 18;
/** Characters measured for the width of a cell. */
const PROBE_CHARS = 64;
/** The text size this device fits terminals at, chosen by pinching. */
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

  const title = h("div", { class: "title" }, "…");
  const subtitle = h("div", { class: "subtitle" }, "terminal");
  /** The window's current size, for the shell settings' live X/Y. */
  let termSize: ShellSize | null = null;
  /** A size set by hand in the shell settings: a resize (the keyboard, rotation) does not fit over
   * it. A pinch, Fit, or reopening the terminal returns to automatic fitting. */
  let manualSize = false;
  /** Shown while the window is not this screen's size (another device set it): a tap takes it
   * back. */
  const fitBtn = h("button", { class: "icon fit-btn", hidden: true, title: "Fit the window to this screen", onclick: () => fitToScreen() }, "⤡ Fit");
  const settingsBtn = h(
    "button",
    {
      class: "icon settings-btn",
      hidden: true,
      title: "Shell session settings",
      "aria-label": "Shell session settings",
      onclick: () =>
        openShellSettings(
          pane,
          () => termSize,
          (cols, rows) => fitTo({ cols, rows }, true),
          resetSize,
          () => screenFit(FONT_SIZE),
        ),
    },
    gearIcon(),
  );
  const header = h(
    "header",
    null,
    h("button", { class: "icon back", title: "Back", onclick: () => (location.hash = meta?.agent ? `#/chat/${pane}` : "#/") }, "‹"),
    h("button", { class: "titles tappable", title: "Rename session", onclick: () => meta && renameSession(pane, meta.session) }, title, subtitle),
    fitBtn,
    settingsBtn,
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
    readableScale: 1,
    onZoomEnd: resizeText,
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

  /** A cell's size in CSS pixels at font size `px`, measured as xterm measures it. */
  function cellSizeFor(px: number) {
    const screen = inner.querySelector<HTMLElement>(".xterm-screen");
    if (!screen || term.cols === 0) return null;
    // A cell is as wide as the font's characters, measured as xterm does, over a run of them: the
    // screen's width is rounded to the pixel, so a width from it changes with the columns.
    probe.style.fontSize = `${px}px`;
    const w = probe.getBoundingClientRect().width / zoomer.scale / PROBE_CHARS;
    if (px === (term.options.fontSize ?? FONT_SIZE)) {
      return { w, h: screen.offsetHeight / term.rows };
    }
    // Another size: xterm's own character measurement, with the same class and font.
    const measure = document.createElement("span");
    measure.className = "xterm-char-measure-element";
    measure.style.fontFamily = FONT_FAMILY;
    measure.style.fontSize = `${px}px`;
    measure.textContent = "W";
    inner.append(measure);
    const h = measure.getBoundingClientRect().height / zoomer.scale;
    measure.remove();
    return { w, h };
  }

  function cellSize() {
    return cellSizeFor(term.options.fontSize ?? FONT_SIZE);
  }

  /** A pinch: the text size by the pinch's scale, then the window fitted to the screen at that
   * size. */
  function resizeText(scale: number) {
    if (zoomLocked()) return;
    manualSize = false;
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

  /** The window size that fills this screen at text size `px` (the current size by default). */
  function screenFit(px = term.options.fontSize ?? FONT_SIZE): { cols: number; rows: number } | null {
    const cell = cellSizeFor(px);
    if (!cell || !meta) return null;
    // The room inside the terminal's own padding.
    const xterm = inner.querySelector<HTMLElement>(".xterm");
    const screen = inner.querySelector<HTMLElement>(".xterm-screen");
    // A manually sized window can be larger than its box: then there is no padding, not negative
    // padding (which would make the fit the size it already is).
    const padX = xterm && screen ? Math.max(0, xterm.offsetWidth - screen.offsetWidth) : 0;
    const padY = xterm && screen ? Math.max(0, xterm.offsetHeight - screen.offsetHeight) : 0;
    const cols = Math.floor((box.clientWidth - padX) / cell.w);
    const rows = Math.floor((box.clientHeight - padY) / cell.h);
    return cols > 0 && rows > 0 ? { cols, rows } : null;
  }

  /** Asks for the pane's window to be resized to `fit`; `manual` keeps a resize from fitting over
   * it until a pinch, Fit or reopening. */
  function fitTo(fit: { cols: number; rows: number } | null, manual: boolean) {
    if (!fit) return;
    manualSize = manual;
    conn.send({ t: "fit", pane, ...fit });
    // Judged again once the resize has had time to land, so Fit does not flash up meanwhile.
    fitBtn.hidden = true;
    clearTimeout(settleTimer);
    settleTimer = window.setTimeout(() => {
      settleTimer = 0;
      showFit();
    }, FIT_SETTLE_MS);
  }

  /** Asks for the pane's window to be resized to fill this screen at its text size. */
  function fitToScreen() {
    fitTo(screenFit(), false);
  }

  /** Puts back the default text size and the X/Y this screen fits at it, as before a pinch. */
  function resetSize() {
    if (zoomLocked()) return;
    manualSize = false;
    localStorage.setItem(FONT_KEY, String(FONT_SIZE));
    zoomer.opts.minScale = MIN_FONT / FONT_SIZE;
    zoomer.reset();
    if ((term.options.fontSize ?? FONT_SIZE) === FONT_SIZE) {
      fitToScreen();
      return;
    }
    term.options.fontSize = FONT_SIZE;
    const drawn = term.onRender(() => {
      drawn.dispose();
      requestAnimationFrame(fitToScreen);
    });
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
      if (manualSize) showFit();
      else fitToScreen();
    }, 300);
  };
  window.addEventListener("resize", onResize);

  function showMeta(m: TermMeta) {
    meta = m;
    manualSize = false;
    title.textContent = m.agent?.title || m.session;
    subtitle.textContent = `${m.session} · terminal`;
    fitBtn.hidden = true;
    settingsBtn.hidden = !!m.agent;
    term.options.fontSize = fittedFont();
    // Fitted again at the size a pinch ends on, so it can make the text smaller than fits now.
    zoomer.opts.minScale = MIN_FONT / fittedFont();
    header.querySelector<HTMLElement>(".chat-link")!.hidden = !m.agent;
    term.reset();
    if (m.history) {
      term.write(m.history.replace(/\n/g, "\r\n"));
      // Push the history above the screen, where the first frame cannot overwrite it.
      term.write("\r\n".repeat(term.rows));
    }
    setTimeout(fitToScreen, 200);
  }

  /** Shows the screen around the cursor: all of it once fitted, and while another terminal has set
   * a larger size, the part with the cursor. */
  function focusCursor() {
    zoomer.layout();
    const cell = cellSize();
    if (!cell) return;
    const last = rows.length ? rows.length - 1 : 0;
    zoomer.view(1, (cursorX + 0.5) * cell.w, Math.min(cursorY, last) * cell.h);
  }

  let cursorX = 0;
  let cursorY = 0;
  function showFrame(f: TermFrame) {
    termSize = { cols: f.w, rows: f.h };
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
    else if (m.t === "term.clear" && m.pane === pane) {
      // The server cleared tmux; clear this view's own screen and scrollback too.
      term.reset();
      term.clear();
    }
    else if (m.t === "gone" && m.pane === pane) {
      toast("That pane has closed", "error");
      location.hash = "#/";
    }
  });
  conn.open({ t: "term", pane });
  // Opening the terminal reads its bells, as opening a chat reads its messages.
  clearNotifications(pane);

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
