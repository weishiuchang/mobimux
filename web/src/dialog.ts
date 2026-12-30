// A question an agent waits on, answered or closed from the page: the whole question, each option
// with its description, checkboxes when several may be picked, an option that takes typed text,
// Back / Next between the questions of a form, and ✕ for Esc. Shown under a chat and in the home
// page's rows.

import { conn } from "./conn";
import { clearable, h, toast } from "./dom";
import { crossIcon } from "./icons";
import { pathCompletion } from "./pathcomplete";
import type { Dialog } from "./types";

/** How long a card closed here stays away before the server says so itself. Back after that, its ✕
 * did not get through. */
const CLOSING_MS = 5000;
/** The dialogs just closed on this page. */
const closing = new Set<string>();
const closingKey = (pane: string, d: Dialog) => `${pane}\n${d.sig}`;

/** `d`, unless it was just closed on this page. */
export function openDialog(pane: string, d: Dialog | null | undefined): Dialog | null {
  return d && !closing.has(closingKey(pane, d)) ? d : null;
}

export function updateDialogQuestion(container: HTMLElement, d: Pick<Dialog, "question">): void {
  const q = container.querySelector(".dialog-q");
  const next = d.question || "The agent is asking";
  if (q && q.textContent !== next) q.textContent = next;
}

export function unlockDialog(container: HTMLElement): void {
  for (const b of container.querySelectorAll<HTMLButtonElement>(".dialog-opt, .dialog-move, .dialog-send")) b.disabled = false;
}

/** The dialog's parts, filled in for `pane`; with `done`, its buttons off (answered already).
 * Every answer names the dialog by its signature, so the server sends it only while that same
 * dialog is on screen; buttons stay off until the agent shows the next one, or the server refuses
 * the answer. `sent` hears of each answer, and `closed` when the dialog is closed (`openDialog`
 * then gives none) or back. */
export function dialogView(pane: string, d: Dialog, closed: () => void, done = false, sent?: () => void): HTMLElement[] {
  const send = (msg: Record<string, unknown>) => {
    if (!conn.online) {
      toast("Not connected: nothing was sent", "error");
      return;
    }
    for (const b of buttons) b.disabled = true;
    conn.send({ pane, sig: d.sig, ...msg });
    sent?.();
  };
  const buttons: HTMLButtonElement[] = [];
  const steps = d.steps.length
    ? h(
        "div",
        { class: "dialog-steps" },
        ...d.steps.map((s) => h("span", { class: `dialog-step${s.done ? " done" : ""}` }, s.done ? `✓ ${s.title}` : s.title)),
      )
    : null;
  // The card goes at once. The server checks the same dialog is still on screen, presses Esc, and
  // keeps the dialog closed even if it stays there.
  const shut = () => {
    const key = closingKey(pane, d);
    closing.add(key);
    conn.send({ t: "dialog_close", pane, sig: d.sig });
    setTimeout(() => {
      closing.delete(key);
      closed();
    }, CLOSING_MS);
    closed();
  };
  const close = h(
    "button",
    { class: "icon dialog-close", title: "Close (Esc)", "aria-label": "Close question", onclick: shut },
    crossIcon(),
  );
  const head = h("div", { class: "dialog-head" }, steps, close);
  const question = h("div", { class: "dialog-q" }, d.question || "The agent is asking");
  const options = d.options.map((o) => {
    const mark = o.check ? (o.picked ? "☑" : "☐") : o.picked ? "✓" : `${o.n}.`;
    const b = h(
      "button",
      { class: `dialog-opt${o.picked ? " picked" : ""}`, disabled: done, "aria-pressed": o.check ? String(o.picked) : undefined },
      h("span", { class: "dialog-mark" }, mark),
      h("span", { class: "dialog-text" }, h("span", { class: "dialog-label" }, o.free && !o.picked ? `${o.label.replace(/\.$/, "")}…` : o.label), o.description ? h("span", { class: "dialog-desc" }, o.description) : null),
    );
    b.addEventListener("click", () => (o.free ? openText(b, o.n, o.picked ? o.label : "") : send({ t: "answer", n: o.n })));
    buttons.push(b);
    return b;
  });
  /** An option that takes text: a box in its place, holding what it holds already, sent with Send
   * or Enter. A path in it completes from the agent's folder, with the list under the box. */
  function openText(b: HTMLButtonElement, n: number, typed: string) {
    const input = h("input", { class: "dialog-input", type: "text", enterkeyhint: "send", "aria-label": "Your answer", value: typed, autocapitalize: "off", autocorrect: "off", spellcheck: "false" });
    const completion = pathCompletion(input, { pane }, () => {});
    const go = () => {
      const text = input.value.trim();
      if (!text) return;
      if (!conn.online) {
        toast("Not connected: nothing was sent", "error");
        return;
      }
      completion.stop();
      send({ t: "answer", n, text });
    };
    input.addEventListener("keydown", (e) => {
      if (e.key === "Enter") go();
    });
    const ok = h("button", { class: "dialog-send", onclick: go }, "Send");
    buttons.push(ok);
    b.replaceWith(h("div", { class: "dialog-typed" }, clearable(input), ok), completion.box);
    input.focus();
  }
  const nav = d.nav
    ? h(
        "div",
        { class: "dialog-nav" },
        h("button", { class: "dialog-move", onclick: () => send({ t: "dialog_move", back: true }) }, "‹ Back"),
        h("button", { class: "dialog-move", onclick: () => send({ t: "dialog_move", back: false }) }, "Next ›"),
      )
    : null;
  for (const b of nav ? [...nav.querySelectorAll("button")] : []) {
    b.disabled = done;
    buttons.push(b);
  }
  const parts: (HTMLElement | null)[] = [head, question, ...options, nav];
  return parts.filter((e): e is HTMLElement => e !== null);
}
