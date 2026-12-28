// Opt-in idle re-prompting defaults, the tmux-local session popup, and shared automation banners.

import { conn } from "./conn";
import { effectiveIdle } from "./idleconfig";
import { clearable, h, switchRow } from "./dom";
import { openSheet } from "./sheet";
import { currentTree } from "./tree";
import type { Agent, IdleDefaults, Session, SessionIdle, UsageLimitView } from "./types";
import {
  USAGE_PRESETS,
  defaultCancelAgentTimer,
  formatRetryClock,
  formatUsageBannerText,
  formatUsageTag,
  localDayKey,
  parseLocalDateTimeInput,
  toLocalDateTimeInput,
} from "./usagetime";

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

function skewMs(): number {
  return conn.serverNow() * 1000 - Date.now();
}

function updateUsageElement(el: HTMLElement, nowSec: number, skew: number, dayKey: string) {
  const resetAt = Number(el.dataset.resetAt);
  let next: string;
  if (el.dataset.usageCompact === "1") {
    next = formatUsageTag(resetAt, nowSec);
  } else {
    const agentTimer = el.dataset.agentTimer === "1";
    const agentTimerAt = el.dataset.agentTimerAt ? Number(el.dataset.agentTimerAt) : null;
    // Cache formatted clock strings per local day so the 1-second ticker only recalculates countdowns.
    if (el.dataset.clockDay !== dayKey) {
      const nowMs = nowSec * 1000;
      el.dataset.clockDay = dayKey;
      el.dataset.clockText = formatRetryClock(resetAt, nowMs, skew);
      el.dataset.agentClockText =
        agentTimer && agentTimerAt !== null ? formatRetryClock(agentTimerAt, nowMs, skew) : "";
    }
    next = formatUsageBannerText(
      {
        reset_at: resetAt,
        custom: el.dataset.usageCustom === "1",
        agent_timer: agentTimer,
        agent_timer_at: agentTimerAt,
      },
      nowSec,
      el.dataset.clockText ?? "",
      agentTimer && agentTimerAt !== null ? (el.dataset.agentClockText ?? "") : null,
    );
  }
  if (el.textContent !== next) el.textContent = next;
}

/** Replaces only a countdown's text, rather than rebuilding a row under a touch. */
export function refreshAutomation(root: ParentNode) {
  const nowSec = conn.serverNow();
  const skew = skewMs();
  const dayKey = localDayKey(nowSec * 1000, skew);
  if (root instanceof HTMLElement && root.dataset.resetAt !== undefined) {
    updateUsageElement(root, nowSec, skew, dayKey);
  }
  for (const el of root.querySelectorAll<HTMLElement>("[data-reset-at]")) {
    updateUsageElement(el, nowSec, skew, dayKey);
  }
  for (const el of root.querySelectorAll<HTMLElement>("[data-idle-due-at]")) {
    const remaining = Math.max(0, Math.ceil(Number(el.dataset.idleDueAt) / 1000 - nowSec));
    const next = `Idle re-prompt ${el.dataset.idleCount}/${el.dataset.idleMax} in ${remaining}s`;
    if (el.textContent !== next) el.textContent = next;
  }
}

export function usageStateTag(wait: UsageLimitView): HTMLElement {
  const el = h("span", {
    class: "state usage-wait",
    "data-reset-at": wait.reset_at,
    "data-usage-compact": "1",
  });
  refreshAutomation(el);
  return el;
}

