// Terminal mode: the pane's real screen in xterm.js, with scrollback by dragging and a key bar. The
// pane's window is fitted to the screen while the view shows it, and a pinch changes the text size
// and fits it again. While another terminal has set the window's size, it shows at the cursor, with
// sideways panning, and Fit takes the window back.

import { LIGHT_SCREEN, MIN_CONTRAST } from "./ansi";
import { Terminal } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import { conn } from "./conn";
import { h, toast } from "./dom";
import { gearIcon } from "./icons";
import { clearNotifications } from "./notifications";
import { openShellSettings, type ShellSize } from "./shellpage";
import { currentTree, renameSession, sessionOf } from "./tree";
import type { ServerMsg, TermFrame, TermMeta } from "./types";
import { Zoomer } from "./zoom";
import { zoomLocked } from "./zoomlock";

const FONT_SIZE = 15;
const FONT_FAMILY = "ui-monospace, 'DejaVu Sans Mono', Menlo, Consolas, monospace";
/** The terminal's colours; the backgrounds are `.term-box`'s in style.css too. */
const DARK = { background: "#0d0f14" };
const LIGHT = {
  ...LIGHT_SCREEN,
  cursor: LIGHT_SCREEN.foreground,
  cursorAccent: LIGHT_SCREEN.background,
  selectionBackground: "#b5d0ff",
};

/** Lines typed at a shell prompt, kept on this device for the terminal's suggestion row. */
const HISTORY_KEY = "mobimux.termHistory";
const HISTORY_MAX = 10;
const HISTORY_TEXT_MAX = 1000;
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

/** The lines typed at shell prompts on this device, most recent first. Client-side only. */
function loadHistory(): string[] {
  try {
    const saved: unknown = JSON.parse(localStorage.getItem(HISTORY_KEY) ?? "[]");
    return Array.isArray(saved)
      ? saved
          .filter((x): x is string => typeof x === "string" && x.length <= HISTORY_TEXT_MAX)
          .slice(0, HISTORY_MAX)
      : [];
  } catch {
    return [];
  }
}

function saveHistory(items: string[]) {
  try {
    localStorage.setItem(HISTORY_KEY, JSON.stringify(items.slice(0, HISTORY_MAX)));
  } catch {
    // Storage can be unavailable (private mode, quota): suggestions are a convenience.
  }
}

