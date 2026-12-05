// Labels: names the user gives sessions to sort them, one level deep, like mail labels. The
// drawer picks which label the tree shows; each session's labels are picked from its menu. A
// label's brief is added to the instructions of agents started with it.

import { conn } from "./conn";
import { h } from "./dom";
import { installItem } from "./install";
import { askText, openSheet } from "./sheet";
import { currentTree } from "./tree";
import type { Session } from "./types";

const CHOSEN_KEY = "mobimux.label";
/** The drawer entry for sessions without a label. */
export const UNLABELLED = "\u0000none";

/** The label the tree is filtered by, or null for every session. A label that no longer exists
 * counts as none. */
export function chosenLabel(labels: string[]): string | null {
  const l = localStorage.getItem(CHOSEN_KEY);
  return l === UNLABELLED || (l !== null && labels.includes(l)) ? l : null;
}

/** Shows only sessions with `label` (null: every session) on this device. */
export function chooseLabel(label: string | null) {
  if (label === null) localStorage.removeItem(CHOSEN_KEY);
  else localStorage.setItem(CHOSEN_KEY, label);
}

/** Every session the home page lists: not asides, not archived. */
function sessions(): Session[] {
  return (currentTree()?.servers ?? []).flatMap((s) => s.sessions).filter((s) => !s.aside && !s.archived);
}

/** What `labels` tell the agents started with them: each brief once, in order; "" for none. */
export function briefOf(labels: string[]): string {
  const briefs = currentTree()?.briefs ?? {};
  return [...new Set(labels)]
    .map((l) => briefs[l])
    .filter(Boolean)
    .join("\n\n");
}

/** Edits what a label tells the agents started with it. */
export function editBrief(label: string) {
  const text = h("textarea", { rows: 6, maxlength: 2000, placeholder: "For example: use pnpm, never push to main, tickets start ACME-" }, currentTree()?.briefs[label] ?? "");
  const close = openSheet(
    h(
      "form",
      {
        class: "sheet-form",
        onsubmit: (e: Event) => {
          e.preventDefault();
          close().then(() => conn.send({ t: "label_brief", name: label, brief: text.value.trim() }));
        },
      },
      h("h2", null, `Brief for ${label}`),
      h(
        "p",
        { class: "hint" },
        "Added to the instructions of every agent started with this label. An agent already running gets it only when you send it: Put the label brief in the message box, in its ⚙ menu.",
      ),
      h("label", null, "Brief", text),
      h("div", { class: "sheet-actions" }, h("button", { type: "button", onclick: () => close() }, "Cancel"), h("button", { type: "submit", class: "primary" }, "Save")),
    ),
  );
}

/** The label drawer: every label with how many sessions have it. `changed` re-draws the tree. */
export function openDrawer(changed: () => void) {
  const t = currentTree();
  const labels = t?.labels ?? [];
  const all = sessions();
  const chosen = chosenLabel(labels);
  const item = (label: string | null, name: string, count: number, icon: string) =>
    h(
      "button",
      {
        class: `drawer-item${chosen === label ? " on" : ""}`,
        onclick: () => {
          chooseLabel(label);
          close().then(changed);
        },
      },
      h("span", { class: "drawer-icon" }, icon),
      h("span", { class: "drawer-name" }, name),
      h("span", { class: "drawer-count" }, String(count)),
    );
  const drawer = h(
    "nav",
    { class: "drawer" },
    h("div", { class: "drawer-head" }, h("img", { class: "brand-icon", src: "/mobimux.svg", alt: "" }), "mobimux"),
    item(null, "All sessions", all.length, "▤"),
    h("div", { class: "drawer-section" }, "Labels"),
    ...labels.map((l) => item(l, l, all.filter((s) => s.labels.includes(l)).length, "🏷")),
    item(UNLABELLED, "No label", all.filter((s) => s.labels.length === 0).length, "○"),
    h("button", { class: "drawer-item", onclick: () => close().then(manageLabels) }, h("span", { class: "drawer-icon" }, "✎"), h("span", { class: "drawer-name" }, "Edit labels")),
    h("div", { class: "drawer-rule" }),
    h("a", { class: "drawer-item", href: "#/status" }, h("span", { class: "drawer-icon" }, "◉"), h("span", { class: "drawer-name" }, "Connection status")),
    h("a", { class: "drawer-item", href: "#/devices" }, h("span", { class: "drawer-icon" }, "⇄"), h("span", { class: "drawer-name" }, "Connected devices")),
    h("a", { class: "drawer-item", href: "#/settings" }, h("span", { class: "drawer-icon" }, "⚙"), h("span", { class: "drawer-name" }, "Settings")),
    installItem(() => close()),
  );
  const close = openSheet(drawer);
  drawer.closest(".sheet-backdrop")?.classList.add("drawer-backdrop");
}

