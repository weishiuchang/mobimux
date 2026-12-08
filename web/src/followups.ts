// Follow-ups: the global defaults (reviewer prompts and action options), the per-session sheet
// that switches reviewers and actions on and overrides them, and a run's page.

import { conn } from "./conn";
import { clearable, h, switchRow, toast } from "./dom";
import { addIcon, anyStopIcon, branchIcon, commitIcon, gearIcon, pushIcon, reviewIcon, shellIcon, sparkleIcon } from "./icons";
import { renderSharedMarkdown } from "./markdown";
import { modelSelect } from "./modelselect";
import { pathCompletion } from "./pathcomplete";
import { searchGroup, searchItem } from "./settingssearch";
import { openSheet, openSheetClass } from "./sheet";
import { currentTree } from "./tree";
import type {
  FollowupActions,
  FollowupConfig,
  FollowupReviewer,
  FollowupReviewerView,
  Pane,
  ServerMsg,
  Session,
  SessionFollowups,
} from "./types";

type OptionsFor = {
  branch: { name: string };
  ai: { name: string; agent: string; model: string; prompt: string };
  add: { all: boolean };
  commit: { message: string };
  push: { force: boolean };
  shell: { command: string; timeout_secs: number };
};
type ActionKey = keyof OptionsFor;

const ACTION_KEYS: ActionKey[] = ["ai", "branch", "add", "commit", "push", "shell"];
const ACTION_LABEL: Record<ActionKey, string> = {
  branch: "git branch",
  ai: "AI remediation",
  add: "git add",
  commit: "git commit",
  push: "git push",
  shell: "Shell command",
};
const ACTION_ICON: Record<ActionKey, () => SVGSVGElement> = {
  branch: branchIcon,
  ai: sparkleIcon,
  add: addIcon,
  commit: commitIcon,
  push: pushIcon,
  shell: shellIcon,
};
const emptyActions = (): FollowupActions => ({ branch: null, ai: null, add: null, commit: null, push: null, shell: null });
function defaultOptions<K extends ActionKey>(key: K): OptionsFor[K] {
  switch (key) {
    case "branch":
      return { name: "{session}-{date}" } as OptionsFor[K];
    case "ai":
      return {
        name: "AI remediation",
        agent: preferredAgent(),
        model: "",
        prompt: "Address the reviewers' findings and report what you change.",
      } as OptionsFor[K];
    case "add":
      return { all: false } as OptionsFor[K];
    case "commit":
      return { message: "mobimux: follow-up for {session}" } as OptionsFor[K];
    case "push":
      return { force: false } as OptionsFor[K];
    case "shell":
      return { command: "", timeout_secs: 600 } as OptionsFor[K];
  }
}

function normalize(s?: SessionFollowups | null): SessionFollowups {
  const a = s?.actions;
  return {
    reviewers: { ...(s?.reviewers ?? {}) },
    files_changed: s?.files_changed ?? true,
    project_dir: s?.project_dir ?? "",
    actions: {
      branch: { enabled: a?.branch?.enabled ?? false, options: a?.branch?.options ?? null },
      ai: { enabled: a?.ai?.enabled ?? false, options: a?.ai?.options ?? null },
      add: { enabled: a?.add?.enabled ?? false, options: a?.add?.options ?? null },
      commit: { enabled: a?.commit?.enabled ?? false, options: a?.commit?.options ?? null },
      push: { enabled: a?.push?.enabled ?? false, options: a?.push?.options ?? null },
      shell: { enabled: a?.shell?.enabled ?? false, options: a?.shell?.options ?? null },
    },
  };
}

function defaults(): FollowupConfig {
  return currentTree()?.settings.followup_defaults ?? { reviewers: [], actions: emptyActions() };
}

/** pi when the server offers it, else the first agent it can start. */
function preferredAgent(): string {
  const agents = currentTree()?.agents ?? [];
  return agents.includes("pi") ? "pi" : agents[0] ?? "pi";
}

function sameAction<K extends ActionKey>(key: K, a: OptionsFor[K], b: OptionsFor[K]): boolean {
  switch (key) {
    case "branch":
      return (a as OptionsFor["branch"]).name === (b as OptionsFor["branch"]).name;
    case "ai": {
      const x = a as OptionsFor["ai"];
      const y = b as OptionsFor["ai"];
      return x.name === y.name && x.agent === y.agent && x.model === y.model && x.prompt === y.prompt;
    }
    case "add":
      return (a as OptionsFor["add"]).all === (b as OptionsFor["add"]).all;
    case "commit":
      return (a as OptionsFor["commit"]).message === (b as OptionsFor["commit"]).message;
    case "push":
      return (a as OptionsFor["push"]).force === (b as OptionsFor["push"]).force;
    case "shell":
      return (
        (a as OptionsFor["shell"]).command === (b as OptionsFor["shell"]).command &&
        (a as OptionsFor["shell"]).timeout_secs === (b as OptionsFor["shell"]).timeout_secs
      );
  }
}

