// A setting that opens a sheet: its name, current one-line summary, and an optional count badge.

import { h } from "./dom";

export interface SettingsRow {
  el: HTMLButtonElement;
  update(summary: string, badge?: string): void;
}

export function settingsRow(title: string, summary: string, open: () => void, badge = ""): SettingsRow {
  const titleEl = h("span", { class: "settings-row-title" }, title);
  const summaryEl = h("span", { class: "hint settings-row-summary" }, summary);
  const matchEl = h("span", { class: "hint settings-row-match", "data-settings-popup-match": true, hidden: true });
  const badgeEl = h("span", { class: "settings-row-badge", hidden: !badge }, badge);
  const el = h(
    "button",
    { class: "settings-row", type: "button", onclick: open },
    h("span", { class: "settings-row-text" }, titleEl, summaryEl, matchEl),
    badgeEl,
    h("span", { class: "settings-row-chevron", "aria-hidden": "true" }, "›"),
  ) as HTMLButtonElement;
  const update = (nextSummary: string, nextBadge = "") => {
    summaryEl.textContent = nextSummary;
    badgeEl.textContent = nextBadge;
    badgeEl.hidden = !nextBadge;
    el.setAttribute("aria-label", `${title}: ${nextSummary}${nextBadge ? `, ${nextBadge}` : ""}`);
  };
  update(summary, badge);
  return { el, update };
}
