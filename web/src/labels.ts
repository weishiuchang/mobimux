// Labels: names the user gives sessions to sort them, one level deep, like mail labels. The chips
// under the home page's header and the drawer pick which label the tree shows; each session's
// labels are picked from its menu. A label's instructions are added to those of agents started
// with it. The label pages (labelpage.ts) create and edit labels whole.

import { conn } from "./conn";
import { clearable, h } from "./dom";
import { micIcon } from "./icons";
import { installItem } from "./install";
import { jarvisMarked } from "./jarvisstate";
import { openSheet } from "./sheet";
import { connectionDot } from "./statusdot";
import { currentTree } from "./tree";
import type { ServerMsg, Session } from "./types";

const CHOSEN_KEY = "mobimux.label";
/** Where the label editor returns to: the page it was opened from. */
const RETURN_KEY = "mobimux.labelReturn";
/** The chip for sessions without a label. */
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

const withMic = (name: string, what: string) =>
  h("span", { class: "with-mic" }, h("span", null, name), h("span", { class: "mic-mark", role: "img", title: what, "aria-label": what }, micIcon()));

/** A label's name as shown, with a microphone at its end when Jarvis attaches to its sessions as
 * they are opened. */
export function labelName(label: string): Node | string {
  const t = currentTree();
  return t?.voice && t.label_jarvis.includes(label) ? withMic(label, "Jarvis attaches to its sessions when they are opened") : label;
}

/** A session's name as shown, with the same microphone when its own switch or a label's is on. */
export function sessionName(session: Session): Node | string {
  const t = currentTree();
  return t && jarvisMarked(t, session) ? withMic(session.name, "Jarvis attaches when it is opened") : session.name;
}

/** Every session the home page lists: not asides, not archived. */
function sessions(): Session[] {
  return (currentTree()?.servers ?? []).flatMap((s) => s.sessions).filter((s) => !s.aside && !s.archived);
}

/** What `labels` tell the agents started with them: each label's instructions once, in order;
 * "" for none. */
export function instructionsOf(labels: string[]): string {
  const all = currentTree()?.instructions ?? {};
  return [...new Set(labels)]
    .map((l) => all[l])
    .filter(Boolean)
    .join("\n\n");
}

/** Opens the label editor for `label`, or for a new label, returning to this page after. */
export function editLabel(label: string | null) {
  sessionStorage.setItem(RETURN_KEY, location.hash || "#/");
  location.hash = label === null ? "#/label" : `#/label/${encodeURIComponent(label)}`;
}

/** Leaves the label editor for the page it was opened from. */
export function leaveLabelEditor() {
  const to = sessionStorage.getItem(RETURN_KEY);
  sessionStorage.removeItem(RETURN_KEY);
  location.hash = to && !to.startsWith("#/label/") && to !== "#/label" ? to : "#/labels";
}

/** The label drawer: every label with how many sessions have it. `changed` re-draws the tree. */
export function openDrawer(changed: () => void) {
  const t = currentTree();
  const labels = t?.labels ?? [];
  const all = sessions();
  const chosen = chosenLabel(labels);
  const status = connectionDot();
  const devicesBadge = h("span", { class: "drawer-badge", title: "Connected now" }, "—");
  const item = (label: string, count: number) =>
    h(
      "button",
      {
        class: `drawer-item${chosen === label ? " on" : ""}`,
        onclick: () => {
          chooseLabel(chosen === label ? null : label);
          close().then(changed);
        },
      },
      h("span", { class: "drawer-icon" }, "🏷"),
      h("span", { class: "drawer-name" }, labelName(label)),
      h("span", { class: "drawer-count" }, String(count)),
    );
  const drawer = h(
    "nav",
    { class: "drawer" },
    h("div", { class: "drawer-head" }, h("img", { class: "brand-icon", src: "/mobimux.svg", alt: "" }), "mobimux"),
    labels.length ? h("div", { class: "drawer-section" }, "Labels") : null,
    ...labels.map((l) => item(l, all.filter((s) => s.labels.includes(l)).length)),
    h(
      "a",
      { class: "drawer-item", href: "#/labels" },
      h("span", { class: "drawer-icon" }, "✎"),
      h("span", { class: "drawer-name" }, "Create/edit labels"),
      h("span", { class: "drawer-badge", title: "Labels" }, String(labels.length)),
    ),
    h("div", { class: "drawer-rule" }),
    h(
      "a",
      { class: "drawer-item", href: "#/status" },
      h("span", { class: "drawer-icon" }, status.el),
      h("span", { class: "drawer-name" }, "Connection status"),
    ),
    h(
      "a",
      { class: "drawer-item", href: "#/devices" },
      h("span", { class: "drawer-icon" }, "⇄"),
      h("span", { class: "drawer-name" }, "Connected devices"),
      devicesBadge,
    ),
    h("a", { class: "drawer-item", href: "#/settings" }, h("span", { class: "drawer-icon" }, "⚙"), h("span", { class: "drawer-name" }, "Settings")),
    installItem(() => close()),
  );
  const close = openSheet(drawer);
  drawer.closest(".sheet-backdrop")?.classList.add("drawer-backdrop");
  // The badge is the same live connection count as the connected devices page.
  const askDevices = () => {
    if (conn.online) conn.send({ t: "devices" });
    else devicesBadge.textContent = "—";
  };
  const offDevices = conn.on((m: ServerMsg) => {
    if (m.t === "devices") devicesBadge.textContent = String(m.live.length);
  });
  const offStatus = conn.onStatus(askDevices);
  askDevices();
  const timer = window.setInterval(askDevices, 3000);
  void close.done.then(() => {
    offDevices();
    offStatus();
    status.stop();
    clearInterval(timer);
  });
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
    return { l, box, row: h("label", { class: "check-row" }, box, h("span", null, labelName(l))) };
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
      h("label", null, "New label", clearable(input)),
      h("div", { class: "sheet-actions" }, h("button", { type: "button", onclick: () => close() }, "Cancel"), h("button", { type: "submit", class: "primary" }, "Save")),
    ),
  );
}