function effectiveAction<K extends ActionKey>(
  key: K,
  config: SessionFollowups,
  defaults: FollowupConfig,
): { enabled: boolean; options: OptionsFor[K]; overridden: boolean } {
  const toggle = config.actions[key];
  const fallback = (defaults.actions[key] ?? defaultOptions(key)) as OptionsFor[K];
  const options = (toggle?.options ?? fallback) as OptionsFor[K];
  return {
    enabled: toggle?.enabled ?? false,
    options,
    overridden: toggle?.options != null && !sameAction(key, options, fallback),
  };
}

function effectiveReviewers(config: SessionFollowups, defaults: FollowupConfig) {
  return defaults.reviewers.map((r) => {
    const over = config.reviewers[r.id];
    const agent = over?.agent ?? r.agent;
    const model = over?.model ?? r.model;
    const prompt = over?.prompt ?? r.prompt;
    return {
      def: r,
      enabled: over?.enabled ?? false,
      agent,
      model,
      prompt,
      overridden: agent !== r.agent || model !== r.model || prompt !== r.prompt,
    };
  });
}

/** What a session's follow-ups do when its agent stops, as icons for its home-page row: a struck
 * file when every stop runs them, files changed or not; an eye with the number of reviewers on;
 * then each action on, in the order they run. In the accent colour while a run is active. Null
 * when nothing is on. */
export function followupMarks(session: Session): HTMLElement | null {
  const config = normalize(session.followups);
  const reviewers = effectiveReviewers(config, defaults())
    .filter((r) => r.enabled)
    .map((r) => r.def.name);
  const actions = ACTION_KEYS.filter((key) => config.actions[key].enabled);
  if (!reviewers.length && !actions.length) return null;
  const running = (currentTree()?.followups ?? []).some((r) => r.parent === session.key && r.state === "running");
  const anyStop = "On every stop, files changed or not";
  const reviewersText = `Reviewers: ${reviewers.join(", ")}`;
  const mark = (title: string, ...children: (Node | string)[]) => h("span", { class: "followup-mark", title }, ...children);
  const said = [config.files_changed ? "" : anyStop, reviewers.length ? reviewersText : "", ...actions.map((key) => ACTION_LABEL[key])];
  return h(
    "span",
    {
      class: `followup-marks${running ? " running" : ""}`,
      role: "img",
      "aria-label": `Follow-ups${running ? ", running" : ""}: ${said.filter(Boolean).join("; ")}`,
    },
    config.files_changed ? null : mark(anyStop, anyStopIcon()),
    reviewers.length ? mark(reviewersText, reviewIcon(), h("span", { class: "followup-count" }, String(reviewers.length))) : null,
    ...actions.map((key) => mark(ACTION_LABEL[key], ACTION_ICON[key]())),
  );
}

/** A model picker for a reviewer or remediation action: the agent's own list, with its current
 * model kept even when it is no longer offered. The search field filters on this device only. */
function modelPicker(agent: string, current: string, changed: (model: string) => void) {
  const models = modelSelect(changed);
  let req = 0;
  let wanted = current;
  const load = (a: string) => {
    const mine = ++req;
    models.setModels([], "", { defaultLabel: "Default (loading…)", resetSearch: true });
    models.setDisabled(true);
    conn.send({ t: "models", agent: a, req: mine });
  };
  const off = conn.on((m: ServerMsg) => {
    if (m.t !== "models" || m.req !== req) return;
    models.setModels(m.models, wanted);
    models.setDisabled(false);
  });
  load(agent);
  return {
    el: models.el,
    value: models.value,
    setAgent: (a: string) => {
      wanted = "";
      load(a);
    },
    stop: off,
  };
}

function saveDefaults(config: FollowupConfig) {
  conn.send({ t: "followup_defaults_save", config });
}

