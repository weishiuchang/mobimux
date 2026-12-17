// Opt-in idle re-prompting defaults, the tmux-local session popup, and shared automation banners.

import { conn } from "./conn";
import { effectiveIdle } from "./idleconfig";
import { clearable, h, switchRow } from "./dom";
import { openSheet } from "./sheet";
import { currentTree } from "./tree";
import type { Agent, IdleDefaults, Session, SessionIdle } from "./types";

function defaults(): IdleDefaults {
  return currentTree()?.settings.idle_defaults ?? {
    enabled: false,
    idle_secs: 60,
    prompt: "continue",
    max_consecutive: 3,
    stop_without_tools: true,
  };
}

export function idleDefaultsSummary(): string {
  const d = defaults();
  return `${d.enabled ? "On" : "Off"} by default · ${d.idle_secs}s · ${d.max_consecutive} consecutive · “${d.prompt}”`;
}

export function idleDefaultsSearchText(): string {
  const d = defaults();
  return `Idle re-prompting Enabled by default ${d.enabled ? "on" : "off"} Idle delay seconds ${d.idle_secs} Prompt ${d.prompt} Max consecutive re-prompts ${d.max_consecutive} Stop if agent makes no tool calls ${d.stop_without_tools ? "on" : "off"} Defaults ordinary tmux session override Follow-ups run first`;
}

/** The defaults popup in Settings; the enabled default stays off until deliberately switched on. */
export function openIdleDefaults() {
  const config = { ...defaults() };
  const save = () => conn.send({ t: "idle_defaults_save", config });
  const delay = h("input", { type: "number", min: 1, max: 86400, value: config.idle_secs, "aria-label": "Idle delay seconds" }) as HTMLInputElement;
  const prompt = h("textarea", { rows: 5, maxlength: 4000, value: config.prompt, "aria-label": "Idle re-prompt" }) as HTMLTextAreaElement;
  prompt.value = config.prompt;
  const max = h("input", { type: "number", min: 1, max: 100, value: config.max_consecutive, "aria-label": "Max consecutive re-prompts" }) as HTMLInputElement;
  delay.addEventListener("change", () => { config.idle_secs = Number(delay.value); save(); });
  prompt.addEventListener("change", () => { config.prompt = prompt.value; save(); });
  max.addEventListener("change", () => { config.max_consecutive = Number(max.value); save(); });
  const close = openSheet(
    h("h2", null, "Idle re-prompting"),
    h("p", { class: "hint" }, "Defaults every ordinary tmux session can override. It never arms an agent that was already idle, asks a question, has queued work, has an active usage-limit wait, or is an aside/reviewer. Follow-ups run first."),
    switchRow("Enabled by default", "Off for a new setup. A session's own switch can follow or override this.", config.enabled, false, (on) => { config.enabled = on; save(); }),
    h("label", null, "Idle delay (seconds)", delay),
    h("label", null, "Prompt", clearable(prompt)),
    h("label", null, "Max consecutive re-prompts", max),
    switchRow("Stop if agent makes no tool calls", "Stop after a re-prompted turn finishes with no tool calls; a user prompt resets the circuit.", config.stop_without_tools, false, (on) => { config.stop_without_tools = on; save(); }),
    h("p", { class: "hint" }, TMUX_NOTE),
    h("div", { class: "sheet-actions" }, h("button", { onclick: () => close() }, "Done")),
  );
}

const TMUX_NOTE = "Session switches and overrides live only in their tmux session, and end with it. User prompts reset the consecutive count.";

