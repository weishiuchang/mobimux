/** Draws an agent's screen in its own colours, from text with SGR sequences. */

/** What a program drawing for a light background gets, here and in the terminal view. */
export const LIGHT_SCREEN = { background: "#ffffff", foreground: "#1b1f27" };
/** Text closer to its background than this is made darker or lighter. */
export const MIN_CONTRAST = 4.5;

type Rgb = [number, number, number];

export interface Run {
  text: string;
  color: string;
  /** None: the screen's own. */
  background: string | null;
  bold: boolean;
  italic: boolean;
  underline: boolean;
  strike: boolean;
}

// The same 16 as xterm.js, so the chat and the terminal view agree.
const BASE = (
  "2e3436 cc0000 4e9a06 c4a000 3465a4 75507b 06989a d3d7cf " +
  "555753 ef2929 8ae234 fce94f 729fcf ad7fa8 34e2e2 eeeeec"
)
  .split(" ")
  .map(hex);

function hex(s: string): Rgb {
  const n = parseInt(s.replace("#", ""), 16);
  return [n >> 16, (n >> 8) & 255, n & 255];
}

function indexed(n: number): Rgb {
  if (n < 16) return BASE[n]!;
  if (n >= 232) {
    const grey = 8 + (n - 232) * 10;
    return [grey, grey, grey];
  }
  const level = (v: number) => (v ? 55 + v * 40 : 0);
  const i = n - 16;
  return [level(Math.floor(i / 36)), level(Math.floor(i / 6) % 6), level(i % 6)];
}

function luminance(rgb: Rgb): number {
  const [r, g, b] = rgb.map((v) => {
    const c = v / 255;
    return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  }) as Rgb;
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

export function contrast(a: Rgb, b: Rgb): number {
  const [x, y] = [luminance(a), luminance(b)];
  return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05);
}

const mix = (a: Rgb, b: Rgb, part: number) => a.map((v, i) => Math.round(v + (b[i]! - v) * part)) as Rgb;
const css = (c: Rgb) => `rgb(${c.join(", ")})`;

function readable(color: Rgb, background: Rgb): Rgb {
  const black: Rgb = [0, 0, 0];
  const white: Rgb = [255, 255, 255];
  const end = contrast(black, background) > contrast(white, background) ? black : white;
  for (let part = 0; part < 1; part += 0.1) {
    const c = mix(color, end, part);
    if (contrast(c, background) >= MIN_CONTRAST) return c;
  }
  return end;
}

/** A colour from the codes after 38 or 48, and how many of them it took. */
function extended(codes: number[]): [Rgb | null, number] {
  const byte = (n: number | undefined) => Math.min(255, n || 0);
  if (codes[0] === 5) return [indexed(byte(codes[1])), 2];
  if (codes[0] === 2) return [[byte(codes[1]), byte(codes[2]), byte(codes[3])], 4];
  return [null, 0];
}

/** The text as runs of one style each, readable on the light screen's background. */
export function lightRuns(text: string): Run[] {
  const none = {
    fg: null as Rgb | number | null,
    bg: null as Rgb | null,
    bold: false,
    dim: false,
    italic: false,
    underline: false,
    inverse: false,
    strike: false,
  };
  let s = { ...none };
  const runs: Run[] = [];
  // Odd parts are the codes of a sequence.
  text.split(/\x1b\[([\d;:]*)m/).forEach((part, i) => {
    if (i % 2 === 0) {
      if (!part) return;
      let fg = typeof s.fg === "number" ? indexed(s.bold && s.fg < 8 ? s.fg + 8 : s.fg) : (s.fg ?? hex(LIGHT_SCREEN.foreground));
      let bg = s.bg ?? hex(LIGHT_SCREEN.background);
      if (s.inverse) [fg, bg] = [bg, fg];
      if (s.dim) fg = mix(fg, bg, 0.5);
      runs.push({
        text: part,
        color: css(readable(fg, bg)),
        background: s.bg || s.inverse ? css(bg) : null,
        bold: s.bold,
        italic: s.italic,
        underline: s.underline,
        strike: s.strike,
      });
      return;
    }
    // `4:0` is no underline, `4:3` a curly one.
    const codes = part.replace(/\b4:0\b/g, "24").replace(/\b4:\d/g, "4").split(/[;:]/).map(Number);
    for (let k = 0; k < codes.length; k++) {
      const c = codes[k]!;
      if (c === 0) s = { ...none };
      else if (c === 1) s.bold = true;
      else if (c === 2) s.dim = true;
      else if (c === 3) s.italic = true;
      else if (c === 4) s.underline = true;
      else if (c === 7) s.inverse = true;
      else if (c === 9) s.strike = true;
      else if (c === 22) s.bold = s.dim = false;
      else if (c === 23) s.italic = false;
      else if (c === 24) s.underline = false;
      else if (c === 27) s.inverse = false;
      else if (c === 29) s.strike = false;
      else if (c >= 30 && c <= 37) s.fg = c - 30;
      else if (c === 39) s.fg = null;
      else if (c >= 40 && c <= 47) s.bg = indexed(c - 40);
      else if (c === 49) s.bg = null;
      else if (c >= 90 && c <= 97) s.fg = c - 82;
      else if (c >= 100 && c <= 107) s.bg = indexed(c - 92);
      else if (c === 38 || c === 48 || c === 58) {
        const [color, took] = extended(codes.slice(k + 1));
        if (c === 38) s.fg = color;
        else if (c === 48) s.bg = color;
        k += took;
      }
    }
  });
  return runs;
}

/** Fills `el` with a screen meant for a light background, whatever mobimux's theme. */
export function drawLightScreen(el: HTMLElement, text: string) {
  el.style.background = LIGHT_SCREEN.background;
  el.style.color = LIGHT_SCREEN.foreground;
  el.replaceChildren(
    ...lightRuns(text).map((run) => {
      const span = document.createElement("span");
      span.textContent = run.text;
      span.style.color = run.color;
      if (run.background) span.style.background = run.background;
      if (run.bold) span.style.fontWeight = "bold";
      if (run.italic) span.style.fontStyle = "italic";
      const lines = [run.underline && "underline", run.strike && "line-through"].filter(Boolean);
      if (lines.length) span.style.textDecoration = lines.join(" ");
      return span;
    }),
  );
}