/** An options sheet just shorter than the sheet it opens from; 78dvh when opened from Settings. */
function openOptions(...children: (Node | string | null | undefined | false)[]) {
  const sheets = document.querySelectorAll<HTMLElement>(".sheet-backdrop .sheet");
  const parent = sheets[sheets.length - 1];
  const close = openSheetClass("options-sheet", ...children);
  if (parent) {
    const open = document.querySelectorAll<HTMLElement>(".sheet-backdrop .sheet");
    const mine = open[open.length - 1];
    if (mine) mine.style.height = `${Math.max(240, parent.getBoundingClientRect().height - 24)}px`;
  }
  return close;
}

/** The Settings card: the defaults every session starts from. Reviewers and actions are listed
 * inline; each has a cog for its settings, and there are no on/off switches here. */
export function renderFollowupSettings(card: HTMLElement, rendered?: () => void) {
  const config = defaults();
  const draft: FollowupConfig = JSON.parse(JSON.stringify(config));
  draft.actions = { ...emptyActions(), ...draft.actions };
  const reviewersBox = h("div", { class: "server-list" });
  const actionsBox = h("div", { class: "server-list" });
  let mounted = false;
  const draw = () => {
    reviewersBox.replaceChildren(
      ...draft.reviewers.map((r, i) =>
        searchItem(
          h(
            "div",
            { class: "server-entry" },
            h("span", { class: "server-names" }, h("div", null, r.name), h("div", { class: "hint" }, `${r.agent}${r.model ? ` · ${r.model}` : ""}`)),
            h(
              "button",
              {
                class: "icon gear-btn",
                title: `${r.name} settings`,
                "aria-label": `${r.name} settings`,
                onclick: () => editDefaultReviewer(draft, i, draw),
              },
              gearIcon(),
            ),
          ),
          `Reviewer ${r.name} ${r.agent} ${r.model} ${r.prompt}`,
        ),
      ),
      ...(draft.reviewers.length < 4
        ? [
            searchItem(
              h(
                "button",
                {
                  class: "wide",
                  onclick: () => {
                    const id = `r${Date.now().toString(16)}`;
                    draft.reviewers.push({
                      id,
                      name: "Reviewer",
                      agent: preferredAgent(),
                      model: "",
                      prompt: "",
                    });
                    editDefaultReviewer(draft, draft.reviewers.length - 1, draw);
                  },
                },
                "Add a reviewer",
              ),
              "Add a reviewer",
            ),
          ]
        : []),
    );
    actionsBox.replaceChildren(
      ...ACTION_KEYS.map((key) =>
        searchItem(
          h(
            "div",
            { class: "server-entry" },
            h(
              "span",
              { class: "server-names" },
              h("div", null, ACTION_LABEL[key]),
              h("div", { class: "hint" }, draft.actions[key] ? actionSummary(key, draft.actions[key]!) : "Not in the defaults"),
            ),
            h(
              "button",
              {
                class: "icon gear-btn",
                title: `${ACTION_LABEL[key]} settings`,
                "aria-label": `${ACTION_LABEL[key]} settings`,
                onclick: () => editDefaultAction(key, draft, draw),
              },
              gearIcon(),
            ),
          ),
          `Action ${ACTION_LABEL[key]} ${draft.actions[key] ? actionSummary(key, draft.actions[key]!) : "Not in the defaults"} ${JSON.stringify(draft.actions[key] ?? {})}`,
        ),
      ),
    );
    if (mounted) rendered?.();
  };
  draw();
  card.replaceChildren(
    h("h3", null, "Follow-ups"),
    h(
      "p",
      { class: "hint" },
      "Defaults for every session: reviewer prompts and action options. Swipe an agent right to switch its reviewers and actions on, or override them for that session.",
    ),
    searchGroup(h("div", { class: "search-section" }, h("h4", null, "Reviewers"), reviewersBox)),
    searchGroup(
      h(
        "div",
        { class: "search-section" },
        h("h4", null, "Actions after successful reviews"),
        actionsBox,
      ),
    ),
  );
  mounted = true;
  rendered?.();
}

function actionSummary<K extends ActionKey>(key: K, options: OptionsFor[K]): string {
  switch (key) {
    case "branch":
      return `Branch ${(options as OptionsFor["branch"]).name}`;
    case "ai": {
      const ai = options as OptionsFor["ai"];
      return `${ai.name || "AI remediation"} · ${ai.agent}${ai.model ? ` · ${ai.model}` : ""}`;
    }
    case "add":
      return (options as OptionsFor["add"]).all ? "Stage all changes (-A)" : "Stage the files changed while it worked";
    case "commit":
      return `Commit: ${(options as OptionsFor["commit"]).message}`;
    case "push":
      return (options as OptionsFor["push"]).force ? "Push the current branch (force with lease)" : "Push the current branch";
    case "shell":
      return `Run: ${(options as OptionsFor["shell"]).command}`;
  }
}