/** Screen rows without their colour sequences, for comparing what a line looked like. */
function plainRows(rows: string[]): string[] {
  return rows.map((r) => r.replace(/\x1b\[[0-9;?]*[A-Za-z]/g, ""));
}

/** A string's width in terminal cells: combining marks take none, wide characters two. */
function cellWidth(text: string): number {
  let width = 0;
  for (const ch of text) {
    const cp = ch.codePointAt(0)!;
    if (cp === 9) {
      width += 8 - (width % 8);
      continue;
    }
    if (cp < 32 || (cp >= 0x7f && cp < 0xa0)) continue;
    if (
      (cp >= 0x300 && cp <= 0x36f) ||
      (cp >= 0x1ab0 && cp <= 0x1aff) ||
      (cp >= 0x1dc0 && cp <= 0x1dff) ||
      (cp >= 0x20d0 && cp <= 0x20ff) ||
      (cp >= 0xfe00 && cp <= 0xfe0f) ||
      (cp >= 0xfe20 && cp <= 0xfe2f) ||
      (cp >= 0x200b && cp <= 0x200f) ||
      (cp >= 0x202a && cp <= 0x202e) ||
      (cp >= 0x2060 && cp <= 0x206f) ||
      cp === 0xfeff ||
      (cp >= 0x1f3fb && cp <= 0x1f3ff)
    ) {
      continue;
    }
    const wide =
      cp >= 0x1100 &&
      (cp <= 0x115f ||
        cp === 0x2329 ||
        cp === 0x232a ||
        (cp >= 0x2e80 && cp <= 0xa4cf && cp !== 0x303f) ||
        (cp >= 0xac00 && cp <= 0xd7a3) ||
        (cp >= 0xf900 && cp <= 0xfaff) ||
        (cp >= 0xfe30 && cp <= 0xfe4f) ||
        (cp >= 0xff00 && cp <= 0xff60) ||
        (cp >= 0xffe0 && cp <= 0xffe6) ||
        (cp >= 0x1f300 && cp <= 0x1f64f) ||
        (cp >= 0x1f900 && cp <= 0x1f9ff) ||
        (cp >= 0x20000 && cp <= 0x3fffd));
    width += wide ? 2 : 1;
  }
  return width;
}

/** How long after asking for a fit the window's size is judged again. */
const FIT_SETTLE_MS = 1000;

export function termView(root: HTMLElement, pane: string): () => void {
  let meta: TermMeta | null = null;
  let ctrl = false;
  let rows: string[] = [];
  /** A tty width that keeps the shell's cursor on its text (0 until a wrapped prompt needs
   * more). */
  let promptCols = 0;
  let tmuxMode = false;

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
  const suggestBox = h("div", {
    class: "quick-prompts term-suggestions",
    hidden: true,
    role: "toolbar",
    "aria-label": "Recent shell input",
  });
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
  root.append(header, box, suggestBox, keybar);

  const term = new Terminal({
    fontSize: FONT_SIZE,
    fontFamily: FONT_FAMILY,
    scrollback: 5000,
    cursorBlink: false,
    allowProposedApi: false,
    theme: DARK,
    // A program picks its colours for the background it thinks it has, which mobimux cannot always
    // know: text too close to the real one is moved away from it.
    minimumContrastRatio: MIN_CONTRAST,
  });
  term.open(inner);
  // A phone keyboard must not complete, correct or suggest over raw terminal input. xterm sets
  // autocorrect/autocapitalize/spellcheck off; the rest are for Chrome's autofill and inline
  // writing suggestions, and for Grammarly-style extensions.
  const input = term.textarea;
  if (input) {
    input.setAttribute("autocomplete", "off");
    input.setAttribute("writingsuggestions", "false");
    input.setAttribute("data-gramm", "false");
    input.setAttribute("data-gramm_editor", "false");
    input.setAttribute("data-enable-grammarly", "false");
    // A keyboard replacing a word would otherwise leave xterm's textarea changed; xterm's next
    // keystroke diff can then send the whole line as if it were typed.
    input.addEventListener("beforeinput", (e) => {
      if ((e as InputEvent).inputType === "insertReplacementText") e.preventDefault();
    });
  }
  const probe = h("span", { class: "term-probe", "aria-hidden": "true" }, "W".repeat(PROBE_CHARS));
  probe.style.fontFamily = FONT_FAMILY;
  inner.append(probe);

  function setCtrl(on: boolean) {
    ctrl = on;
    ctrlBtn.classList.toggle("on", on);
  }

  /** Keep the cursor in view for a moment after the user types, even while the window is larger
   * than this screen. Output alone must not move a view the user is reading or has panned. */
  let followCursorUntil = 0;
  /** The line being typed, for the suggestion row. `clean` is false once the line has editing
   * keys (arrows, Tab, an escape sequence) whose effect is not worth guessing. */
  let typed = "";
  let typedClean = true;
  let typedAtPrompt = false;
  /** The screen when the line began: a line is only remembered if it was echoed on it. */
  let lineSnapshot: string[] = [];
  let lineEchoed = true;
  let suggestKey = "";
  /** A tap on the suggestion row fills the line but keeps the whole list, rather than filtering
   * it to the line just typed. The next manual key starts filtering again. */
  let showAllSuggestions = false;

  function atPrompt(): boolean {
    for (const server of currentTree()?.servers ?? []) {
      for (const session of server.sessions) {
        for (const win of session.windows) {
          const found = win.panes.find((p) => p.key === pane);
          if (found) return found.at_prompt;
        }
      }
    }
    return false;
  }

  function addHistory(line: string) {
    const text = line.trim();
    if (!text || text.length > HISTORY_TEXT_MAX) return;
    saveHistory([text, ...loadHistory().filter((x) => x !== text)]);
    suggestKey = "";
    renderSuggestions();
  }

  /** Whether `text` is on screen: the echo check. A line typed at a shell prompt is echoed, while
   * a password read with echo off is not. Only rows that changed since the line began count, so
   * text that happens to be in the scrollback is not taken for an echo. */
  function echoed(p: { text: string; snapshot: string[] }): boolean {
    const now = plainRows(rows);
    const changed = now.length === p.snapshot.length ? now.filter((r, i) => r !== p.snapshot[i]) : now;
    // Joined as well as separately, so a command that wrapped onto the next row still counts.
    return changed.some((r) => r.includes(p.text)) || changed.join("").includes(p.text);
  }

  /** Follows what is typed well enough to suggest it later. Keys sent to a program that is not a
   * shell prompt are not a line: they are not recorded, and the next line starts fresh. */
  function noteInput(data: string, fromSuggestion = false) {
    if (!fromSuggestion) showAllSuggestions = false;
    const standaloneEnter = data === "\r" || data === "\n";
    for (const ch of data) {
      if (ch === "\r" || ch === "\n") {
        const text = typed.trim();
        if (standaloneEnter && typedClean && typedAtPrompt && text) {
          // Only an echo seen while the line was being typed counts. A program's later output may
          // contain the same text (a password that equals a word the command prints), and that is
          // not an echo.
          if (lineEchoed || echoed({ text, snapshot: lineSnapshot })) addHistory(text);
        }
        typed = "";
        typedClean = true;
        typedAtPrompt = false;
        lineEchoed = true;
      } else if (ch === "\x7f" || ch === "\b") {
        if (typedClean) typed = typed.slice(0, -1);
      } else if (ch === "\x03" || ch === "\x15") {
        // Ctrl+C, Ctrl+U: the line starts over.
        typed = "";
        typedClean = true;
        typedAtPrompt = atPrompt();
        lineEchoed = true;
      } else if (ch === "\x1b" || ch === "\t") {
        // An escape sequence (arrows, function keys) or shell completion: the line is no longer
        // what was typed, so it is not recorded.
        typedClean = false;
      } else if (ch >= " " && ch !== "\x7f") {
        const prompt = atPrompt();
        // Back at a shell prompt after keys went to a program: start a new line.
        if (prompt && !typedAtPrompt && typed) {
          typed = "";
          typedClean = true;
        }
        if (!typed) {
          typedAtPrompt = prompt;
          lineSnapshot = plainRows(rows);
          lineEchoed = false;
        }
        typedAtPrompt = typedAtPrompt || prompt;
        if (typedClean) typed += ch;
      } else if (ch < " ") {
        typedClean = false;
      }
    }
    renderSuggestions();
  }

  function sendKeys(data: string, fromSuggestion = false) {
    followCursorUntil = performance.now() + 1000;
    if (ctrl && data.length === 1) {
      const c = data.toLowerCase().charCodeAt(0);
      if (c >= 97 && c <= 122) data = String.fromCharCode(c - 96);
      setCtrl(false);
    }
    noteInput(data, fromSuggestion);
    term.scrollToBottom();
    conn.send({ t: "keys", pane, data });
  }
  term.onData((data) => sendKeys(data));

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
    const fitCols = Math.floor((box.clientWidth - padX) / cell.w);
    const rows = Math.floor((box.clientHeight - padY) / cell.h);
    // A shell prompt with colour markers can be miscounted by bash/readline when it wraps, leaving
    // the cursor past the visible text. Keep at least the width that put it back, and let the
    // zoomer scale a tty wider than the screen to fit.
    const shell = meta?.agent === null;
    const cols = shell ? Math.max(fitCols, promptCols) : fitCols;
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
    term.options.theme = m.light ? LIGHT : DARK;
    box.classList.toggle("light", m.light);
    term.options.fontSize = fittedFont();
    // Fitted again at the size a pinch ends on, so it can make the text smaller than fits now.
    zoomer.opts.minScale = MIN_FONT / fittedFont();
    header.querySelector<HTMLElement>(".chat-link")!.hidden = !m.agent;
    term.reset();
    renderSuggestions();
    if (m.history) {
      term.write(m.history.replace(/\n/g, "\r\n"));
      // Push the history above the screen, where the first frame cannot overwrite it.
      term.write("\r\n".repeat(term.rows));
    }
    setTimeout(fitToScreen, 200);
  }

  /** Widens the tty when the shell's cursor is past the end of the visible text. bash/readline
   * miscounts a coloured prompt that wraps more than twice and puts the cursor there; a wider
   * tty wraps it fewer times, which is the only thing that puts it back. Any prompt length is
   * handled, a few columns at a time, and a prompt that is already right changes nothing. */
  function followCursorWidth() {
    if (manualSize || tmuxMode || meta?.agent !== null || !atPrompt()) return;
    if (cursorY < 0 || cursorY >= rows.length) return;
    const line = plainRows(rows)[cursorY] ?? "";
    const width = cellWidth(line);
    if (cursorX <= width || term.cols >= 500) return;
    const need = Math.min(500, term.cols + (cursorX - width) + 1);
    if (need <= promptCols) return;
    promptCols = need;
    requestAnimationFrame(fitToScreen);
  }

  /** Shows the screen around the cursor: all of it once fitted, and while another terminal has set
   * a larger size, the part with the cursor. A tty kept wide for a shell's prompt is a larger
   * window too, so it shows at the cursor and the user can pan and pinch as usual. */
  function focusCursor() {
    zoomer.layout();
    const cell = cellSize();
    if (!cell) return;
    const last = rows.length ? rows.length - 1 : 0;
    zoomer.view(1, (cursorX + 0.5) * cell.w, Math.min(cursorY, last) * cell.h);
  }

  /** The suggestion row: recent lines typed at a shell prompt on this device, newest first, up to
   * ten, filtered by what is being typed. A tap sends Ctrl+U and the line, without Enter: at a
   * shell prompt that replaces the line; in another program the keys go to that program. The row
   * stays in a shell terminal, so showing it never resizes the window. A tap keeps the whole list
   * showing; the next manual key filters it again. */
  function renderSuggestions() {
    const shell = meta?.agent === null;
    const atShell = shell && atPrompt();
    // Keys typed into a program are not a shell line: drop them once the prompt is back.
    if (atShell && !typedAtPrompt && typed) {
      typed = "";
      typedClean = true;
    }
    const all = loadHistory();
    const filtering = !showAllSuggestions && atShell && lineEchoed && typedClean && !!typed;
    const items = (filtering ? all.filter((x) => x.startsWith(typed)) : all).slice(0, HISTORY_MAX);
    const hint = !shell
      ? ""
      : items.length
        ? ""
        : filtering
          ? "No matching command"
          : "Commands you type appear here";
    const key = JSON.stringify([shell, items, hint]);
    if (key !== suggestKey) {
      suggestKey = key;
      suggestBox.replaceChildren(
        ...items.map((text) =>
          h(
            "button",
            {
              class: "quick-prompt",
              title: `Insert: ${text}`,
              onclick: () => {
                showAllSuggestions = true;
                sendKeys(`\x15${text}`, true);
                term.focus();
              },
            },
            text,
          ),
        ),
      );
      if (hint) suggestBox.append(h("span", { class: "hint" }, hint));
    }
    const hidden = !shell;
    if (suggestBox.hidden !== hidden) {
      suggestBox.hidden = hidden;
      requestAnimationFrame(fitToScreen);
    }
  }

  /** Brings the cursor back into view after typing, without changing a pinch's scale or disturbing
   * a view that already shows it. */
  function revealCursor() {
    const cell = cellSize();
    if (!cell) return;
    const last = rows.length ? rows.length - 1 : 0;
    zoomer.reveal((cursorX + 0.5) * cell.w, Math.min(cursorY, last) * cell.h);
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
    tmuxMode = f.mode;
    followCursorWidth();
    out += `\x1b[${f.cy + 1};${f.cx + 1}H${f.cursor ? "\x1b[?25h" : ""}`;
    term.write(out);
    if (typed && typedClean && !lineEchoed && echoed({ text: typed, snapshot: lineSnapshot })) {
      lineEchoed = true;
      renderSuggestions();
    }
    if (resized || f.rows) requestAnimationFrame(focusCursor);
    else if (performance.now() < followCursorUntil) requestAnimationFrame(revealCursor);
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
      renderSuggestions();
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
  renderSuggestions();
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