/** Creates, renames, and deletes labels, and edits their briefs. */
export function manageLabels() {
  const labels = currentTree()?.labels ?? [];
  const briefs = currentTree()?.briefs ?? {};
  const input = h("input", { type: "text", placeholder: "New label", autocapitalize: "off", spellcheck: "false" });
  const close = openSheet(
    h("h2", null, "Labels"),
    labels.length ? null : h("p", { class: "hint" }, "No labels yet."),
    h(
      "div",
      { class: "label-list" },
      ...labels.map((l) =>
        h(
          "div",
          { class: "label-row" },
          h("span", { class: "label-name" }, "🏷 ", l, briefs[l] ? h("span", { class: "label-brief" }, briefs[l]) : null),
          h("button", { class: "small", onclick: () => close().then(() => editBrief(l)) }, "Brief"),
          h(
            "button",
            {
              class: "small",
              onclick: () =>
                close().then(() => askText("Rename label", "Label", l, (to) => to !== l && conn.send({ t: "label_rename", from: l, to }))),
            },
            "Rename",
          ),
          h(
            "button",
            {
              class: "small danger",
              onclick: () => {
                if (confirm(`Delete the label "${l}"? Sessions keep running; they just lose the label.`)) {
                  conn.send({ t: "label_delete", name: l });
                  close();
                }
              },
            },
            "Delete",
          ),
        ),
      ),
    ),
    h(
      "form",
      {
        class: "inline-form",
        onsubmit: (e: Event) => {
          e.preventDefault();
          const name = input.value.trim();
          if (!name) return;
          conn.send({ t: "label_create", name });
          close();
        },
      },
      input,
      h("button", { type: "submit", class: "primary" }, "Add"),
    ),
  );
}

/** A session to label, by one of its panes. */
interface LabelTarget {
  pane: string;
  session: Session;
}

/** Picks the labels of one session or several. A label some of them have and others not starts
 * half-ticked and, left so, stays as it is on each. `done` runs once the labels are sent. */
export function pickLabels(targets: LabelTarget[], labels: string[], done: () => void = () => {}) {
  const boxes = labels.map((l) => {
    const have = targets.filter((t) => t.session.labels.includes(l)).length;
    const box = h("input", { type: "checkbox", value: l, checked: have === targets.length });
    box.indeterminate = have > 0 && have < targets.length;
    return { l, box, row: h("label", { class: "check-row" }, box, h("span", null, l)) };
  });
  const input = h("input", { type: "text", placeholder: "New label", autocapitalize: "off", spellcheck: "false" });
  const close = openSheet(
    h(
      "form",
      {
        class: "sheet-form",
        onsubmit: (e: Event) => {
          e.preventDefault();
          const extra = input.value.trim();
          close().then(() => {
            for (const t of targets) {
              const picked = boxes.filter((b) => (b.box.indeterminate ? t.session.labels.includes(b.l) : b.box.checked)).map((b) => b.l);
              if (extra && !picked.includes(extra)) picked.push(extra);
              if (picked.join("\n") !== t.session.labels.join("\n")) conn.send({ t: "labels", pane: t.pane, labels: picked });
            }
            done();
          });
        },
      },
      h("h2", null, targets.length === 1 ? `Labels for ${targets[0].session.name}` : `Labels for ${targets.length} sessions`),
      boxes.length ? h("div", { class: "check-list" }, ...boxes.map((b) => b.row)) : h("p", { class: "hint" }, "No labels yet: name one below."),
      h("label", null, "New label", input),
      h("div", { class: "sheet-actions" }, h("button", { type: "button", onclick: () => close() }, "Cancel"), h("button", { type: "submit", class: "primary" }, "Save")),
    ),
  );
}