function editDefaultReviewer(draft: FollowupConfig, index: number, done: () => void) {
  const r = draft.reviewers[index];
  if (!r) return;
  const name = h("input", { type: "text", maxlength: 40, value: r.name }) as HTMLInputElement;
  const agentSel = h(
    "select",
    { "aria-label": "Agent" },
    ...(currentTree()?.agents ?? []).map((a) => h("option", { value: a }, a)),
  ) as HTMLSelectElement;
  agentSel.value = r.agent;
  let model = r.model;
  const models = modelPicker(r.agent, r.model, (m) => {
    model = m;
    update();
  });
  const prompt = h("textarea", { class: "prompt-edit", rows: 12, maxlength: 4000 }) as HTMLTextAreaElement;
  prompt.value = r.prompt;
  function update() {
    draft.reviewers[index] = {
      ...r,
      name: name.value.trim(),
      agent: agentSel.value,
      model,
      prompt: prompt.value,
    };
    saveDefaults(draft);
    done();
  }
  name.addEventListener("input", update);
  agentSel.addEventListener("change", () => {
    model = "";
    models.setAgent(agentSel.value);
    update();
  });
  prompt.addEventListener("input", update);
  const close = openOptions(
    h("h2", null, "Reviewer"),
    h("label", null, "Name", clearable(name)),
    h("label", null, "Agent", agentSel),
    h("label", null, "Model", models.el),
    h("label", null, "Prompt", clearable(prompt)),
    h(
      "div",
      { class: "sheet-actions" },
      h(
        "button",
        {
          class: "danger",
          disabled: draft.reviewers.length <= 1,
          onclick: () => {
            draft.reviewers.splice(index, 1);
            saveDefaults(draft);
            done();
            void close();
          },
        },
        "Delete",
      ),
    ),
  );
  void close.done.then(() => models.stop());
}

/** A sheet for one action's options. Every change is saved as it is made. */
function editActionOptions<K extends ActionKey>(
  key: K,
  initial: OptionsFor[K],
  change: (options: OptionsFor[K]) => void,
) {
  if (key === "ai") {
    editAiAction(initial as OptionsFor["ai"], change as (options: OptionsFor["ai"]) => void);
    return;
  }
  const opts: OptionsFor[K] = { ...initial };
  const emit = () => change({ ...opts });
  const body: (Node | string)[] = [h("h2", null, `${ACTION_LABEL[key]} options`)];
  let stopCompletion: (() => void) | null = null;
  if (key === "branch") {
    const input = h("input", { type: "text", value: (opts as OptionsFor["branch"]).name }) as HTMLInputElement;
    body.push(
      h("label", null, "Branch name", clearable(input)),
      h("p", { class: "hint" }, "Placeholders: {session}, {run}, {date}, {folder} (the session's project folder). The branch must not exist yet."),
    );
    input.addEventListener("input", () => {
      (opts as OptionsFor["branch"]).name = input.value;
      emit();
    });
  } else if (key === "add") {
    const all = h("input", { type: "checkbox" }) as HTMLInputElement;
    all.checked = (opts as OptionsFor["add"]).all;
    all.addEventListener("change", () => {
      (opts as OptionsFor["add"]).all = all.checked;
      emit();
    });
    body.push(h("label", { class: "check" }, all, " -A (all changes), including files changed before this run"));
  } else if (key === "commit") {
    const input = h("input", { type: "text", value: (opts as OptionsFor["commit"]).message }) as HTMLInputElement;
    body.push(
      h("label", null, "Commit message", clearable(input)),
      h("p", { class: "hint" }, "Placeholders: {session}, {run}, {date}, {folder} (the session's project folder)."),
    );
    input.addEventListener("input", () => {
      (opts as OptionsFor["commit"]).message = input.value;
      emit();
    });
  } else if (key === "push") {
    const force = h("input", { type: "checkbox" }) as HTMLInputElement;
    force.checked = (opts as OptionsFor["push"]).force;
    force.addEventListener("change", () => {
      (opts as OptionsFor["push"]).force = force.checked;
      emit();
    });
    body.push(
      h("label", { class: "check" }, force, " Force push (with lease)"),
      h("p", { class: "hint" }, "Only the current branch is pushed, never all branches."),
    );
  } else {
    const command = h("input", {
      type: "text",
      value: (opts as OptionsFor["shell"]).command,
      autocapitalize: "off",
      autocorrect: "off",
      spellcheck: "false",
    }) as HTMLInputElement;
    const timeout = h("input", {
      type: "number",
      min: 1,
      max: 3600,
      value: (opts as OptionsFor["shell"]).timeout_secs,
    }) as HTMLInputElement;
    const completion = pathCompletion(command, { rooted: true }, () => {});
    stopCompletion = completion.stop;
    body.push(
      h("label", null, "Command", clearable(command)),
      completion.box,
      h("label", null, "Timeout (seconds)", timeout),
      h("p", { class: "hint" }, "Runs in the session's project folder after the git steps, without a terminal."),
    );
    command.addEventListener("input", () => {
      (opts as OptionsFor["shell"]).command = command.value;
      emit();
    });
    timeout.addEventListener("input", () => {
      (opts as OptionsFor["shell"]).timeout_secs = Number(timeout.value);
      emit();
    });
  }
  const close = openOptions(...body);
  void close.done.then(() => stopCompletion?.());
}

