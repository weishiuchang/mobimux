// Checks how a canvas came out on this screen, for the basics anyone can measure, so the agent that
// designed it can fix them. Taste is left to the agent.

/** The least a button may measure, in CSS pixels, and the least text. */
const TAP = 44;
const SMALL = 14;
/** The most elements looked at, and findings told. */
const LOOKED = 600;
const TOLD = 6;

type Rgba = [number, number, number, number];

/** A colour as the browser computes it; null for a notation not read here. */
export function parseColour(css: string): Rgba | null {
  const n = (css.match(/-?[\d.]+(?:e-?\d+)?/g) ?? []).map(Number);
  if (/^rgba?\(/.test(css) && n.length >= 3) return [n[0], n[1], n[2], n[3] ?? 1];
  if (/^color\(srgb /.test(css) && n.length >= 3) return [n[0] * 255, n[1] * 255, n[2] * 255, n[3] ?? 1];
  return null;
}

/** `top` as it looks over an opaque colour. */
export const over = (top: Rgba, under: Rgba): Rgba => [0, 1, 2].map((i) => top[i] * top[3] + under[i] * (1 - top[3])).concat(1) as Rgba;

/** WCAG's contrast between two opaque colours: 1 to 21. */
export function contrast(a: Rgba, b: Rgba): number {
  const light = (c: Rgba) => {
    const [r, g, b] = c.slice(0, 3).map((x) => (x / 255 <= 0.04045 ? x / 255 / 12.92 : ((x / 255 + 0.055) / 1.055) ** 2.4));
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  };
  const [x, y] = [light(a), light(b)].sort((p, q) => q - p);
  return (x + 0.05) / (y + 0.05);
}

const parentOf = (el: Element): Element | null => el.parentElement ?? (el.getRootNode() as ShadowRoot).host ?? null;

/** What is behind an element's text, or null where a picture, a gradient or fading makes it unsure. */
function behind(el: Element): Rgba | null {
  const layers: Rgba[] = [];
  for (let x: Element | null = el; x; x = parentOf(x)) {
    const s = getComputedStyle(x);
    const colour = parseColour(s.backgroundColor);
    if (!colour || s.backgroundImage !== "none" || Number(s.opacity) < 1) return null;
    layers.push(colour);
    if (colour[3] === 1) return layers.reduceRight((under, top) => over(top, under));
  }
  return null;
}

const named = (el: Element) => `"${(el.textContent ?? "").replace(/\s+/g, " ").trim().slice(0, 30)}"`;

/** The findings for what is drawn under `root`, a line for each kind. */
export function checkCanvas(root: ShadowRoot): string[] {
  const found = new Map<string, string[]>();
  const add = (what: string, el: Element) => {
    const at = found.get(what) ?? [];
    if (!at.includes(named(el))) at.push(named(el));
    found.set(what, at);
  };
  const all = [...root.querySelectorAll<HTMLElement>("*")].filter((x) => x instanceof HTMLElement && x.tagName !== "STYLE").slice(0, LOOKED);
  for (const el of all) {
    const box = el.getBoundingClientRect();
    if (!box.width || !box.height) continue;
    if (el.matches("button, [data-toggle], [data-do], [data-view]")) {
      if (box.width < TAP || box.height < TAP) add(`Too small to tap (under ${TAP}px)`, el);
      if (el instanceof HTMLButtonElement && !el.innerText.trim() && !el.getAttribute("aria-label")) add("Button with no text or aria-label", el);
    }
    if (![...el.childNodes].some((n) => n.nodeType === Node.TEXT_NODE && n.textContent?.trim())) continue;
    const s = getComputedStyle(el);
    if (s.visibility !== "visible") continue;
    const size = parseFloat(s.fontSize);
    if (size < SMALL) add(`Text too small to read (under ${SMALL}px)`, el);
    if (s.overflowX !== "visible" && el.scrollWidth > el.clientWidth + 2) add("Text cut off", el);
    const under = behind(el);
    const ink = parseColour(s.color);
    if (under && ink && contrast(over(ink, under), under) < (size >= 24 ? 3 : 4.5)) add("Too little contrast with what is behind it", el);
  }
  return [...found].slice(0, TOLD).map(([what, at]) => `${what}: ${at.slice(0, 3).join(", ")}${at.length > 3 ? ` and ${at.length - 3} more` : ""}`);
}
