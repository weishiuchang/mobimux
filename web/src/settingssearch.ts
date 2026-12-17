// Client-side search for Settings. Inline controls carry their own text; popup rows also carry a
// detached index of everything their sheets contain. Nothing here leaves the page.

const ITEM = "data-settings-search";
const GROUP = "data-settings-group";
const POPUP_MATCH = "data-settings-popup-match";

export interface SettingsSearchEntry {
  /** A short description to show on the popup's parent row when this entry matches. */
  label: string;
  /** Labels, hints, current values, prompts and commands that the query may match. */
  text: string;
}

const popupEntries = new WeakMap<HTMLElement, SettingsSearchEntry[]>();
const normalize = (s: string) => s.toLocaleLowerCase().replace(/\s+/g, " ").trim();
const matches = (text: string, query: string) => normalize(text).includes(normalize(query));

/** Marks `el` as one searchable control, with the text a query may match. */
export function searchItem<T extends HTMLElement>(el: T, text: string): T {
  el.setAttribute(ITEM, text);
  return el;
}

/** Marks a wrapper whose heading should hide when none of its controls match. */
export function searchGroup<T extends HTMLElement>(el: T): T {
  el.setAttribute(GROUP, "");
  return el;
}

/** Gives a popup row the complete client-side index of the settings inside its sheet. */
export function searchPopup<T extends HTMLElement>(el: T, entries: SettingsSearchEntry[]): T {
  popupEntries.set(el, entries);
  return el;
}

export function matchingPopupEntries(entries: SettingsSearchEntry[], query: string): SettingsSearchEntry[] {
  return normalize(query) ? entries.filter((entry) => matches(entry.text, query)) : [];
}

/** What matched inside a popup, short enough to fit its parent row. */
export function popupMatchSummary(entries: SettingsSearchEntry[], query: string): string {
  const found = matchingPopupEntries(entries, query);
  if (!found.length) return "";
  const names = found.slice(0, 2).map((entry) => entry.label);
  return `Inside: ${names.join(", ")}${found.length > names.length ? ` +${found.length - names.length} more` : ""}`;
}

function shortLabel(text: string | null | undefined, fallback: string): string {
  const one = normalize(text ?? "");
  return one ? (one.length > 64 ? `${one.slice(0, 63)}…` : one) : fallback;
}

function controlValue(el: Element): string {
  if (el instanceof HTMLInputElement) {
    if (el.type === "checkbox" || el.type === "radio") return el.checked ? "on" : "off";
    return el.value;
  }
  if (el instanceof HTMLTextAreaElement) return el.value;
  if (el instanceof HTMLSelectElement) return [...el.selectedOptions].map((option) => option.textContent ?? "").join(" ");
  return "";
}

function topItems(root: ParentNode): HTMLElement[] {
  const all = [...root.querySelectorAll<HTMLElement>(`[${ITEM}]`)];
  return all.filter((el) => !el.parentElement?.closest(`[${ITEM}]`));
}

/** Indexes a detached popup along with its explicit search annotations and live form values. */
export function indexSettingsPopup(root: HTMLElement): SettingsSearchEntry[] {
  const entries: SettingsSearchEntry[] = [];
  for (const el of topItems(root)) {
    const label = shortLabel(
      el.getAttribute("aria-label") ??
        el.querySelector(".switch-text > div, .server-names > div:first-child, .own-session-text > div:first-child, .copy-label, .kv .k")?.textContent ??
        el.textContent,
      "Setting",
    );
    const values = [...el.querySelectorAll("input, textarea, select")].map(controlValue).join(" ");
    entries.push({ label, text: `${el.getAttribute(ITEM) ?? ""} ${values}` });
  }
  for (const field of root.querySelectorAll("input, textarea, select")) {
    if (field.closest(`[${ITEM}]`)) continue;
    const value = controlValue(field);
    if (!value) continue;
    const label = shortLabel(field.getAttribute("aria-label") ?? field.closest("label")?.textContent, "Value");
    entries.push({ label, text: `${label} ${value}` });
  }
  const values = [...root.querySelectorAll("input, textarea, select")].map(controlValue).join(" ");
  entries.push({ label: "Other details", text: `${root.textContent ?? ""} ${values}` });
  return entries;
}

/** Filters the cards in `page` to matching controls. Returns how many controls remain. */
export function filterSettings(page: HTMLElement, query: string): number {
  const q = normalize(query);
  let shown = 0;
  const cards = [...page.children].filter(
    (el): el is HTMLElement => el instanceof HTMLElement && el.classList.contains("card"),
  );
  for (const card of cards) {
    const title = card.querySelector("h3")?.textContent ?? "";
    const all = [...card.querySelectorAll<HTMLElement>(`[${ITEM}]`)];
    // Only top-level items: a control nested in another control follows its parent.
    const items = all.filter((el) => !el.parentElement?.closest(`[${ITEM}]`));
    const top = new Set(items);
    for (const el of all) if (!top.has(el)) el.hidden = false;
    let inCard = 0;
    for (const el of items) {
      const ownMatch = !q || matches(`${title} ${el.getAttribute(ITEM) ?? ""}`, q);
      const popupHint = el.querySelector<HTMLElement>(`[${POPUP_MATCH}]`);
      const inside = popupMatchSummary(popupEntries.get(el) ?? [], q);
      const show = ownMatch || !!inside;
      el.hidden = !show;
      if (popupHint) {
        popupHint.hidden = !q || !inside;
        popupHint.textContent = inside;
      }
      if (show) inCard++;
    }
    for (const group of card.querySelectorAll<HTMLElement>(`[${GROUP}]`)) {
      const any = [...group.querySelectorAll<HTMLElement>(`[${ITEM}]`)].some((el) => top.has(el) && !el.hidden);
      group.hidden = !!q && !any;
    }
    card.hidden = !!q && inCard === 0;
    if (!card.hidden) shown += inCard;
  }
  return shown;
}