/** The AI remediation action's options: the same name/agent/model/prompt fields as a reviewer. */
function editAiAction(initial: OptionsFor["ai"], change: (options: OptionsFor["ai"]) => void) {
  const name = h("input", { type: "text", maxlength: 40, value: initial.name }) as HTMLInputElement;
  const agentSel = h(
    "select",
    { "aria-label": "Agent" },
    ...(currentTree()?.agents ?? []).map((a) => h("option", { value: a }, a)),
  ) as HTMLSelectElement;
  agentSel.value = initial.agent || preferredAgent();
  let model = initial.model;
  const models = modelPicker(agentSel.value, model, (m) => {
    model = m;
    emit();
  });
  const prompt = h("textarea", { class: "prompt-edit", rows: 12, maxlength: 4000 }) as HTMLTextAreaElement;
  prompt.value = initial.prompt;
  function emit() {
    change({ name: name.value.trim(), agent: agentSel.value, model, prompt: prompt.value });
  }
  name.addEventListener("input", emit);
  agentSel.addEventListener("change", () => {
    model = "";
    models.setAgent(agentSel.value);
    emit();
  });
  prompt.addEventListener("input", emit);
  const close = openOptions(
    h("h2", null, "AI remediation"),
    h("label", null, "Name", clearable(name)),
    h("label", null, "Agent", agentSel),
    h("label", null, "Model", models.el),
    h("label", null, "Prompt", clearable(prompt)),
    h(
      "p",
      { class: "hint" },
      "Runs after the reviewers finish, before git branch/add/commit/push. It reads the transcripts of the session's live reviewers and edits files; the git actions then stage and commit them. With no associated reviewer sessions, or no reviewer transcript available, it is skipped.",
    ),
  );
  void close.done.then(() => models.stop());
}

function editDefaultAction<K extends ActionKey>(key: K, draft: FollowupConfig, done: () => void) {
  const current = (draft.actions[key] ?? defaultOptions(key)) as OptionsFor[K];
  editActionOptions(key, current, (options) => {
    (draft.actions as unknown as Record<string, unknown>)[key] = options;
    saveDefaults(draft);
    done();
  });
}

