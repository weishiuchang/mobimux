// A shell session's ⚙: its live terminal size (as pinch/fit set it, or direct columns and rows),
// its bell notification on this device, and its labels. Shells have no agent chat settings.

import { conn } from "./conn";
import { h, switchRow, toast } from "./dom";
import { clearIcon, reloadIcon } from "./icons";
import { labelName, pickLabels } from "./labels";
import { BELL_PREF_ROW, onSubscriptionChange, subscription, unsupported } from "./notifications";
import { openSheet } from "./sheet";
import { currentTree, sessionOf } from "./tree";
import { zoomControl } from "./zoomlock";
import type { PushPrefs } from "./types";

export interface ShellSize {
  cols: number;
  rows: number;
}

interface ShellPush {
  endpoint: string;
  prefs: PushPrefs;
  sessions: Record<string, PushPrefs>;
  /** Muted from the home page's bell: settings stay, but nothing is sent. */
  paused: boolean;
}

/** Opens a shell session's settings. `size` and `defaultSize` are read live, so a pinch or fit
 * shows while it is open; `applyXY` sets a chosen X/Y, which stays until a pinch, Fit or
 * reopening; `resetSize` restores the default text size and the X/Y for this screen. */
export function openShellSettings(
  pane: string,
  size: () => ShellSize | null,
  applyXY: (cols: number, rows: number) => void,
  resetSize: () => void,
  defaultSize: () => ShellSize | null,
) {
  let closed = false;
  let dirty = false;
  let push: ShellPush | null | undefined;
  let endpoint: string | null = null;

  const current = h("div", { class: "hint", "aria-live": "polite" });
  const x = h("input", {
    type: "number",
    min: "20",
    max: "500",
    step: "1",
    inputmode: "numeric",
    "aria-label": "Columns (X)",
    oninput: () => (dirty = true),
  }) as HTMLInputElement;
  const y = h("input", {
    type: "number",
    min: "5",
    max: "300",
    step: "1",
    inputmode: "numeric",
    "aria-label": "Rows (Y)",
    oninput: () => (dirty = true),
  }) as HTMLInputElement;

  function showSize() {
    const s = size();
    const d = defaultSize();
    current.textContent = s
      ? `Current: ${s.cols} × ${s.rows} (columns × rows)${d ? ` · Default: ${d.cols} × ${d.rows}` : ""}`
      : "Current size: waiting for the terminal…";
    if (s && !dirty) {
      x.value = String(s.cols);
      y.value = String(s.rows);
    }
  }

  function applySize() {
    const cols = Math.trunc(Number(x.value));
    const rows = Math.trunc(Number(y.value));
    if (!x.value.trim() || !y.value.trim() || !Number.isFinite(cols) || !Number.isFinite(rows)) {
      toast("Enter columns and rows", "error");
      return;
    }
    const fit = {
      cols: Math.min(500, Math.max(20, cols)),
      rows: Math.min(300, Math.max(5, rows)),
    };
    x.value = String(fit.cols);
    y.value = String(fit.rows);
    dirty = false;
    applyXY(fit.cols, fit.rows);
  }

  const sizeCard = h(
    "form",
    {
      class: "card",
      onsubmit: (e: Event) => {
        e.preventDefault();
        applySize();
      },
    },
    h("h3", null, "Terminal size"),
    current,
    h(
      "div",
      { class: "size-fields" },
      h("label", null, "Columns (X)", x),
      h("label", null, "Rows (Y)", y),
    ),
    h(
      "div",
      { class: "sheet-actions" },
      h("button", { type: "submit", class: "primary" }, "Apply size"),
      zoomControl(
        h(
          "button",
          {
            type: "button",
            onclick: () => {
              dirty = false;
              const d = defaultSize();
              if (d) {
                x.value = String(d.cols);
                y.value = String(d.rows);
              }
              current.textContent = "Resetting to the default size…";
              resetSize();
            },
          },
          "Reset",
        ),
      ),
    ),
    h(
      "p",
      { class: "hint" },
      "Pinching fits the window to the screen and changes the current size. Applying a size is the same temporary fit: a later pinch or reopen may fit it again, and leaving gives the window back. Reset restores the default text size and the X/Y this screen fits at it.",
    ),
  );

  // ---- clear and reset: no confirmation, as they are ordinary terminal operations ----
  const actionsBox = h("div", { class: "menu actions" });
  const actionsHint = h("p", { class: "hint" });
  const actionsCard = h("section", { class: "card" }, h("h2", null, "Actions"), actionsBox, actionsHint);
  function paneNow() {
    for (const server of currentTree()?.servers ?? []) {
      for (const session of server.sessions) {
        for (const win of session.windows) {
          const found = win.panes.find((p) => p.key === pane);
          if (found) return found;
        }
      }
    }
    return null;
  }
  function renderActions() {
    const atPrompt = !!paneNow()?.at_prompt;
    const item = (icon: SVGSVGElement, label: string, run: () => void, disabled = false) =>
      h("button", { class: "menu-item with-icon", disabled, onclick: run }, icon, label);
    actionsBox.replaceChildren(
      item(clearIcon(), "Clear", () => void close().then(() => conn.send({ t: "shell_clear", pane }))),
      item(
        reloadIcon(),
        "Reset",
        () => void close().then(() => conn.send({ t: "shell_reset", pane })),
        !atPrompt,
      ),
    );
    actionsHint.textContent = atPrompt
      ? "Clear empties the screen and its scrollback. Reset runs the reset command at the shell's prompt."
      : "Clear empties the screen and its scrollback. Reset works when the shell is at its prompt.";
  }

  // ---- this device's bell setting for the session ----
  const notifyBox = h("div", { class: "notify-box" });
  function renderNotify() {
    const session = sessionOf(pane);
    if (!session) {
      notifyBox.replaceChildren();
      return;
    }
    const head = h("h3", null, "Notifications");
    if (push === undefined) {
      notifyBox.replaceChildren(head, h("p", { class: "hint" }, "Loading…"));
      return;
    }
    if (push === null) {
      notifyBox.replaceChildren(
        head,
        h("p", { class: "hint" }, "Notifications are off on this phone. ", h("a", { href: "#/settings" }, "Turn them on in Settings"), "."),
      );
      return;
    }
    const own = push.sessions[session.key];
    const shown = own ?? push.prefs;
    const [key, label, hint] = BELL_PREF_ROW;
    const setBell = (v: boolean) => {
      if (!endpoint || push?.paused) return;
      conn.send({ t: "push_session", endpoint, session: session.key, prefs: { ...shown, [key]: v } });
    };
    notifyBox.replaceChildren(
      head,
      h(
        "p",
        { class: "hint" },
        push.paused
          ? "Paused on this phone from the home page's bell. Resume them there, or in Settings."
          : own
            ? "This session has its own settings."
            : "This session follows the default from Settings.",
      ),
      h(
        "div",
        { class: "switch-list" },
        switchRow(label, hint, shown.bell, push.paused, setBell, !!own && shown.bell !== push.prefs.bell),
      ),
    );
  }

  let notifySeq = 0;

  async function loadNotify() {
    const seq = ++notifySeq;
    renderNotify();
    const sub = unsupported() ? null : await subscription().catch(() => null);
    if (closed || seq !== notifySeq) return;
    endpoint = sub?.endpoint ?? null;
    if (endpoint) conn.send({ t: "push_get", endpoint });
    else {
      push = null;
      renderNotify();
    }
  }

  // ---- labels: the same server-side labels as agent sessions; their instructions are for agents ----
  const labelsBox = h("div", { class: "labels-box" });
  function renderLabels() {
    const session = sessionOf(pane);
    const head = h("h3", null, "Labels");
    if (!session) {
      labelsBox.replaceChildren(head, h("p", { class: "hint" }, "This session is gone."));
      return;
    }
    labelsBox.replaceChildren(
      head,
      session.labels.length
        ? h("div", { class: "chips" }, ...session.labels.map((l) => h("span", { class: "chip" }, labelName(l))))
        : h("p", { class: "hint" }, "No labels."),
      h("p", { class: "hint" }, "Labels group this shell with other sessions. A label's instructions apply to agents, not shells."),
      h(
        "button",
        {
          class: "wide",
          onclick: () => pickLabels([{ pane, session }], currentTree()?.labels ?? []),
        },
        "Pick labels",
      ),
    );
  }

  const notifyCard = h("section", { class: "card" }, notifyBox);
  const labelsCard = h("section", { class: "card" }, labelsBox);
  const close = openSheet(h("h2", null, "Shell session"), sizeCard, actionsCard, notifyCard, labelsCard);
  const timer = window.setInterval(showSize, 500);
  const off = conn.on((m) => {
    if (m.t === "push_state" && m.endpoint === endpoint) {
      push = m.prefs
        ? { endpoint: m.endpoint, prefs: m.prefs, sessions: m.sessions ?? {}, paused: m.paused }
        : null;
      renderNotify();
    } else if (m.t === "tree") {
      renderActions();
      renderLabels();
      renderNotify();
    }
  });
  const offSub = onSubscriptionChange((ep) => {
    if (closed) return;
    ++notifySeq;
    endpoint = ep;
    if (!ep) {
      push = null;
      renderNotify();
    }
  });
  void close.done.then(() => {
    closed = true;
    clearInterval(timer);
    off();
    offSub();
  });
  showSize();
  renderActions();
  renderNotify();
  renderLabels();
  void loadNotify();
}
