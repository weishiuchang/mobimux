// Bottom sheets: forms, menus, and questions that slide up over the page. The phone's back
// gesture closes the top one.

import { clearable, h } from "./dom";

type Child = Node | string | null | undefined | false;

/** Shows a sheet holding `children`. Returns a function that closes it and resolves once the
 * sheet's history entry is gone, so what follows may navigate. */
type Close = (() => Promise<void>) & { done: Promise<void> };

/// The open sheets, bottom first: only the top one answers the back gesture.
const stack: (() => void)[] = [];

export function openSheet(...children: Child[]): Close {
  return openSheetClass("", ...children);
}

/** `openSheet` with an extra class on the sheet, for a taller options sheet. */
export function openSheetClass(className: string, ...children: Child[]): Close {
  const sheet = h("div", { class: `sheet${className ? ` ${className}` : ""}` }, ...children);
  const backdrop = h("div", { class: "sheet-backdrop" }, sheet);
  let open = true;
  let closed: () => void = () => {};
  const gone = new Promise<void>((resolve) => (closed = resolve));
  const remove = () => {
    if (!open) return;
    open = false;
    // A field still being typed in tells of its change only when it is left.
    const field = document.activeElement;
    if (field instanceof HTMLElement && backdrop.contains(field)) field.blur();
    backdrop.remove();
    window.removeEventListener("popstate", onPop);
    window.removeEventListener("hashchange", onHash);
    const at = stack.indexOf(remove);
    if (at >= 0) stack.splice(at, 1);
    closed();
  };
  // Back closes only the top sheet, leaving the one under it open. A hash navigation closes every
  // sheet, as it always has.
  const onPop = () => {
    if (stack[stack.length - 1] === remove) remove();
  };
  const onHash = () => remove();
  const close = (() => {
    if (open) history.back();
    return gone;
  }) as Close;
  /** Resolves when the sheet is gone, however it closed (Cancel, a choice, back, the backdrop). */
  close.done = gone;
  // Only a tap that starts on the backdrop closes the sheet: the finger lifting after the long
  // press that opened it lands there too.
  let downOnBackdrop = false;
  backdrop.addEventListener("pointerdown", (e) => (downOnBackdrop = e.target === backdrop));
  backdrop.addEventListener("click", (e) => {
    if (e.target === backdrop && downOnBackdrop) close();
  });
  // Nor does the click that lifting finger makes choose what opened under it: inside the sheet, a
  // click counts once a press started there (or from the keyboard, whose clicks have no detail).
  let pressedInSheet = false;
  sheet.addEventListener("pointerdown", () => (pressedInSheet = true), true);
  sheet.addEventListener(
    "click",
    (e) => {
      if (!pressedInSheet && e.detail > 0) {
        e.preventDefault();
        e.stopPropagation();
      }
    },
    true,
  );
  document.body.append(backdrop);
  history.pushState({ ...(history.state ?? {}), sheet: true }, "");
  stack.push(remove);
  window.addEventListener("popstate", onPop);
  // Navigating away (a link in the sheet) closes it too.
  window.addEventListener("hashchange", onHash);
  sheet.querySelector<HTMLElement>("[autofocus]")?.focus();
  return close;
}

interface MenuItem {
  label: string;
  run: () => void;
  danger?: boolean;
  /** With this set, the first tap changes the item to this label and the second runs it. */
  confirm?: string;
}

/** A list of actions under a title. */
export function menuSheet(title: string, items: MenuItem[]) {
  const close = openSheet(
    h("h2", null, title),
    h(
      "div",
      { class: "menu" },
      ...items.map((it) => {
        let armed = false;
        const label = h("span", null, it.label);
        const button: HTMLButtonElement = h(
          "button",
          {
            class: `menu-item${it.danger ? " danger" : ""}`,
            onclick: () => {
              if (it.confirm && !armed) {
                armed = true;
                label.textContent = it.confirm;
                button.classList.add("armed");
                return;
              }
              void close().then(it.run);
            },
          },
          label,
        );
        return button;
      }),
    ),
  );
}

/** Asks before something that cannot be undone. */
export function confirmSheet(title: string, text: string, action: string, run: () => void, danger = true) {
  const close = openSheet(
    h("h2", null, title),
    h("p", { class: "sheet-text" }, text),
    h(
      "div",
      { class: "sheet-actions" },
      h("button", { onclick: () => close() }, "Cancel"),
      h("button", { class: danger ? "danger-btn" : "primary", onclick: () => close().then(run) }, action),
    ),
  );
}

/** Asks for one line of text. */
export function askText(title: string, label: string, value: string, done: (text: string) => void, action = "Save") {
  const input = h("input", { type: "text", value, autocapitalize: "off", autocorrect: "off", spellcheck: "false", autofocus: true });
  const close = openSheet(
    h(
      "form",
      {
        class: "sheet-form",
        onsubmit: (e: Event) => {
          e.preventDefault();
          const text = input.value.trim();
          close().then(() => text && done(text));
        },
      },
      h("h2", null, title),
      h("label", null, label, clearable(input)),
      h("div", { class: "sheet-actions" }, h("button", { type: "button", onclick: () => close() }, "Cancel"), h("button", { type: "submit", class: "primary" }, action)),
    ),
  );
  input.select();
}