/** The Follow-ups sheet: every reviewer and action, with a switch and a cog for this session. */
export function openFollowups(pane: Pane, session: Session) {
  const config = normalize(session.followups);
  const list = h("div", { class: "server-list" });
  openSheet(
    h("h2", null, "Follow-ups"),
    h("p", { class: "hint" }, `${session.name}: switch on reviewers and actions for this session. The cog overrides a default just here.`),
    list,
  );
  const save = () => conn.send({ t: "followup_session_save", pane: pane.key, config });
  const draw = () => {
    const defs = defaults();
    const reviewers = effectiveReviewers(config, defs);
    const canRun = config.project_dir.trim().length > 0;
    const running = (currentTree()?.followups ?? []).filter(
      (r) => r.parent === session.key && r.state === "running",
    );
    list.replaceChildren(
      h(
        "div",
        { class: "switch-list" },
        h(
          "label",
          null,
          "Project folder",
          h("input", {
            type: "text",
            value: config.project_dir,
            placeholder: "~/gitcm/… or /absolute/path",
            autocapitalize: "off",
            autocorrect: "off",
            spellcheck: "false",
            onchange: (e: Event) => {
              const dir = (e.target as HTMLInputElement).value.trim();
              config.project_dir = dir;
              if (!dir) {
                for (const r of Object.values(config.reviewers)) r.enabled = false;
                for (const key of ACTION_KEYS) config.actions[key].enabled = false;
              }
              save();
              draw();
            },
          }),
        ),
        h(
          "p",
          { class: "hint" },
          "Required: reviewers and actions run here. Empty blocks them.",
        ),
        switchRow(
          "Only when files changed",
          "Review when agent has stopped AND there are file changes",
          config.files_changed,
          false,
          (on) => {
            config.files_changed = on;
            save();
            draw();
          },
        ),
      ),
      h("h3", { class: "sheet-sub" }, "Reviewers"),
      ...reviewers.map((r) =>
        h(
          "div",
          { class: "switch-gear" },
          switchRow(
            r.def.name,
            `${r.agent}${r.model ? ` · ${r.model}` : ""}`,
            r.enabled,
            !canRun && !r.enabled,
            (on) => {
              const over = config.reviewers[r.def.id] ?? { enabled: false, agent: null, model: null, prompt: null };
              config.reviewers[r.def.id] = { ...over, enabled: on };
              save();
              draw();
            },
            r.overridden,
            () => {
              const over = config.reviewers[r.def.id];
              if (!over) return;
              config.reviewers[r.def.id] = {
                enabled: over.enabled,
                agent: null,
                model: null,
                prompt: null,
              };
              save();
              draw();
            },
          ),
          h(
            "button",
            {
              class: "icon gear-btn",
              title: `${r.def.name} settings for this session`,
              "aria-label": `${r.def.name} settings for this session`,
              onclick: () => editSessionReviewer(r.def.id, r, config, save, draw),
            },
            gearIcon(),
          ),
        ),
      ),
      h("h3", { class: "sheet-sub" }, "Actions after successful reviews"),
      ...ACTION_KEYS.map((key) => {
        const a = effectiveAction(key, config, defs);
        return h(
          "div",
          { class: "switch-gear" },
          switchRow(
            ACTION_LABEL[key],
            actionSummary(key, a.options),
            a.enabled,
            !canRun && !a.enabled,
            (on) => {
              (config.actions as unknown as Record<string, { enabled: boolean; options: unknown }>)[key] = {
                ...config.actions[key],
                enabled: on,
              };
              save();
              draw();
            },
            a.overridden,
            () => {
              (config.actions as unknown as Record<string, { enabled: boolean; options: unknown }>)[key] = {
                enabled: config.actions[key].enabled,
                options: null,
              };
              save();
              draw();
            },
          ),
          h(
            "button",
            {
              class: "icon gear-btn",
              title: `${ACTION_LABEL[key]} settings for this session`,
              "aria-label": `${ACTION_LABEL[key]} settings for this session`,
              onclick: () => editSessionAction(key, config, defs, save, draw),
            },
            gearIcon(),
          ),
        );
      }),
      ...(running.length
        ? [
            h("h3", { class: "sheet-sub" }, "Runs"),
            ...running.map((r) =>
              h(
                "a",
                { class: "server-entry", href: `#/followups/${r.id}` },
                h(
                  "span",
                  { class: "server-names" },
                  h("div", null, "Follow-up"),
                  h(
                    "div",
                    { class: "hint" },
                    `${r.reviewers.filter((x) => x.state === "idle" || x.state === "ended" || x.state === "failed").length}/${r.reviewers.length} reviewers done`,
                  ),
                ),
              ),
            ),
          ]
        : []),
      h(
        "button",
        {
          class: "wide",
          disabled: !canRun,
          onclick: () => {
            conn.send({ t: "followup_run", pane: pane.key });
            toast("Starting follow-up");
          },
        },
        "Run enabled reviewers & actions now",
      ),
    );
  };
  draw();
}

function reviewerEditor(
  title: string,
  initial: { agent: string; model: string; prompt: string },
  save: (agent: string, model: string, prompt: string) => void,
) {
  const agentSel = h(
    "select",
    { "aria-label": "Agent" },
    ...(currentTree()?.agents ?? []).map((a) => h("option", { value: a }, a)),
  ) as HTMLSelectElement;
  agentSel.value = initial.agent;
  let model = initial.model;
  const models = modelPicker(initial.agent, initial.model, (m) => {
    model = m;
    update();
  });
  const prompt = h("textarea", { class: "prompt-edit", rows: 12, maxlength: 4000 }) as HTMLTextAreaElement;
  prompt.value = initial.prompt;
  function update() {
    save(agentSel.value, model, prompt.value);
  }
  agentSel.addEventListener("change", () => {
    model = "";
    models.setAgent(agentSel.value);
    update();
  });
  prompt.addEventListener("input", update);
  const close = openOptions(
    h("h2", null, title),
    h("label", null, "Agent", agentSel),
    h("label", null, "Model", models.el),
    h("label", null, "Prompt", clearable(prompt)),
  );
  void close.done.then(() => models.stop());
}