/** Bottom sheet letting the user pick a custom retry time, keeping or cancelling the agent's timer. */
export function openUsageRetry(pane: string, wait: UsageLimitView, session?: Session) {
  const skew = skewMs();
  let chosenMs = wait.reset_at;
  let cancelAgent = defaultCancelAgentTimer(wait, chosenMs);
  let userTouchedToggle = false;

  const input = h("input", {
    type: "datetime-local",
    class: "usage-time-input",
    value: toLocalDateTimeInput(chosenMs, skew),
    min: toLocalDateTimeInput(conn.serverNow() * 1000, skew),
    "aria-label": "Retry date and time",
  }) as HTMLInputElement;
  const errorEl = h("p", { class: "usage-error", role: "alert" });
  const toggleSlot = h("div", null);

  const drawToggle = () => {
    if (!wait.agent_timer || !wait.can_cancel_agent_timer) {
      toggleSlot.replaceChildren();
      return;
    }
    const agentWhen = wait.agent_timer_at !== null
      ? formatRetryClock(wait.agent_timer_at, conn.serverNow() * 1000, skew)
      : null;
    toggleSlot.replaceChildren(
      switchRow(
        "Cancel agent's built-in timer",
        agentWhen
          ? `Stops the agent's own ${agentWhen} timer so only your chosen time runs. Leave off to keep it untouched.`
          : "Stops the agent's own timer so only your chosen time runs. Leave off to keep it untouched.",
        cancelAgent,
        false,
        (on) => {
          userTouchedToggle = true;
          cancelAgent = on;
          drawToggle();
        },
      ),
    );
  };

  const applyTime = (ms: number, resetToggle = false) => {
    chosenMs = ms;
    input.value = toLocalDateTimeInput(ms, skew);
    errorEl.textContent = "";
    if (resetToggle) {
      userTouchedToggle = false;
      cancelAgent = false;
    } else if (!userTouchedToggle) {
      cancelAgent = defaultCancelAgentTimer(wait, ms);
    }
    drawToggle();
  };

  const syncInput = () => {
    errorEl.textContent = "";
    const parsed = parseLocalDateTimeInput(input.value, skew);
    chosenMs = parsed ?? Number.NaN;
    if (parsed !== null && !userTouchedToggle) {
      cancelAgent = defaultCancelAgentTimer(wait, parsed);
      drawToggle();
    }
  };
  input.addEventListener("input", syncInput);
  input.addEventListener("change", syncInput);

  const nowMs = conn.serverNow() * 1000;
  const presetButtons: HTMLElement[] = USAGE_PRESETS.map((p) =>
    h(
      "button",
      {
        type: "button",
        class: "usage-preset",
        onclick: () => applyTime(Math.round(conn.serverNow() * 1000 + p.minutes * 60_000)),
      },
      p.label,
    ),
  );
  if (wait.default_reset_at !== null && wait.default_reset_at > nowMs) {
    const defClock = formatRetryClock(wait.default_reset_at, nowMs, skew);
    const label = wait.agent_timer ? `Keep agent timer (${defClock})` : `Auto (${defClock})`;
    presetButtons.push(
      h(
        "button",
        {
          type: "button",
          class: "usage-preset",
          onclick: () => applyTime(wait.default_reset_at!, true),
        },
        label,
      ),
    );
  }

  const agentHint = wait.agent_timer
    ? h(
        "p",
        { class: "hint" },
        wait.agent_timer_at !== null
          ? `This agent has its own auto-continue timer set for ${formatRetryClock(wait.agent_timer_at, nowMs, skew)}.`
          : "This agent has its own built-in auto-continue timer running.",
      )
    : null;

  drawToggle();
  const close = openSheet(
    h(
      "form",
      {
        class: "sheet-form",
        onsubmit: (e: Event) => {
          e.preventDefault();
          const curNowMs = conn.serverNow() * 1000;
          if (!Number.isFinite(chosenMs) || chosenMs <= curNowMs) {
            errorEl.textContent = "Choose a future time, or tap Resume now.";
            return;
          }
          const target = Math.round(chosenMs);
          const cancel = cancelAgent;
          void close().then(() => {
            conn.send({ t: "usage_reschedule", pane, due_ms: target, cancel_agent_timer: cancel });
          });
        },
      },
      h("h2", null, "Retry after usage limit"),
      session ? h("h3", { class: "sheet-sub" }, session.name) : null,
      agentHint,
      h("div", { class: "usage-presets" }, ...presetButtons),
      h("label", null, "Retry at", input),
      toggleSlot,
      errorEl,
      h(
        "div",
        { class: "sheet-actions" },
        h("button", { type: "button", onclick: () => close() }, "Cancel"),
        h("button", { type: "submit", class: "primary" }, "Save"),
      ),
    ),
  );
}

function openUsageCancel(pane: string, wait: UsageLimitView, session?: Session) {
  if (!wait.agent_timer) {
    conn.send({ t: "usage_cancel", pane, cancel_agent_timer: false });
    return;
  }
  const skew = skewMs();
  const when = wait.agent_timer_at !== null
    ? ` set for ${formatRetryClock(wait.agent_timer_at, conn.serverNow() * 1000, skew)}`
    : "";
  const close = openSheet(
    h("h2", null, "Cancel automatic retry?"),
    session ? h("h3", { class: "sheet-sub" }, session.name) : null,
    h(
      "p",
      { class: "sheet-text" },
      `This agent also has its own auto-continue timer${when}. Keep it untouched or cancel both?`,
    ),
    h(
      "div",
      { class: "menu" },
      h(
        "button",
        {
          type: "button",
          class: "menu-item",
          onclick: () => void close().then(() => conn.send({ t: "usage_cancel", pane, cancel_agent_timer: false })),
        },
        "Cancel mobimux only (keep agent's timer)",
      ),
      wait.can_cancel_agent_timer
        ? h(
            "button",
            {
              type: "button",
              class: "menu-item danger",
              onclick: () => void close().then(() => conn.send({ t: "usage_cancel", pane, cancel_agent_timer: true })),
            },
            "Cancel both (stop agent's timer too)",
          )
        : null,
    ),
    h("div", { class: "sheet-actions" }, h("button", { type: "button", onclick: () => close() }, "Keep waiting")),
  );
}

export function automationBanner(pane: string, agent: Agent, session?: Session): HTMLElement | null {
  const wait = agent.usage_limit;
  if (wait) {
    const text = h("span", {
      "data-reset-at": wait.reset_at,
      "data-usage-custom": wait.custom ? "1" : "",
      "data-agent-timer": wait.agent_timer ? "1" : "",
      "data-agent-timer-at": wait.agent_timer_at ?? "",
    });
    const banner = h(
      "div",
      { class: "automation-banner usage-wait", role: "status" },
      text,
      h(
        "div",
        { class: "automation-actions" },
        h("button", { type: "button", onclick: () => openUsageCancel(pane, wait, session) }, "Cancel"),
        h("button", { type: "button", onclick: () => openUsageRetry(pane, wait, session) }, "Retry at…"),
        h("button", { type: "button", onclick: () => conn.send({ t: "usage_resume", pane }) }, "Resume now"),
      ),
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