/** The session's popup, also opened from an enabled home-row banner or its row menu. */
export function openIdle(pane: string, session: Session) {
  const global = defaults();
  const config: SessionIdle = { ...session.idle };
  const save = () => conn.send({ t: "idle_session_save", pane, config });
  const resetButton = (reset: () => void) =>
    h(
      "button",
      {
        type: "button",
        class: "differs",
        title: "Reset to the default from Settings",
        onclick: (e: Event) => {
          e.preventDefault();
          e.stopPropagation();
          reset();
        },
      },
      "≠ default",
    );

  const enabledSlot = h("div", null);
  const noToolsSlot = h("div", null);
  const delayMark = h("span", null);
  const promptMark = h("span", null);
  const maxMark = h("span", null);

  const delay = h("input", {
    type: "number",
    min: 1,
    max: 86400,
    value: effectiveIdle(config, global).idle_secs,
    "aria-label": "Idle delay seconds",
  }) as HTMLInputElement;
  const prompt = h("textarea", {
    rows: 5,
    maxlength: 4000,
    "aria-label": "Idle re-prompt",
  }) as HTMLTextAreaElement;
  prompt.value = effectiveIdle(config, global).prompt;
  const max = h("input", {
    type: "number",
    min: 1,
    max: 100,
    value: effectiveIdle(config, global).max_consecutive,
    "aria-label": "Max consecutive re-prompts",
  }) as HTMLInputElement;

  const draw = () => {
    const eff = effectiveIdle(config, global);
    enabledSlot.replaceChildren(
      switchRow(
        "Idle re-prompting",
        "Send the prompt after work followed by this much uninterrupted idle time.",
        eff.enabled,
        !!session.aside || !!session.reviewer,
        (on) => {
          config.enabled = on === global.enabled ? null : on;
          save();
          draw();
        },
        config.enabled !== null,
        () => {
          config.enabled = null;
          save();
          draw();
        },
      ),
    );
    noToolsSlot.replaceChildren(
      switchRow(
        "Stop if agent makes no tool calls",
        "Circuit-breaker for consecutive automatic turns without tool use.",
        eff.stop_without_tools,
        false,
        (on) => {
          config.stop_without_tools = on === global.stop_without_tools ? null : on;
          save();
          draw();
        },
        config.stop_without_tools !== null,
        () => {
          config.stop_without_tools = null;
          save();
          draw();
        },
      ),
    );
    delayMark.replaceChildren(
      ...(config.idle_secs !== null
        ? [
            resetButton(() => {
              config.idle_secs = null;
              delay.value = String(global.idle_secs);
              save();
              draw();
            }),
          ]
        : []),
    );
    promptMark.replaceChildren(
      ...(config.prompt !== null
        ? [
            resetButton(() => {
              config.prompt = null;
              prompt.value = global.prompt;
              save();
              draw();
            }),
          ]
        : []),
    );
    maxMark.replaceChildren(
      ...(config.max_consecutive !== null
        ? [
            resetButton(() => {
              config.max_consecutive = null;
              max.value = String(global.max_consecutive);
              save();
              draw();
            }),
          ]
        : []),
    );
  };

  delay.addEventListener("change", () => {
    const v = Number(delay.value);
    if (!Number.isFinite(v)) return;
    config.idle_secs = v === global.idle_secs ? null : v;
    save();
    draw();
  });
  prompt.addEventListener("change", () => {
    config.prompt = prompt.value === global.prompt ? null : prompt.value;
    save();
    draw();
  });
  max.addEventListener("change", () => {
    const v = Number(max.value);
    if (!Number.isFinite(v)) return;
    config.max_consecutive = v === global.max_consecutive ? null : v;
    save();
    draw();
  });

  draw();
  const field = (label: string, mark: HTMLElement, control: HTMLElement) =>
    h("div", { class: "sheet-field" }, h("div", { class: "sheet-field-head" }, h("span", null, label), mark), control);
  const close = openSheet(
    h("h2", null, "Idle re-prompting"),
    h("h3", { class: "sheet-sub" }, session.name),
    enabledSlot,
    field("Idle delay (seconds)", delayMark, delay),
    field("Prompt", promptMark, clearable(prompt)),
    field("Max consecutive re-prompts", maxMark, max),
    noToolsSlot,
    h("p", { class: "hint" }, TMUX_NOTE),
    h("div", { class: "sheet-actions" }, h("button", { onclick: () => close() }, "Done")),
  );
}

function countdown(resetAt: number): string {
  const seconds = Math.max(0, Math.ceil(resetAt / 1000 - conn.serverNow()));
  if (seconds < 60) return `${seconds}s`;
  if (seconds < 3600) return `${Math.ceil(seconds / 60)}m`;
  return `${Math.floor(seconds / 3600)}h ${Math.ceil((seconds % 3600) / 60)}m`;
}

/** Replaces only a countdown's text, rather than rebuilding a row under a touch. */
export function refreshAutomation(root: ParentNode) {
  for (const el of root.querySelectorAll<HTMLElement>("[data-reset-at]")) {
    const reset = Number(el.dataset.resetAt);
    el.textContent = `Usage limit — auto-resuming in ${countdown(reset)}`;
  }
  for (const el of root.querySelectorAll<HTMLElement>("[data-idle-due-at]")) {
    const remaining = Math.max(0, Math.ceil(Number(el.dataset.idleDueAt) / 1000 - conn.serverNow()));
    el.textContent = `Idle re-prompt ${el.dataset.idleCount}/${el.dataset.idleMax} in ${remaining}s`;
  }
}

export function automationBanner(pane: string, agent: Agent, session?: Session): HTMLElement | null {
  const wait = agent.usage_limit;
  if (wait) {
    const text = h("span", { "data-reset-at": wait.reset_at });
    const banner = h("div", { class: "automation-banner usage-wait", role: "status" },
      text,
      h("button", { onclick: () => conn.send({ t: "usage_cancel", pane }) }, "Cancel"),
      h("button", { onclick: () => conn.send({ t: "usage_resume", pane }) }, "Resume now"),
    );
    refreshAutomation(banner);
    return banner;
  }
  const idle = agent.idle;
  if (!idle?.enabled) return null;
  const remaining = Math.max(0, Math.ceil(idle.due_at / 1000 - conn.serverNow()));
  const text = idle.armed
    ? h("span", { "data-idle-due-at": idle.due_at, "data-idle-count": Math.min(idle.max, idle.count + 1), "data-idle-max": idle.max }, `Idle re-prompt ${Math.min(idle.max, idle.count + 1)}/${idle.max} in ${remaining}s`)
    : h("span", null, idle.stopped ?? `Idle re-prompting armed after work (${idle.count}/${idle.max})`);
  return h("div", { class: "automation-banner idle-wait", role: "status" },
    text,
    session ? h("button", { onclick: () => openIdle(pane, session) }, "Settings") : null,
    h("button", { title: "Pause and switch off idle re-prompting for this session", onclick: () => session && conn.send({ t: "idle_session_save", pane, config: { ...session.idle, enabled: false } }) }, "Off"),
  );
}