function editSessionReviewer(
  id: string,
  effective: { agent: string; model: string; prompt: string },
  config: SessionFollowups,
  save: () => void,
  done: () => void,
) {
  reviewerEditor("Reviewer for this session", effective, (agent, model, prompt) => {
    config.reviewers[id] = {
      enabled: config.reviewers[id]?.enabled ?? false,
      agent,
      model,
      prompt,
    };
    save();
    done();
  });
}

function editSessionAction<K extends ActionKey>(
  key: K,
  config: SessionFollowups,
  defs: FollowupConfig,
  save: () => void,
  done: () => void,
) {
  const effective = effectiveAction(key, config, defs);
  editActionOptions(key, effective.options, (options) => {
    (config.actions as unknown as Record<string, unknown>)[key] = {
      enabled: effective.enabled,
      options,
    };
    save();
    done();
  });
}

function editBulkReviewer(
  reviewer: FollowupReviewer,
  configs: SessionFollowups[],
  save: () => void,
  done: () => void,
) {
  reviewerEditor(`Reviewer for ${configs.length} sessions`, reviewer, (agent, model, prompt) => {
    for (const config of configs) {
      config.reviewers[reviewer.id] = {
        enabled: config.reviewers[reviewer.id]?.enabled ?? false,
        agent,
        model,
        prompt,
      };
    }
    save();
    done();
  });
}

function editBulkAction<K extends ActionKey>(
  key: K,
  defs: FollowupConfig,
  configs: SessionFollowups[],
  save: () => void,
  done: () => void,
) {
  const initial = (defs.actions[key] ?? defaultOptions(key)) as OptionsFor[K];
  editActionOptions(key, initial, (options) => {
    for (const config of configs) {
      (config.actions as unknown as Record<string, unknown>)[key] = {
        enabled: config.actions[key].enabled,
        options,
      };
    }
    save();
    done();
  });
}

/** Follow-ups for several selected sessions at once: switches apply to every one of them. */
export function openFollowupsFor(targets: { pane: Pane; session: Session }[]) {
  const configs = new Map<string, SessionFollowups>();
  for (const t of targets) configs.set(t.pane.key, normalize(t.session.followups));
  const list = h("div", { class: "server-list" });
  const saveAll = () => {
    for (const t of targets) {
      const config = configs.get(t.pane.key);
      if (config) conn.send({ t: "followup_session_save", pane: t.pane.key, config });
    }
  };
  const draw = () => {
    const defs = defaults();
    const values = targets.map((t) => configs.get(t.pane.key)!);
    const count = (on: (c: SessionFollowups) => boolean) => values.filter(on).length;
    const reviewerOn = (id: string) => count((c) => c.reviewers[id]?.enabled ?? false);
    const actionOn = (key: ActionKey) => count((c) => c.actions[key].enabled);
    const filesOn = count((c) => c.files_changed);
    const canRun = values.every((c) => c.project_dir.trim().length > 0);
    list.replaceChildren(
      h(
        "p",
        { class: "hint" },
        `${targets.length} sessions: every switch and cog applies to all of them, replacing their own choices.`,
      ),
      h(
        "div",
        { class: "switch-list" },
        h(
          "label",
          null,
          "Project folder (all selected)",
          h("input", {
            type: "text",
            value: values[0]?.project_dir ?? "",
            placeholder: "~/gitcm/… or /absolute/path",
            autocapitalize: "off",
            autocorrect: "off",
            spellcheck: "false",
            onchange: (e: Event) => {
              const dir = (e.target as HTMLInputElement).value.trim();
              for (const c of values) {
                c.project_dir = dir;
                if (!dir) {
                  for (const r of Object.values(c.reviewers)) r.enabled = false;
                  for (const key of ACTION_KEYS) c.actions[key].enabled = false;
                }
              }
              saveAll();
              draw();
            },
          }),
        ),
        h(
          "p",
          { class: "hint" },
          "Required: reviewers and actions run here. Empty blocks them.",
        ),
        switchRow(
          "Only when files changed",
          `${filesOn} of ${targets.length} on`,
          filesOn === targets.length,
          false,
          (on) => {
            for (const c of values) c.files_changed = on;
            saveAll();
            draw();
          },
        ),
      ),
      h("h3", { class: "sheet-sub" }, "Reviewers"),
      ...defs.reviewers.map((r) => {
        const on = reviewerOn(r.id);
        return h(
          "div",
          { class: "switch-gear" },
          switchRow(r.name, `${on} of ${targets.length} on`, on === targets.length, !canRun, (enabled) => {
            for (const c of values) {
              const over = c.reviewers[r.id] ?? { enabled: false, agent: null, model: null, prompt: null };
              c.reviewers[r.id] = { ...over, enabled };
            }
            saveAll();
            draw();
          }),
          h(
            "button",
            {
              class: "icon gear-btn",
              title: `${r.name} settings for all selected sessions`,
              "aria-label": `${r.name} settings for all selected sessions`,
              onclick: () => editBulkReviewer(r, values, saveAll, draw),
            },
            gearIcon(),
          ),
        );
      }),
      h("h3", { class: "sheet-sub" }, "Actions after successful reviews"),
      ...ACTION_KEYS.map((key) => {
        const on = actionOn(key);
        return h(
          "div",
          { class: "switch-gear" },
          switchRow(
            ACTION_LABEL[key],
            `${on} of ${targets.length} on`,
            on === targets.length,
            !canRun,
            (enabled) => {
              for (const c of values) {
                (c.actions as unknown as Record<string, { enabled: boolean; options: unknown }>)[key] = {
                  ...c.actions[key],
                  enabled,
                };
              }
              saveAll();
              draw();
            },
          ),
          h(
            "button",
            {
              class: "icon gear-btn",
              title: `${ACTION_LABEL[key]} settings for all selected sessions`,
              "aria-label": `${ACTION_LABEL[key]} settings for all selected sessions`,
              onclick: () => editBulkAction(key, defs, values, saveAll, draw),
            },
            gearIcon(),
          ),
        );
      }),
    );
  };
  draw();
  openSheet(
    h("h2", null, `Follow-ups · ${targets.length} sessions`),
    list,
  );
}

