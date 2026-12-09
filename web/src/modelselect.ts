// A model picker: the current choice on a button, opening a popup with a client-side search field
// and the model list already delivered by the server. Nothing here asks the server for more.

import { clearable, h } from "./dom";
import { matchingModels } from "./modelsearch";
import { openSheet } from "./sheet";

/** How many matching rows the popup renders at once; a narrower search reaches the rest. */
const SHOWN = 200;

export interface ModelSelect {
  /** The button showing the current choice, for placing in a label. */
  el: HTMLElement;
  /** Opens the picker, as a tap on its button does. */
  open(): void;
  /** Replaces the choices. `selected` is kept even when it is not in `models`. `close` (default
   * true) closes an open picker; false updates it in place while its model list loads. */
  setModels(
    models: readonly string[],
    selected: string,
    opts?: { defaultLabel?: string; resetSearch?: boolean; close?: boolean },
  ): void;
  /** Shows or clears the picker's loading line. */
  setLoading(loading: boolean): void;
  /** The selected model, empty for the agent's default. */
  value(): string;
  setDisabled(disabled: boolean): void;
}

export interface ModelSelectOptions {
  /** Offer the agent's own default as a choice. Off when the picker sends `/model <model>`. */
  allowDefault?: boolean;
  title?: string;
  hint?: string;
  /** Called when the popup closes, however it closes. */
  onClose?: () => void;
}

export function modelSelect(
  changed: (model: string) => void = () => {},
  opts: ModelSelectOptions = {},
): ModelSelect {
  const valueText = h("span", { class: "model-picker-value" });
  const trigger = h(
    "button",
    {
      type: "button",
      class: "model-picker-button",
      "aria-haspopup": "dialog",
      onclick: () => openPopup(),
    },
    valueText,
    h("span", { class: "model-picker-chevron", "aria-hidden": "true" }, "▾"),
  ) as HTMLButtonElement;
  const el = h("div", { class: "model-picker" }, trigger);
  let models: string[] = [];
  let current = "";
  let defaultLabel = "Default";
  let disabled = false;
  let hasChosen = false;
  let loading = false;
  let popup: ReturnType<typeof openSheet> | null = null;
  /** Redraws an open picker when its model list arrives. */
  let redraw: (() => void) | null = null;
  const allowDefault = opts.allowDefault ?? true;

  const label = () => current || defaultLabel;

  function drawTrigger() {
    valueText.textContent = label();
    trigger.disabled = disabled;
    trigger.title = current ? `Model: ${current}` : "Choose a model";
    trigger.setAttribute("aria-label", `Model: ${label()}`);
  }

  function closePopup() {
    const open = popup;
    popup = null;
    redraw = null;
    if (open) void open();
  }

  function openPopup() {
    if (disabled) return;
    const search = h("input", {
      type: "search",
      placeholder: "Search models",
      "aria-label": "Search models",
      autocapitalize: "off",
      spellcheck: "false",
      autofocus: true,
    }) as HTMLInputElement;
    const list = h("div", { class: "model-list", role: "listbox", "aria-label": "Models" });
    const status = h("div", { class: "model-search-status", role: "status", "aria-live": "polite" });
    const error = h("p", { class: "model-picker-error", role: "alert" });
    let query = "";
    let selected: string | null = allowDefault ? (hasChosen ? current : null) : current || null;

    const option = (value: string, name: string, note: string) => {
      const on = selected === value;
      return h(
        "button",
        {
          type: "button",
          class: `model-option${on ? " on" : ""}`,
          role: "option",
          "aria-selected": String(on),
          onclick: () => {
            selected = value;
            error.textContent = "";
            render();
          },
        },
        h("span", { class: "model-option-name" }, name),
        note ? h("span", { class: "model-option-note" }, note) : null,
      );
    };

    const render = () => {
      const matches = matchingModels(models, query);
      const shown = matches.slice(0, SHOWN);
      // Default is filtered like the models, but stays visible once chosen so the selection is clear.
      const showDefault =
        allowDefault && (selected === "" || matchingModels(["Default"], query).length > 0);
      const rows: HTMLElement[] = [];
      if (showDefault) rows.push(option("", "Default", "The agent's own setting"));
      if (selected && !matches.includes(selected)) {
        rows.push(option(selected, selected, models.includes(selected) ? "Selected" : "Not available"));
      }
      for (const model of shown) rows.push(option(model, model, ""));
      list.replaceChildren(...rows);
      const q = query.trim();
      status.textContent = loading
        ? "Loading models…"
        : !models.length
          ? "No models available."
          : !q
            ? `${models.length} models${models.length > shown.length ? ` · showing first ${shown.length}` : ""}`
            : matches.length
              ? `${matches.length} of ${models.length} models${matches.length > shown.length ? ` · showing first ${shown.length}` : ""}`
              : showDefault
                ? "Default"
                : `No models match “${q}”`;
    };

    search.addEventListener("input", () => {
      query = search.value;
      render();
    });
    const add = h(
      "button",
      {
        type: "button",
        class: "primary",
        onclick: () => {
          if (selected === null || (!allowDefault && selected === "")) {
            error.textContent = "Select a model first.";
            return;
          }
          current = selected;
          hasChosen = true;
          changed(current);
          closePopup();
          drawTrigger();
        },
      },
      "Set",
    );
    const close = openSheet(
      h("h2", null, opts.title ?? "Model"),
      h(
        "p",
        { class: "hint" },
        opts.hint ??
          (allowDefault
            ? "Search and choose a model, or Default for the agent's own setting."
            : "Search and choose a model for this session."),
      ),
      clearable(search),
      status,
      list,
      error,
      h("div", { class: "sheet-actions" }, h("button", { type: "button", onclick: () => closePopup() }, "Cancel"), add),
    );
    popup = close;
    redraw = render;
    void close.done.then(() => {
      if (popup === close) {
        popup = null;
        redraw = null;
      }
      opts.onClose?.();
    });
    render();
  }

  drawTrigger();
  return {
    el,
    open: openPopup,
    setModels(next, selected, setOpts) {
      if (setOpts?.close ?? true) closePopup();
      models = [...next];
      current = selected;
      defaultLabel = setOpts?.defaultLabel ?? "Default";
      if (setOpts?.resetSearch) hasChosen = selected !== "";
      else if (selected !== "") hasChosen = true;
      drawTrigger();
      redraw?.();
    },
    setLoading(value) {
      loading = value;
      redraw?.();
    },
    value: () => current,
    setDisabled(value) {
      disabled = value;
      if (disabled) closePopup();
      drawTrigger();
    },
  };
}