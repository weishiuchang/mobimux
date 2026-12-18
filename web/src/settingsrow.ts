// A setting that opens a sheet: its name, current one-line summary, optional health dot, and
// optional count badge.

import { h } from "./dom";

export type SettingsRowStatus = "ok" | "bad" | null;

export interface SettingsRow {
  el: HTMLButtonElement;
  update(summary: string, badge?: string, status?: SettingsRowStatus): void;
}

export function settingsRow(title: string, summary: string, open: () => void, badge = ""): SettingsRow {
  const titleEl = h("span", { class: "settings-row-title" }, title);
  const summaryEl = h("span", { class: "hint settings-row-summary" }, summary);
  const matchEl = h("span", { class: "hint settings-row-match", "data-settings-popup-match": true, hidden: true });
  const statusEl = h("span", { class: "dot settings-row-dot", "aria-hidden": "true", hidden: true });
  const badgeEl = h("span", { class: "settings-row-badge", hidden: !badge }, badge);
  const el = h(
    "button",
    { class: "settings-row", type: "button", onclick: open },
    h("span", { class: "settings-row-text" }, titleEl, summaryEl, matchEl),
    statusEl,
    badgeEl,
    h("span", { class: "settings-row-chevron", "aria-hidden": "true" }, "›"),
  ) as HTMLButtonElement;
  const update = (nextSummary: string, nextBadge = "", nextStatus: SettingsRowStatus = null) => {
    summaryEl.textContent = nextSummary;
    statusEl.hidden = nextStatus === null;
    statusEl.classList.toggle("online", nextStatus === "ok");
    badgeEl.textContent = nextBadge;
    badgeEl.hidden = !nextBadge;
    const statusText = nextStatus === "ok" ? ", healthy" : nextStatus === "bad" ? ", offline" : "";
    el.setAttribute("aria-label", `${title}: ${nextSummary}${statusText}${nextBadge ? `, ${nextBadge}` : ""}`);
  };
  update(summary, badge);
  return { el, update };
}