function runAgentResult(r: FollowupReviewerView): HTMLElement {
  return h(
    "div",
    { class: "run-reviewer" },
    h(
      "div",
      { class: "run-reviewer-head" },
      h("span", { class: "row-title" }, r.name),
      h(
        "span",
        {
          class: `state ${
            r.state === "idle"
              ? "idle"
              : r.state === "failed" || r.state === "ended"
                ? "alert"
                : "working"
          }`,
        },
        r.state,
      ),
    ),
    h("div", { class: "hint" }, r.agent),
    r.error ? h("p", { class: "hint" }, r.error) : null,
    r.reply ? renderSharedMarkdown(r.reply) : null,
    r.pane ? h("a", { class: "button", href: `#/chat/${r.pane}` }, "Open chat") : null,
  );
}

/** A run's page: each reviewer's and remediation agent's outcome, then the other actions. */
export function followupsView(root: HTMLElement, id: string): () => void {
  const header = h(
    "header",
    null,
    h("button", { class: "icon back", title: "Back", onclick: () => (location.hash = "#/") }, "‹"),
    h("div", { class: "titles" }, h("div", { class: "title" }, "Follow-up run")),
  );
  const body = h("div", { class: "page" });
  root.append(header, body);
  const render = () => {
    const run = (currentTree()?.followups ?? []).find((r) => r.id === id);
    if (!run) {
      body.replaceChildren(h("p", { class: "hint" }, "This run is no longer known."));
      return;
    }
    body.replaceChildren(
      h(
        "section",
        { class: "card" },
        h("h3", null, "Follow-up"),
        h("p", { class: "hint" }, `${run.parent_name} · ${new Date(run.created * 1000).toLocaleString()}`),
      ),
      h(
        "section",
        { class: "card" },
        h("h3", null, "Reviewers"),
        ...(run.reviewers.length
          ? run.reviewers.map(runAgentResult)
          : [h("p", { class: "hint" }, "No reviewers; this run only performs actions.")]),
      ),
      ...(run.ai
        ? [h("section", { class: "card" }, h("h3", null, "AI remediation"), runAgentResult(run.ai))]
        : []),
      ...(run.actions.length
        ? [
            h(
              "section",
              { class: "card" },
              h("h3", null, "After the reviews"),
              ...run.actions.map((a) =>
                h(
                  "div",
                  { class: "run-action" },
                  h("span", { class: a.ok ? "ok" : "bad" }, a.ok ? "✓" : "✕"),
                  h("span", null, ` ${a.action}: ${a.detail}`),
                ),
              ),
            ),
          ]
        : []),
    );
  };
  render();
  const off = conn.on((m: ServerMsg) => {
    if (m.t === "tree") render();
  });
  return off;
}
