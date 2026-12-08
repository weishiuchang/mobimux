// Client-side search for Settings. Each searchable control carries its own text; groups let a
// section heading disappear with the controls it contains. Nothing here leaves the page.

const ITEM = "data-settings-search";
const GROUP = "data-settings-group";

const normalize = (s: string) => s.toLocaleLowerCase().replace(/\s+/g, " ").trim();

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
      const text = `${title} ${el.getAttribute(ITEM) ?? ""}`;
      const show = !q || normalize(text).includes(q);
      el.hidden = !show;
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