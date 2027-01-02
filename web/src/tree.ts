// The main page: every agent session in the user's tmux, sorted (by name, latest change, or
// creation) or grouped (by what it needs from the user, or by label), pinned sessions first. The
// first agent pane is primary; every other pane nests beneath it with its own subagents and
// asides. The label chips and drawer filter sessions, archived sessions fold at the end, and the
// + button starts agents from a form or a saved template.

import { conn } from "./conn";
import { dialogView, openDialog, unlockDialog, updateDialogQuestion } from "./dialog";
import { clearable, copyText, h, onLongPress, shortPath, toast } from "./dom";
import { asideIcon, crossIcon, followupsIcon, freeIcon, gitDirtyIcon, pencilIcon, pinIcon, plusIcon, tagIcon } from "./icons";
import { chooseLabel, chosenLabel, editLabel, instructionsOf, labelName, openDrawer, pickLabels, sessionName, UNLABELLED } from "./labels";
import { modelLabel } from "./modelsearch";
import { modelSelect } from "./modelselect";
import { pathCompletion } from "./pathcomplete";
import { notifyBell } from "./notifications";
import { onRowSettled, rowBusy, swipeRow } from "./rowgestures";
import { connectionDot } from "./statusdot";
import { followupMarks, openFollowups, openFollowupsFor } from "./followups";
import { openRecovery } from "./recovery";
import { automationBanner, openIdle, refreshAutomation, usageStateTag } from "./idle";
import { showAbout } from "./settings";
import { askText, confirmSheet, menuSheet, openSheet } from "./sheet";
import { renameSessionView } from "./chatview";
import {
  pruneSessionFollowups,
  renameSessionFollowups,
  syncSessionFollowups,
} from "./sessionstate";
import {
  endsWholeSession,
  endTargetsForSession,
  freeableShell,
  movableScreen,
  nestShellTarget,
  sessionPanes,
  startReqFromPane,
} from "./sessionpanes";
import { taskEnd, taskMark, taskNews, taskStopButton } from "./tasks";
import { matchesQuery } from "./textsearch";
import type { Agent, AgentAlert, AsideRef, CreateReq, Dialog, OutsideAgent, Pane, PastSession, ProcessInfo, ServerMsg, Session, Subprocess, Task, Template, Tree } from "./types";

/** Monotonic request IDs for `past_sessions` across `treeView` mounts so navigating away and
 * back cannot collide with an earlier in-flight reply. */
let nextPastRequest = 0;

const OPEN_KEY = "mobimux.openGroups";
/** Set once the user has swiped a row or put the tip away. */
const TIP_KEY = "mobimux.tipRows";
/** The agents the user started last, newest first, offered when nothing runs. */
const RECENT_KEY = "mobimux.recentStarts";
/** How this device sorts the agents. */
const SORT_KEY = "mobimux.sort";
/** The program and folder this device started last, filled in first in the start sheet. */
const LAST_START_KEY = "mobimux.lastStart";
/** The model of the last session this device created for each agent; empty means the agent's own. */
const MODELS_KEY = "mobimux.models";

/** The group of agents outside tmux, collapsed until opened. */
const OUTSIDE_GROUP = "outside";
/** The group of panes that run no agent, collapsed until opened. */
const OTHERS_GROUP = "others";
/** The fold of archived sessions. */
const ARCHIVED_GROUP = "archived";
/** Context this full shows amber, and this full red and "nearly full", as in a chat's meter. */
const CTX_WARN = 50;
const CTX_BAD = 80;

/** The home page's groups, in order: what needs the user first. */
type Group = "asking" | "unread" | "working" | "idle";
const GROUPS: { id: Group; name: string }[] = [
  { id: "asking", name: "Needs you" },
  { id: "unread", name: "Finished, unread" },
  { id: "working", name: "Working" },
  { id: "idle", name: "Idle" },
];

type Sort = "name" | "recent" | "created" | "status" | "label";
const SORTS: { id: Sort; name: string }[] = [
  { id: "name", name: "Name" },
  { id: "recent", name: "Recent change" },
  { id: "created", name: "Created" },
  { id: "status", name: "What needs you" },
  { id: "label", name: "Label" },
];
/** By name, the default: rows stay where they are as agents change state. */
function sortChoice(): Sort {
  const s = localStorage.getItem(SORT_KEY);
  return SORTS.find((x) => x.id === s)?.id ?? "name";
}
const byName = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" }).compare;

let latest: Tree | null = null;
let home = "";
/** Prompts answered from the home page, by pane and signature: 0 while shown, otherwise when the
 * dialog went missing, so a brief redraw does not offer the answer again. */
const answered = new Map<string, number>();
const ANSWERED_REDRAW_MS = 3000;
const answeredKey = (pane: string, sig: string) => `${pane}\n${sig}`;
/** A rename asked for here, until a tree shows it done: then this device's settings for the
 * session move to its new key. */
let renaming: { pane: string; from: string; name: string } | null = null;

/** Remembers the tree for views that need it before their own data arrives. */
export function watchTree(onTree: (t: Tree) => void) {
  conn.on((m: ServerMsg) => {
    if (m.t === "tree") {
      latest = m;
      home = m.home;
      const renamed = renaming && sessionOf(renaming.pane);
      if (renaming && renamed?.name === renaming.name) {
        renameSessionView(renaming.from, renamed.key);
        renameSessionFollowups(renaming.from, renamed.key);
        renaming = null;
      }
      const keys = new Set<string>();
      const trackAnswered = answered.size > 0;
      const livePanes = trackAnswered ? new Set<string>() : null;
      const liveDialogs = trackAnswered ? new Map<string, string>() : null;
      for (const server of m.servers) {
        for (const session of server.sessions) {
          syncSessionFollowups(session.key, session.followups);
          keys.add(session.key);
          if (livePanes && liveDialogs) {
            for (const window of session.windows) {
              for (const p of window.panes) {
                livePanes.add(p.key);
                if (p.agent?.dialog) liveDialogs.set(p.key, p.agent.dialog.sig);
              }
            }
          }
        }
      }
      if (livePanes && liveDialogs) {
        const now = Date.now();
        for (const [key, missingSince] of answered) {
          const sep = key.indexOf("\n");
          const paneKey = key.slice(0, sep);
          const sig = key.slice(sep + 1);
          if (missingSince !== 0 && now - missingSince >= ANSWERED_REDRAW_MS) answered.delete(key);
          else if (liveDialogs.get(paneKey) === sig) answered.set(key, 0);
          else if (!livePanes.has(paneKey) || liveDialogs.has(paneKey)) answered.delete(key);
          else if (missingSince === 0) answered.set(key, now);
        }
      }
      pruneSessionFollowups(keys);
      onTree(m);
    }
    if (m.t === "error" && m.pane && m.sig) answered.delete(answeredKey(m.pane, m.sig));
  });
}

export function currentTree(): Tree | null {
  return latest;
}

/** The session holding a pane, from the latest tree. */
export function sessionOf(paneKey: string): Session | null {
  for (const server of latest?.servers ?? []) {
    for (const session of server.sessions) {
      if (session.windows.some((w) => w.panes.some((p) => p.key === paneKey))) return session;
    }
  }
  return null;
}

/** An agent's icon, with its name as the text that stands for it. */
export function agentIcon(kind: string): HTMLElement {
  return h("img", { class: "agent-icon", src: `/agent-icon/${encodeURIComponent(kind)}.svg`, alt: kind, title: kind });
}

/** Renames a session, moving this device's own view settings when the tree shows it done. */
export function renameSessionTo(paneKey: string, current: string, name: string) {
  const trimmed = name.trim();
  if (!trimmed || trimmed === current) return;
  const from = sessionOf(paneKey)?.key;
  if (from) renaming = { pane: paneKey, from, name: trimmed };
  conn.send({ t: "rename", pane: paneKey, name: trimmed });
}

/** Asks for a session's new name. */
export function renameSession(paneKey: string, current: string) {
  askText("Rename session", "tmux session name", current, (name) => renameSessionTo(paneKey, current, name));
}

function openGroups(): Set<string> {
  try {
    return new Set(JSON.parse(localStorage.getItem(OPEN_KEY) ?? "[]") as string[]);
  } catch {
    return new Set();
  }
}

function toggleGroup(id: string) {
  const s = openGroups();
  if (s.has(id)) s.delete(id);
  else s.add(id);
  localStorage.setItem(OPEN_KEY, JSON.stringify([...s]));
}

interface Start {
  agent: string;
  dir: string;
}

/** What this device started last (an agent or a shell, and where), or null. */
function lastStart(): Start | null {
  try {
    const s = JSON.parse(localStorage.getItem(LAST_START_KEY) ?? "null") as Start | null;
    return s && typeof s.agent === "string" && typeof s.dir === "string" ? { agent: s.agent, dir: s.dir } : null;
  } catch {
    return null;
  }
}

function recentStarts(): Start[] {
  try {
    return JSON.parse(localStorage.getItem(RECENT_KEY) ?? "[]") as Start[];
  } catch {
    return [];
  }
}

/** The models this device last chose, by agent; empty means the agent's own. */
function modelsChosen(): Record<string, string> {
  try {
    const m = JSON.parse(localStorage.getItem(MODELS_KEY) ?? "{}") as Record<string, unknown>;
    return Object.fromEntries(Object.entries(m).filter((e): e is [string, string] => typeof e[1] === "string"));
  } catch {
    return {};
  }
}

/** The model this device last created `agent` with; empty for the agent's own. */
function modelFor(agent: string): string {
  return modelsChosen()[agent] ?? "";
}

/** Remembers the model of a session this device created with `agent` (not a shell). */
export function rememberModel(agent: string, model: string) {
  if (agent === "shell") return;
  localStorage.setItem(MODELS_KEY, JSON.stringify({ ...modelsChosen(), [agent]: model }));
}

/** What to start: a template without its name. */
type StartReq = Omit<Template, "name">;

/** Starts an agent (or a shell) in a folder, and remembers where for the empty home page. When
 * `inPane` is set with `agent === "shell"`, adds a new shell window inside that pane's session. */
function start(s: StartReq, inPane?: string) {
  if (!inPane) {
    localStorage.setItem(LAST_START_KEY, JSON.stringify({ agent: s.agent, dir: s.dir }));
  }
  if (s.agent !== "shell") {
    const recent = [{ agent: s.agent, dir: s.dir }, ...recentStarts().filter((r) => r.agent !== s.agent || r.dir !== s.dir)].slice(0, 3);
    localStorage.setItem(RECENT_KEY, JSON.stringify(recent));
  }
  const create: CreateReq = {
    agent: s.agent,
    dir: s.dir,
    name: s.session,
    labels: s.labels,
    prompt: s.prompt,
    model: s.model ?? "",
    ...(inPane ? { in_pane: inPane } : {}),
  };
  conn.send({ t: "create", ...create });
}

/** A start refused because its folder `dir` does not exist: asks whether to create it, and if so
 * sends the same start again with the server told to create the folder first. */
export function offerFolder(dir: string, create: CreateReq) {
  const what = create.agent === "shell" ? "a shell" : create.agent;
  confirmSheet(
    "Create the folder?",
    `${shortPath(dir, latest?.home ?? "", 60)} does not exist. Create it and start ${what} there?`,
    "Create folder",
    () => conn.send({ t: "create", ...create, make_dir: true }),
    false,
  );
}

/** Starts an agent in a folder, with nothing else. */
const startIn = (agent: string, dir: string) => start({ agent, dir, session: "", labels: [], prompt: "", model: modelFor(agent) });

/** Options for reusing the shared Start-session sheet outside the home tree. */
export interface StartSessionOptions {
  /** Hide the plain shell option and shell templates (for views that attach to agent sessions). */
  agentOnly?: boolean;
  /** Runs right before sending `create` (from the form or a template), e.g. to attach the created pane to the Jarvis overlay. */
  onStart?: () => void;
}

/** A template's one-tap start: its name, agent, folder and labels. A hold offers to edit or
 * delete it. */
function templateButton(tp: Template, go: () => void, options?: StartSessionOptions): HTMLElement {
  const btn = h(
    "button",
    { class: "welcome-start", type: "button", onclick: go },
    agentIcon(tp.agent),
    h(
      "span",
      { class: "welcome-start-text" },
      h("span", { class: "welcome-agent" }, tp.name),
      h("span", { class: "welcome-dir" }, [shortPath(tp.dir, latest?.home ?? ""), ...tp.labels, tp.model].filter(Boolean).join(" · ")),
    ),
    h("span", { class: "welcome-go", "aria-hidden": "true" }, "›"),
  );
  onLongPress(btn, () => templateMenu(tp, options));
  return btn;
}

function templateMenu(tp: Template, options?: StartSessionOptions) {
  menuSheet(`Template: ${tp.name}`, [
    {
      label: "Start",
      run: () => {
        options?.onStart?.();
        start(tp);
      },
    },
    { label: "Edit template", run: () => openNew(tp, undefined, undefined, undefined, options) },
    {
      label: "Delete template",
      danger: true,
      run: () =>
        confirmSheet(
          `Delete the template "${tp.name}"?`,
          "Sessions started from it keep running.",
          "Delete template",
          () => conn.send({ t: "template_delete", name: tp.name }),
        ),
    },
  ]);
}

/** The start sheet: the templates to start with one tap, then a form for the session name,
 * agent, model, folder, labels and first prompt, which can be saved as a template. The form is
 * filled in from `template` (to change it), else from `fill` (a row's New), else with what this
 * device started last. When `nestIn` is set and the chosen kind is a shell, the shell opens as a new
 * window nested inside that session instead of a top-level session. */
function openNew(
  template?: Template,
  fill?: StartReq,
  fillPane?: string,
  nestIn?: { pane: string; session: string },
  options?: StartSessionOptions,
) {
  const t = latest;
  if (!t) return;
  if (options?.agentOnly && !t.agents.length) {
    toast("No agents available on this server", "error");
    return;
  }
  const from: StartReq | undefined = template ?? fill;
  const agentSel = h(
    "select",
    null,
    ...t.agents.map((a) => h("option", { value: a }, a)),
    options?.agentOnly ? null : h("option", { value: "shell" }, "shell"),
  );
  // A template's agent and folder, else those this device started last.
  const last = lastStart();
  const pick = from?.agent ?? last?.agent;
  if (pick && [...agentSel.options].some((o) => o.value === pick)) agentSel.value = pick;
  const dir = h("input", {
    type: "text",
    placeholder: "~/path/to/project",
    value: from?.dir ?? last?.dir ?? t.folders.at(-1) ?? "",
    autocapitalize: "off",
    autocorrect: "off",
    spellcheck: "false",
  });
  // Completes the folder from the server's home folder, the folders of running agents first.
  const bare = (f: string) => f.replace(/\/+$/, "");
  const folderCompletion = pathCompletion(
    dir,
    {
      folder: {
        known: (typed) =>
          t.folders
            .map((f) => (typed.startsWith("~") && (f === t.home || f.startsWith(`${t.home}/`)) ? `~${f.slice(t.home.length)}` : f))
            .filter((f) => f.toLowerCase().startsWith(typed.toLowerCase()) && bare(f) !== bare(typed))
            .map((f) => `${bare(f)}/`),
      },
    },
    () => refreshFolderModels(),
  );
  const name = h("input", { type: "text", placeholder: "optional", value: from?.session ?? "", autocapitalize: "off", autocorrect: "off", spellcheck: "false" });
  const nameRow = h("label", null, "Session name", clearable(name));
  // Labels: a template's, else the label the home page shows.
  const shownLabel = chosenLabel(t.labels);
  const picked = new Set(from ? from.labels : shownLabel !== null && shownLabel !== UNLABELLED ? [shownLabel] : []);
  const newLabel = h("input", { type: "text", placeholder: "New label", autocapitalize: "off", spellcheck: "false", oninput: () => showInstructions() });
  const labelChips = h("div", { class: "start-labels" });
  const labelField = h("div", { class: "start-label-field" }, h("span", null, "Labels"), labelChips, clearable(newLabel));
  const instructionsNote = h("p", { class: "hint" });
  const nestNote = h("p", { class: "hint", hidden: true });
  const prompt = h("textarea", { rows: 3, maxlength: 4000, placeholder: "optional: what the agent is asked first" }, from?.prompt ?? "");
  const promptCompletion = pathCompletion(prompt, { rooted: true }, () => {});
  const promptRow = h("label", null, "First prompt", clearable(prompt));
  promptRow.append(promptCompletion.box);
  const heading = h("h2", null, template ? `Template: ${template.name}` : "Start an agent");
  const labels = () => [...picked, ...(newLabel.value.trim() ? [newLabel.value.trim()] : [])];
  const isShell = () => agentSel.value === "shell";
  const nestingShell = () => Boolean(nestIn && isShell());
  // The model depends on the agent: each harness offers its own, and the last one chosen for it.
  let modelTouched = false;
  const models = modelSelect(() => (modelTouched = true));
  const modelRow = h("label", null, "Model", models.el);
  let modelReq = 0;
  let modelWanted = "";
  let modelsReady = false;
  let modelDir = "";
  let saveBtn: HTMLButtonElement | null = null;
  function showInstructions() {
    const shell = isShell();
    const nesting = nestingShell();
    const told = shell ? "" : instructionsOf(labels());
    instructionsNote.hidden = !told;
    instructionsNote.textContent = told ? `The agent is also given its labels' instructions: ${told}` : "";
    nestNote.hidden = !nesting;
    nestNote.textContent = nesting && nestIn ? `Starts as a new window nested under ${nestIn.session}.` : "";
    heading.textContent = template ? `Template: ${template.name}` : nesting ? "Start a shell" : "Start an agent";
    nameRow.hidden = nesting;
    labelField.hidden = nesting;
    if (saveBtn) saveBtn.hidden = nesting;
    promptRow.hidden = shell;
    modelRow.hidden = shell;
  }
  /** Asks the server for the agent's models in the destination folder: at opening with the
   * template's/row's model (or the one this device last chose), on a change of agent with the
   * one last chosen for it, and on a folder change keeping the current choice. */
  function loadModels(mode: "first" | "agent" | "folder") {
    const shell = isShell();
    const folder = dir.value.trim();
    const req = ++modelReq;
    modelsReady = false;
    if (mode !== "folder") {
      modelTouched = false;
      modelWanted = mode === "first" && from ? (from.model ?? "") : modelFor(agentSel.value);
    } else {
      modelWanted = modelTouched ? models.value() : modelWanted;
    }
    modelDir = folder;
    modelRow.hidden = shell;
    if (shell) {
      models.setModels([], "", { resetSearch: true });
      models.setDisabled(true);
      return;
    }
    models.setModels([], modelWanted, { defaultLabel: "Default (loading…)", resetSearch: mode !== "folder" });
    models.setDisabled(true);
    conn.send({
      t: "models",
      agent: agentSel.value,
      req,
      ...(folder ? { dir: folder } : {}),
      ...(mode === "first" && fillPane ? { pane: fillPane } : {}),
      ...(modelWanted ? { model: modelWanted } : {}),
    });
  }
  function refreshFolderModels() {
    if (isShell()) return;
    if (dir.value.trim() === modelDir) return;
    loadModels("folder");
  }
  dir.addEventListener("change", refreshFolderModels);
  const offModels = conn.on((m: ServerMsg) => {
    if (m.t !== "models" || m.req !== modelReq || m.agent !== agentSel.value) return;
    const wanted = modelTouched ? models.value() : modelWanted;
    models.setModels(m.models, wanted);
    models.setDisabled(false);
    modelsReady = true;
  });
  function drawLabels() {
    const choices = [...new Set([...t!.labels, ...picked])];
    labelChips.replaceChildren(
      ...choices.map((l) =>
        h(
          "button",
          {
            type: "button",
            class: `label-chip${picked.has(l) ? " on" : ""}`,
            "aria-pressed": `${picked.has(l)}`,
            onclick: () => {
              if (!picked.delete(l)) picked.add(l);
              drawLabels();
            },
          },
          labelName(l),
        ),
      ),
    );
    showInstructions();
  }
  agentSel.addEventListener("change", () => {
    showInstructions();
    loadModels("agent");
  });
  drawLabels();
  loadModels("first");
  const req = (): StartReq => ({
    agent: agentSel.value,
    dir: dir.value.trim(),
    session: name.value.trim(),
    labels: labels(),
    prompt: isShell() ? "" : prompt.value.trim(),
    model: isShell() ? "" : modelsReady ? models.value() : modelWanted,
  });
  const runStart = (s: StartReq, inPane?: string) => {
    options?.onStart?.();
    start(s, inPane);
  };
  const saveTemplate = () => {
    const r = req();
    leave().then(() =>
      askText(
        "Save as template",
        "Template name",
        template?.name ?? "",
        (n) => {
          conn.send({ t: "template_save", template: { name: n, ...r } });
          // Saved under a new name, it replaces the template it was edited from.
          if (template && template.name !== n) conn.send({ t: "template_delete", name: template.name });
          toast(`Saved the template ${n}`);
        },
      ),
    );
  };
  const templates = from
    ? []
    : options?.agentOnly
      ? t.settings.templates.filter((tp) => tp.agent !== "shell")
      : t.settings.templates;
  /** Closes the sheet, ending the folder's completion with it. */
  const leave = () => {
    folderCompletion.stop();
    offModels();
    return close();
  };
  saveBtn = h(
    "button",
    { type: "button", hidden: nestingShell(), onclick: saveTemplate },
    template ? "Save template" : "Save as template",
  ) as HTMLButtonElement;
  const close = openSheet(
    templates.length ? h("h2", null, "Start a template") : null,
    templates.length ? h("div", { class: "start-templates" }, ...templates.map((tp) => templateButton(tp, () => leave().then(() => runStart(tp)), options))) : null,
    templates.length ? h("p", { class: "hint" }, "Hold a template to edit or delete it.") : null,
    h(
      "form",
      {
        class: "sheet-form",
        onsubmit: (e: Event) => {
          e.preventDefault();
          const r = req();
          const target = nestingShell() ? nestIn!.pane : undefined;
          leave().then(() => runStart(r, target));
        },
      },
      heading,
      nameRow,
      h("label", null, "Agent", agentSel),
      modelRow,
      h("label", null, "Folder", clearable(dir)),
      folderCompletion.box,
      nestNote,
      labelField,
      instructionsNote,
      promptRow,
      h(
        "div",
        { class: "sheet-actions" },
        h("button", { type: "button", onclick: () => leave() }, "Cancel"),
        saveBtn,
        h("button", { type: "submit", class: "primary" }, "Start"),
      ),
    ),
  );
  // Closed by back or the backdrop too: stop listening for the agent's models and paths.
  close.done.then(() => {
    offModels();
    promptCompletion.stop();
  });
}

/** Opens the shared Start-session sheet (templates + name/agent/model/folder/labels/prompt). */
export function openStartSessionSheet(options?: StartSessionOptions) {
  openNew(undefined, undefined, undefined, undefined, options);
}

/** The command that attaches a terminal on the computer to the pane's session, at the pane; null
 * when the pane is gone. Names are quoted for the shell when they need it. */
function attachCommand(paneKey: string): string | null {
  const q = (s: string) => (/^[\w@%+=,./-]+$/.test(s) ? s : `'${s.replace(/'/g, `'\\''`)}'`);
  for (const server of latest?.servers ?? []) {
    for (const session of server.sessions) {
      for (const win of session.windows) {
        const pane = win.panes.find((p) => p.key === paneKey);
        if (!pane) continue;
        const socket = server.name === "default" ? "" : `-L ${q(server.name)} `;
        return `tmux ${socket}attach -t ${q(paneLabel(session, win.index, pane))}`;
      }
    }
  }
  return null;
}

/** Copies the command that continues a session in a terminal on the computer. */
export function continueOnComputer(paneKey: string) {
  const cmd = attachCommand(paneKey);
  if (cmd) copyText(cmd, `Copied: ${cmd}. Paste it in a terminal on the computer.`);
}

/** Whether a session shows under the chosen label. */
function shown(session: Session, label: string | null): boolean {
  if (session.aside || session.parent) return false;
  if (label === null) return true;
  if (label === UNLABELLED) return session.labels.length === 0;
  return session.labels.includes(label);
}

/** A pane's name on the home page: its session's, with the window and pane when it has several. */
function paneLabel(session: Session, win: number, pane: Pane): string {
  const panes = session.windows.reduce((n, w) => n + w.panes.length, 0);
  return panes === 1 ? session.name : `${session.name}:${win}.${pane.index}`;
}

/** An agent's row on the home page. */
interface Listed {
  pane: Pane & { agent: Agent };
  session: Session;
  server: string;
  name: string;
  group: Group;
  changed: number;
}

/** The agent sessions the home page lists, in its order, under the chosen label and sort. The
 * first agent pane represents the session; its other panes nest under it. Questions show whatever
 * the label; an aside shows only when it asks (it is otherwise under its conversation). */
function listed(t: Tree, label: string | null, sort: Sort): Listed[] {
  const out: Listed[] = [];
  const rank = (g: Group) => GROUPS.findIndex((x) => x.id === g);
  for (const server of t.servers) {
    for (const session of server.sessions) {
      if (session.archived || session.parent) continue;
      const layout = sessionPanes(session);
      const primary = layout.primary;
      const agent = primary?.pane.agent;
      if (!primary || !agent) continue;
      const agents = layout.all.flatMap(({ pane }) => (pane.agent ? [pane.agent] : []));
      const group = agents.reduce<Group>((best, a) => {
        const next = groupOf(a);
        return rank(next) < rank(best) ? next : best;
      }, "idle");
      const show = group === "asking" ? !session.aside || agents.some((a) => a.dialog) : shown(session, label);
      if (show) {
        out.push({
          pane: { ...primary.pane, agent },
          session,
          server: server.name,
          name: session.name,
          group,
          changed: Math.max(...agents.map((a) => a.since)),
        });
      }
    }
  }
  const recent = (a: Listed, b: Listed) => b.changed - a.changed;
  // Pinned sessions first: in the list, or within their group.
  const pin = (a: Listed, b: Listed) => Number(b.session.pinned) - Number(a.session.pinned);
  const order: Record<Sort, (a: Listed, b: Listed) => number> = {
    name: (a, b) => pin(a, b) || byName(a.name, b.name),
    // Grouped by label, each label's sessions by name.
    label: (a, b) => pin(a, b) || byName(a.name, b.name),
    recent: (a, b) => pin(a, b) || recent(a, b),
    created: (a, b) => pin(a, b) || b.session.created - a.session.created || byName(a.name, b.name),
    status: (a, b) => rank(a.group) - rank(b.group) || pin(a, b) || recent(a, b),
  };
  return out.sort(order[sort]);
}

function groupOf(a: Agent): Group {
  if (a.state === "asking") return "asking";
  if (a.state === "working") return "working";
  return a.unread ? "unread" : "idle";
}

/** A length of time: "45 s", "12 min", "3 h", "2 d". */
function span(secs: number): string {
  const s = Math.max(0, Math.floor(secs));
  if (s < 60) return `${s} s`;
  if (s < 3600) return `${Math.floor(s / 60)} min`;
  if (s < 86400) return `${Math.floor(s / 3600)} h`;
  return `${Math.floor(s / 86400)} d`;
}

/** A running time to the second: "12s", "1m 12s", "1h 3m". */
function clock(secs: number): string {
  const s = Math.max(0, Math.floor(secs));
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m ${s % 60}s`;
  return `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`;
}

/** How long ago, shortly: "just now", "12m ago", "5h ago", "2d ago", "3mo ago", "1y ago". */
function ago(secs: number): string {
  const s = Math.max(0, Math.floor(secs));
  if (s < 60) return "just now";
  if (s < 3600) return `${Math.floor(s / 60)}m ago`;
  if (s < 86400) return `${Math.floor(s / 3600)}h ago`;
  if (s < 30 * 86400) return `${Math.floor(s / 86400)}d ago`;
  if (s < 365 * 86400) return `${Math.floor(s / (30 * 86400))}mo ago`;
  return `${Math.floor(s / (365 * 86400))}y ago`;
}

/** When a session was created: its time if today, else its date (with the year if another),
 * and how long ago. */
function createdText(since: number, now: number): string {
  const at = new Date(since * 1000);
  const today = new Date(now * 1000);
  const when =
    at.toDateString() === today.toDateString()
      ? at.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })
      : at.toLocaleDateString([], { month: "short", day: "numeric", ...(at.getFullYear() === today.getFullYear() ? {} : { year: "numeric" }) });
  return `${when} (${ago(now - since)})`;
}

/** What a time on the page says, `since` seconds since the epoch by the server's clock. */
function timeText(kind: string, since: number): string {
  const s = conn.serverNow() - since;
  switch (kind) {
    case "created":
      return createdText(since, conn.serverNow());
    case "working":
      return `working · ${span(s)}`;
    case "finished":
      return s < 60 ? "finished just now" : `finished ${span(s)} ago`;
    case "idle":
      return `idle · ${span(s)}`;
    case "running":
      return `running · ${span(s)}`;
    case "stuck":
      return `stuck · ${span(s)}`;
    case "loop":
      return `loop · ${span(s)}`;
    default:
      return clock(s);
  }
}

/** An element whose text is a time that counts on while the page is open. */
function timed(tag: "span", cls: string, kind: string, since: number): HTMLElement {
  return h(tag, { class: cls, "data-kind": kind, "data-since": since }, timeText(kind, since));
}

export function treeView(root: HTMLElement): () => void {
  /** Expanded subprocess details, by pane and pid; refreshed only when the row is opened. */
  const processInfo = new Map<string, ProcessInfo | string>();
  const processInfoPending = new Set<string>();
  const processInfoKey = (pane: string, pid: number) => `${pane}:${pid}`;
  const processDetailsId = (pane: string, pid: number) => `${pane}:process:${pid}:details`;
  const requestProcessInfo = (pane: string, pid: number) => {
    if (!conn.online) return;
    const key = processInfoKey(pane, pid);
    if (processInfo.has(key) || processInfoPending.has(key)) return;
    processInfoPending.add(key);
    conn.send({ t: "process_info", pane, pid });
  };
  const connection = connectionDot();
  const dot = connection.el;
  const bell = notifyBell();
  const host = h("div", { class: "subtitle host" });
  const header = h(
    "header",
    null,
    h("button", { class: "icon", title: "Labels", onclick: () => openDrawer(() => render()) }, "☰"),
    h(
      "button",
      { class: "titles brand", title: "Addresses", onclick: () => showAbout() },
      h("div", { class: "title" }, h("img", { class: "brand-icon", src: "/mobimux.svg", alt: "" }), "mobimux"),
      host,
    ),
    bell.el,
    h("a", { class: "icon status-link", href: "#/status", title: "Connection status" }, dot),
    h("a", { class: "icon", href: "#/settings", title: "Settings" }, "⚙"),
  );
  const bar = h("nav", { class: "label-bar", "aria-label": "Labels", hidden: true });
  // Search and sort sit above the scrolling list, so typing does not rebuild the search field.
  const searchInput = h("input", {
    type: "search",
    placeholder: "Search",
    "aria-label": "Search sessions",
    autocapitalize: "off",
    spellcheck: "false",
  }) as HTMLInputElement;
  const sortBtn = h("button", { class: "sort-btn" });
  const controls = h("div", { class: "sort-line", hidden: true }, h("div", { class: "session-search" }, clearable(searchInput)), sortBtn);
  let sessionQuery = "";
  let pastRequest = 0;
  const PAST_PAGE = 80;
  interface PreparedPast {
    past: PastSession;
    label: string;
    subtitle: string | null;
    details: string;
    searchText: string;
    row?: HTMLElement;
  }
  let pastLoading = false;
  let pastAll = false;
  let pastLoadedAll: boolean | null = null;
  let pastOpen = false;
  let pastPrepared: PreparedPast[] = [];
  let pastLimit = PAST_PAGE;
  let lastPastKey = "";
  let lastPastRef: PreparedPast[] | null = null;
  let lastPastEl: HTMLElement | null = null;
  const preparePast = (sessions: PastSession[]): PreparedPast[] =>
    sessions.map((past) => {
      const label = pastDisplayName(past);
      const subtitle = past.session_name && past.title && past.title !== past.session_name ? past.title : null;
      const details = `${past.agent} · ${new Date(past.modified * 1000).toLocaleString()} · ${shortPath(past.cwd, home)}`;
      return { past, label, subtitle, details, searchText: `${label} ${subtitle ?? ""} ${details}` };
    });
  const requestPast = () => {
    pastOpen = true;
    pastLimit = PAST_PAGE;
    if (pastLoadedAll !== pastAll) pastPrepared = [];
    pastLoading = true;
    pastRequest = ++nextPastRequest;
    conn.send({ t: "past_sessions", all: pastAll, req: pastRequest });
    render();
  };
  const showSearchState = () => searchInput.classList.toggle("searching", sessionQuery.trim().length > 0);
  searchInput.addEventListener("input", () => {
    sessionQuery = searchInput.value;
    pastLimit = PAST_PAGE;
    showSearchState();
    render();
  });
  showSearchState();
  const body = h("div", { class: "tree" });
  // The start sheet, filled in with what this device started last.
  const fab = h("button", { class: "fab", title: "Start an agent", "aria-label": "Start an agent", onclick: () => openNew() }, "+");

  // Selection mode: a hold on a row selects it, then taps select more, for the selection bar's
  // actions. The phone's back gesture leaves it.
  /** The pane keys of the rows selected; null when not selecting. */
  let selected: Set<string> | null = null;
  const selCount = h("span", { class: "select-count", "aria-live": "polite" });
  /** A selection bar button: its icon over its name. */
  const selAct = (icon: SVGSVGElement, name: string, run: () => void, cls = "", confirm = "") => {
    const text = h("span", null, name);
    let armed = false;
    let timer = 0;
    const disarm = () => {
      armed = false;
      window.clearTimeout(timer);
      text.textContent = name;
      el.classList.remove("armed");
    };
    const el = h(
      "button",
      {
        class: `select-act${cls ? ` ${cls}` : ""}`,
        onclick: () => {
          if (confirm && !armed) {
            armed = true;
            text.textContent = confirm;
            el.classList.add("armed");
            timer = window.setTimeout(disarm, 3000);
            return;
          }
          disarm();
          run();
        },
      },
      icon,
      text,
    );
    return { el, text, disarm };
  };
  const pinAct = selAct(pinIcon(), "Pin", () => toggleSelected("pin"));
  const followUpAct = selAct(followupsIcon(), "Follow-up", () => followupsSelected());
  const endAct = selAct(crossIcon(), "End", () => endSelected(), "end", "Confirm");
  const selBar = h(
    "header",
    { class: "select-bar", hidden: true },
    h("button", { class: "icon", title: "Leave selection", "aria-label": "Leave selection", onclick: () => void endSelect() }, crossIcon()),
    selCount,
    selAct(tagIcon(), "Label", () => labelSelected()).el,
    pinAct.el,
    followUpAct.el,
    endAct.el,
    h("button", { class: "icon", title: "More", "aria-label": "More", onclick: () => selectMenu() }, "⋯"),
  );
  root.append(header, selBar, bar, controls, body, fab);
  /** A tree arrived while a finger was on a row: drawn once it lifts. */
  let waiting = false;
  /** One retained card per stable row slot and pane, so label changes never swap inputs. */
  const dialogCards = new Map<string, { paneKey: string; sig: string; done: boolean; el: HTMLElement }>();
  const seenDialogKeys = new Set<string>();
  const dialogCardKey = (slot: string, paneKey: string) => `${slot}\n${paneKey}`;
  let lastTreeShape = "";

  function treeShape(t: Tree): string {
    return JSON.stringify(t, (k, v) => (k === "dialog" && v && typeof v === "object" ? { ...v, question: "" } : v));
  }

  function updateOpenDialogQuestions(t: Tree): boolean {
    const live = new Map<string, Dialog | null>();
    for (const server of t.servers) {
      for (const session of server.sessions) {
        for (const window of session.windows) {
          for (const pane of window.panes) {
            if (pane.agent?.dialog) live.set(pane.key, openDialog(pane.key, pane.agent.dialog));
          }
        }
      }
    }
    for (const card of dialogCards.values()) {
      const d = live.get(card.paneKey) ?? null;
      const done = d ? answered.has(answeredKey(card.paneKey, d.sig)) : false;
      if (!d || card.sig !== d.sig || card.done !== done) return false;
      updateDialogQuestion(card.el, d);
    }
    return true;
  }

  /** The text a session's card shows for the search's three fields. */
  const cardText = (name: string, created: number, preview: string | null) =>
    `${name}\n${created ? createdText(created, conn.serverNow()) : ""}\n${preview ?? ""}`;
  const matchesCard = (name: string, created: number, preview: string | null) =>
    matchesQuery(cardText(name, created, preview), sessionQuery);

  function render() {
    const t = latest;
    if (!t) {
      dialogCards.clear();
      lastTreeShape = "";
      controls.hidden = true;
      body.replaceChildren(h("div", { class: "empty" }, "Connecting…"));
      return;
    }
    if (rowBusy()) {
      waiting = true;
      return;
    }
    waiting = false;
    seenDialogKeys.clear();
    let focusedDialog: { cardKey: string; start: number | null; end: number | null } | null = null;
    const active = document.activeElement;
    if (active instanceof HTMLInputElement) {
      for (const [cardKey, card] of dialogCards) {
        if (!card.el.contains(active)) continue;
        focusedDialog = { cardKey, start: active.selectionStart, end: active.selectionEnd };
        break;
      }
    }
    const keys = new Set<string>();
    const liveProcesses = new Set<string>();
    const label = chosenLabel(t.labels);
    const anySessions =
      t.servers.some((s) => s.sessions.some((session) => session.windows.some((w) => w.panes.length > 0))) ||
      t.outside.length > 0;
    host.textContent = label === null ? t.host : `${t.host} · ${label === UNLABELLED ? "no label" : label}`;
    renderBar(t, label);
    const open = openGroups();
    const servers = t.servers.filter((s) => s.sessions.some((x) => !x.aside && !x.parent));
    const manyServers = servers.length > 1;
    const matchesSession = (session: Session) =>
      sessionPanes(session).all.some(({ window, pane }) => matchesCard(paneLabel(session, window.index, pane), session.created, pane.agent?.preview ?? null));
    const others: HTMLElement[] = [];
    // Archived sessions' rows, and whether one of their agents needs the user.
    const archived: HTMLElement[] = [];
    let archivedAsking = 0;
    let agentsInTmux = 0;
    for (const server of t.servers) {
      for (const session of server.sessions) {
        const layout = sessionPanes(session);
        const sessionMatch = matchesSession(session);
        for (const { window, pane } of layout.all) {
          keys.add(pane.key);
          for (const process of pane.subprocesses ?? []) liveProcesses.add(processInfoKey(pane.key, process.pid));
          if (session.parent) continue;
          if (pane.agent && !session.aside) agentsInTmux++;
          if (!shown(session, label)) continue;
          const name = paneLabel(session, window.index, pane);
          const match = layout.primary ? sessionMatch : matchesCard(name, session.created, pane.agent?.preview ?? null);
          if (!match) continue;
          if (session.archived && pane.agent?.state === "asking") archivedAsking++;
          const where = manyServers ? server.name : null;
          if (layout.primary) {
            if (session.archived && pane.key === layout.primary.pane.key) {
              archived.push(agentRow(pane, pane.agent!, session.name, session, where, false, "archived"));
            }
          } else if (session.archived) {
            archived.push(otherRow(pane, name, session, where));
          } else {
            others.push(otherRow(pane, name, session, where));
          }
        }
      }
    }
    for (const key of processInfo.keys()) if (!liveProcesses.has(key)) processInfo.delete(key);
    for (const key of processInfoPending) if (!liveProcesses.has(key)) processInfoPending.delete(key);
    const sort = sortChoice();
    const agents = listed(t, label, sort).filter((l) => matchesSession(l.session));
    const outside = t.outside.filter((o) => matchesCard(o.name, 0, o.agent.preview));
    const row = (l: Listed, slot: string) =>
      l.session.aside && openDialog(l.pane.key, l.pane.agent.dialog)
        ? asideAsking(l.pane, l.pane.agent.dialog!, l.name, slot)
        : agentRow(l.pane, l.pane.agent, l.name, l.session, manyServers ? l.server : null, false, slot);
    body.replaceChildren();
    for (const o of t.outside) keys.add(o.key);
    const empty = !agentsInTmux && label === null && !t.outside.length;
    updateSort(sort, anySessions);
    const searching = sessionQuery.trim().length > 0;
    if (searching && !agents.length && !others.length && !archived.length && !outside.length) {
      body.append(h("div", { class: "empty" }, `No live sessions match “${sessionQuery.trim()}”.`));
      body.append(renderPast());
      dialogCards.clear();
      lastTreeShape = "";
      showSelection();
      return;
    }
    if (empty) body.append(welcome(t));
    if (!searching && (agents.length || others.length) && !empty && !localStorage.getItem(TIP_KEY)) body.append(rowTip(t.labels.length > 0));
    // One list (by name, latest change or creation); or a section per group, by what needs the
    // user or by label.
    const section = (cls: string, name: string, rows: Listed[], slot: string) =>
      h(
        "section",
        { class: `group ${cls}`, "aria-label": name },
        h("div", { class: "group-name" }, h("span", { class: "group-dot", "aria-hidden": "true" }), h("span", null, cls === "by-label" ? labelName(name) : name, ` · ${rows.length}`)),
        ...rows.map((r) => row(r, slot)),
      );
    if (sort === "status") {
      for (const g of GROUPS) {
        const rows = agents.filter((l) => l.group === g.id);
        if (rows.length) body.append(section(g.id, g.name, rows, `group:${g.id}`));
      }
    } else if (sort === "label") {
      // A session with several labels shows under each; a question also under its own label.
      for (const l of t.labels) {
        const rows = agents.filter((a) => a.session.labels.includes(l));
        if (rows.length) body.append(section("by-label", l, rows, `label:${l}`));
      }
      const none = agents.filter((a) => !a.session.labels.length);
      if (none.length) body.append(section("by-label none", "No label", none, "label:"));
    } else if (agents.length) body.append(h("section", { class: "group all", "aria-label": "Agents" }, ...agents.map((r) => row(r, "all"))));
    if (archived.length) {
      const archivedOpen = open.has(ARCHIVED_GROUP);
      body.append(
        h(
          "section",
          { class: "group archived" },
          h(
            "button",
            { class: "others-toggle", "aria-expanded": `${archivedOpen}`, onclick: () => (toggleGroup(ARCHIVED_GROUP), render()) },
            `${archivedOpen ? "▾" : "▸"} Archived · ${archived.length}`,
            archivedAsking ? h("span", { class: "state asking" }, `${archivedAsking} needs you`) : null,
          ),
          ...(archivedOpen ? archived : []),
        ),
      );
    }
    if (others.length) {
      const othersOpen = open.has(OTHERS_GROUP);
      body.append(
        h(
          "section",
          { class: "group others" },
          h(
            "button",
            { class: "others-toggle", "aria-expanded": `${othersOpen}`, onclick: () => (toggleGroup(OTHERS_GROUP), render()) },
            `${othersOpen ? "▾" : "▸"} ${others.length} other pane${others.length === 1 ? "" : "s"}`,
          ),
          ...(othersOpen ? others : []),
        ),
      );
    }
    // Agents another application runs, outside tmux: listed last, collapsed, and never labelled.
    if (label === null && outside.length) {
      const outsideOpen = open.has(OUTSIDE_GROUP);
      body.append(
        h(
          "section",
          { class: "group outside" },
          h(
            "button",
            { class: "others-toggle outside-toggle", "aria-expanded": `${outsideOpen}`, onclick: () => (toggleGroup(OUTSIDE_GROUP), render()) },
            `${outsideOpen ? "▾" : "▸"} Outside tmux (view only): ${outside.length}`,
          ),
          ...(outsideOpen ? outside.map(outsideRow) : []),
        ),
      );
    }
    if (t.recovery_offer) {
      body.append(
        h("div", { class: "recovery-banner", role: "status" },
          h("span", null, "No tmux panes are visible, but a recent session snapshot is available."),
          h("button", { onclick: openRecovery }, "Recover sessions…"),
          h("button", { title: "Dismiss recovery suggestion", onclick: () => conn.send({ t: "recovery_dismiss" }) }, "Dismiss"),
        ),
      );
    }
    body.append(renderPast());
    if (!body.childElementCount) body.append(h("div", { class: "empty" }, "No sessions with this label."));
    for (const [cardKey, card] of dialogCards) {
      if (!seenDialogKeys.has(cardKey) || !card.el.isConnected) dialogCards.delete(cardKey);
    }
    if (focusedDialog) {
      const card = dialogCards.get(focusedDialog.cardKey);
      const input = card?.el.querySelector<HTMLInputElement>(".dialog-input");
      if (input?.isConnected) {
        input.focus({ preventScroll: true });
        if (focusedDialog.start !== null && focusedDialog.end !== null) input.setSelectionRange(focusedDialog.start, focusedDialog.end);
      }
    }
    lastTreeShape = dialogCards.size > 0 ? treeShape(t) : "";
    // Rows whose panes have gone are no longer selected.
    if (selected) for (const k of selected) if (!keys.has(k)) selected.delete(k);
    showSelection();
  }

  /** Selects the row of `key`, or unselects it, entering selection mode if need be. */
  function select(key: string) {
    endAct.disarm();
    if (!selected) {
      selected = new Set();
      history.pushState({ select: true }, "");
    }
    if (!selected.delete(key)) selected.add(key);
    showSelection();
  }

  /** Leaves selection mode, taking its history entry back. Resolves once it is gone, so what
   * follows may open a sheet. */
  function endSelect(): Promise<void> {
    if (!selected) return Promise.resolve();
    selected = null;
    showSelection();
    if (!history.state?.select) return Promise.resolve();
    return new Promise((resolve) => {
      window.addEventListener("popstate", () => resolve(), { once: true });
      history.back();
    });
  }

  /** The back gesture took the selection's history entry: leave selection mode. A sheet's entry,
   * above it, leaves it be. */
  const onPop = () => {
    if (selected && !history.state?.select) {
      selected = null;
      showSelection();
    }
  };
  window.addEventListener("popstate", onPop);

  /** Shows the selection: the bar for the header, and which rows are selected. An empty one ends. */
  function showSelection() {
    if (selected && !selected.size) return void endSelect();
    const on = selected !== null;
    root.classList.toggle("selecting", on);
    header.hidden = on;
    selBar.hidden = !on;
    fab.hidden = on;
    if (!on) endAct.disarm();
    for (const w of body.querySelectorAll<HTMLElement>(".swipe[data-key]")) {
      const sel = !!selected?.has(w.dataset.key ?? "");
      w.classList.toggle("selected", sel);
      w.querySelector(".row")?.setAttribute("aria-selected", `${sel}`);
    }
    if (on) {
      const c = chosen();
      const endTargets = selectedEndTargets();
      selCount.textContent = String(c.length);
      selCount.setAttribute("aria-label", `${c.length} selected`);
      pinAct.text.textContent = c.every((x) => x.session.pinned) ? "Unpin" : "Pin";
      followUpAct.el.hidden = !c.every((x) => x.pane.caps?.followups !== false);
      endAct.el.hidden = !endTargets.length || !endTargets.every((x) => x.pane.caps?.close !== false);
      if (endAct.el.hidden) endAct.disarm();
    }
  }

  /** The sessions selected, each once, by one of its selected panes. */
  function chosen(): { pane: Pane; session: Session }[] {
    const out = new Map<Session, { pane: Pane; session: Session }>();
    for (const server of latest?.servers ?? []) {
      for (const session of server.sessions) {
        for (const pane of session.windows.flatMap((w) => w.panes)) {
          if (selected?.has(pane.key) && !out.has(session)) out.set(session, { pane, session });
        }
      }
    }
    return [...out.values()];
  }

  /** Panes to close when ending the selection: whole-session rows once, else each selected nested
   * or multi-pane shell row on its own. */
  function selectedEndTargets(): { pane: Pane; session: Session }[] {
    if (!selected?.size) return [];
    const out: { pane: Pane; session: Session }[] = [];
    for (const server of latest?.servers ?? []) {
      for (const session of server.sessions) {
        for (const pane of endTargetsForSession(session, selected)) out.push({ pane, session });
      }
    }
    return out;
  }

  function labelSelected() {
    endAct.disarm();
    const targets = chosen().map((c) => ({ pane: c.pane.key, session: c.session }));
    pickLabels(targets, latest?.labels ?? [], () => void endSelect());
  }

  function endSelected() {
    endSessions(selectedEndTargets(), () => void endSelect());
  }

  /** Pins or archives the selected sessions, or, when all already are, takes it away. */
  function toggleSelected(t: "pin" | "archive") {
    endAct.disarm();
    const c = chosen();
    const on = !c.every((x) => (t === "pin" ? x.session.pinned : x.session.archived));
    for (const x of c) conn.send({ t, pane: x.pane.key, on });
    void endSelect();
  }

  /** The agents of the rows selected, each with its session: what agent-wide actions act on. */
  function selectedAgents(): { pane: Pane & { agent: Agent }; session: Session }[] {
    const out: { pane: Pane & { agent: Agent }; session: Session }[] = [];
    for (const server of latest?.servers ?? []) {
      for (const session of server.sessions) {
        for (const pane of session.windows.flatMap((w) => w.panes)) {
          if (selected?.has(pane.key) && pane.agent) out.push({ pane: { ...pane, agent: pane.agent }, session });
        }
      }
    }
    return out;
  }

  /** "a", "a and b", "a, b and c". */
  const names = (l: string[]) => (l.length === 1 ? l[0] : `${l.slice(0, -1).join(", ")} and ${l[l.length - 1]}`);

  /** Reload harness for every selected agent that has a reload command, after one confirmation:
   * queued, as from a chat's session page. */
  function reloadSelected() {
    const all = selectedAgents();
    const can = all.filter((a) => a.pane.agent.reload);
    const skipped = all.filter((a) => !a.pane.agent.reload).map((a) => a.session.name);
    if (!can.length) return toast("None of the selected sessions runs an agent that can reload", "error");
    const commands = [...new Set(can.map((a) => a.pane.agent.reload!))].join(" or ");
    confirmSheet(
      can.length === 1 ? `Reload the harness of ${can[0].session.name}?` : `Reload the harness of ${can.length} agents?`,
      `${names(can.map((a) => a.session.name))}: each agent program reloads itself (${commands}), picking up changes to its settings, extensions and skills, and keeps its conversation. Each is queued: it goes once that agent finishes its turn and anything queued before it.` +
        (skipped.length ? ` ${names(skipped)} ${skipped.length === 1 ? "runs" : "run"} no agent that can reload, and ${skipped.length === 1 ? "is" : "are"} left as ${skipped.length === 1 ? "it is" : "they are"}.` : ""),
      "Reload harness",
      () => {
        if (!conn.online) return toast("Not connected: nothing was queued", "error");
        for (const a of can) conn.send({ t: "queue_add", pane: a.pane.key, text: a.pane.agent.reload! });
        toast(can.length === 1 ? `Reload queued for ${can[0].session.name}` : `Reload queued for ${can.length} agents`);
        void endSelect();
      },
    );
  }

  /** Sends one prompt or command, typed or taken from the saved prompts, to every selected agent:
   * queued for when each finishes its turn (at once for those idle), or now. */
  function promptSelected() {
    const targets = selectedAgents();
    if (!targets.length) return toast("None of the selected sessions runs an agent", "error");
    const text = h("textarea", { rows: 3, maxlength: 4000, placeholder: "A prompt or a command, like /compact", autocapitalize: "off" });
    // The agents have no one folder: only paths that name a place on their own complete.
    const completion = pathCompletion(text, { rooted: true }, () => {});
    const saved = latest?.settings.prompts ?? [];
    const go = (later: boolean) => {
      const t = text.value.trim();
      if (!t) return toast("Type a prompt or pick a saved one first", "error");
      if (later && !conn.online) return toast("Not connected: nothing was queued", "error");
      completion.stop();
      void close().then(() => {
        for (const a of targets) {
          if (later) conn.send({ t: "queue_add", pane: a.pane.key, text: t });
          else conn.prompt(a.pane.key, t);
        }
        toast(`${later ? "Queued for" : "Sent to"} ${targets.length === 1 ? targets[0].session.name : `${targets.length} agents`}`);
        void endSelect();
      });
    };
    const close = openSheet(
      h("h2", null, targets.length === 1 ? `Send to ${targets[0].session.name}` : `Send to ${targets.length} agents`),
      h("p", { class: "hint" }, names(targets.map((a) => a.session.name))),
      h("label", null, "Prompt or command", clearable(text)),
      completion.box,
      saved.length ? h("h3", { class: "sheet-sub" }, "Saved prompts") : null,
      saved.length
        ? h(
            "div",
            { class: "prompt-picks" },
            ...saved.map((p) =>
              h(
                "button",
                {
                  type: "button",
                  class: "label-chip",
                  onclick: (e: Event) => {
                    completion.hide();
                    text.value = p;
                    for (const b of (e.currentTarget as HTMLElement).parentElement!.children) b.classList.toggle("on", b === e.currentTarget);
                  },
                },
                p,
              ),
            ),
          )
        : null,
      h(
        "p",
        { class: "hint" },
        "When each finishes waits for each agent's turn to end (at once for one that is idle), after anything already queued. Send now reaches a working agent at its next step, which steers it.",
      ),
      h(
        "div",
        { class: "sheet-actions" },
        h("button", { type: "button", onclick: () => (completion.stop(), void close()) }, "Cancel"),
        h("button", { type: "button", onclick: () => go(false) }, "Send now"),
        h("button", { type: "button", class: "primary", onclick: () => go(true) }, "When each finishes"),
      ),
    );
  }

  /** Follow-ups for every selected agent session: the same reviewer/action switches for all of
   * them at once. */
  function followupsSelected() {
    endAct.disarm();
    const targets = chosen().flatMap(({ session }) => {
      if (session.reviewer) return [];
      const pane = session.windows
        .flatMap((w) => w.panes)
        .find((p) => p.agent && p.caps?.followups !== false);
      return pane ? [{ pane, session }] : [];
    });
    if (!targets.length) return toast("None of the selected sessions runs an agent", "error");
    openFollowupsFor(targets);
  }

  /** The selection bar's other actions: select every row shown, act on the selected agents, and
   * for one session, what its menu offers besides labels, pins, archiving and ending. */
  function selectMenu() {
    endAct.disarm();
    const c = chosen();
    const one = c.length === 1 ? c[0] : null;
    const agents = selectedAgents();
    menuSheet(one ? one.session.name : `${c.length} sessions`, [
      {
        label: "Select all shown",
        run: () => {
          for (const w of body.querySelectorAll<HTMLElement>(".swipe[data-key]")) selected?.add(w.dataset.key ?? "");
          showSelection();
        },
      },
      ...(c.every((x) => x.pane.caps?.archive !== false)
        ? [{
            label: c.every((x) => x.session.archived) ? "Unarchive" : "Archive",
            run: () => toggleSelected("archive"),
          }]
        : []),
      ...(agents.length
        ? [
            ...(c.every((x) => x.pane.caps?.prompt !== false)
              ? [{ label: "Send a prompt…", run: () => promptSelected() }]
              : []),
            ...(agents.some((a) => a.pane.agent.reload)
              ? [{ label: "Reload harness…", run: () => reloadSelected() }]
              : []),
          ]
        : []),
      ...(one
        ? [
            ...(one.pane.caps?.rename !== false
              ? [{ label: "Rename session", run: () => void endSelect().then(() => renameSession(one.pane.key, one.session.name)) }]
              : []),
            ...(one.pane.caps?.files !== false
              ? [{ label: "Copy folder path", run: () => copyText(one.pane.cwd, "Folder path copied") }]
              : []),
            ...(one.pane.caps?.terminal !== false
              ? [{ label: "Continue on the computer", run: () => continueOnComputer(one.pane.key) }]
              : []),
          ]
        : []),
    ]);
  }

  const pastDisplayName = (past: PastSession) =>
    past.session_name ?? past.title ?? past.last_prompt ?? past.session_id;

  /** Prompts before spawning a resumed tmux session for a stored conversation. */
  function confirmOpenPast(past: PastSession) {
    const label = pastDisplayName(past);
    confirmSheet(
      "Resume session?",
      `Start a new tmux session resuming “${label}” in ${shortPath(past.cwd, home)}?`,
      "Resume",
      () => conn.send({ t: "resume_session", agent: past.agent, transcript: past.transcript }),
      false,
    );
  }

  /** Prompts before permanently deleting a non-live transcript file from disk. */
  function confirmDeletePast(past: PastSession) {
    const label = pastDisplayName(past);
    confirmSheet(
      "Delete transcript?",
      `Permanently delete “${label}” (${past.agent}) from disk? This cannot be undone.`,
      "Delete",
      () => conn.send({ t: "delete_session", agent: past.agent, transcript: past.transcript }),
      true,
    );
  }

  function closePast() {
    pastOpen = false;
    pastLoading = false;
    pastLoadedAll = null;
    pastPrepared = [];
    pastLimit = PAST_PAGE;
    pastRequest = ++nextPastRequest;
    render();
  }

  /** Collapsible past sessions list; only filtered client-side once expanded and loaded. */
  function renderPast(): HTMLElement {
    const scope = pastAll ? "all" : "30d";
    const query = sessionQuery.trim();
    const renderKey = `${pastOpen ? 1 : 0}|${pastLoading ? 1 : 0}|${scope}|${pastLimit}|${pastOpen ? query : ""}`;
    if (lastPastEl && lastPastKey === renderKey && lastPastRef === pastPrepared) return lastPastEl;
    lastPastKey = renderKey;
    lastPastRef = pastPrepared;
    if (!pastOpen) {
      lastPastEl = h("button", {
        class: "recent-past-toggle",
        "aria-expanded": "false",
        onclick: requestPast,
      }, `▸ Past sessions (${scope})`);
      return lastPastEl;
    }
    const kids: (Node | string)[] = [];
    const all = h("button", {
      class: "past-all",
      title: "Load up to 2,048 stored sessions per agent on disk, including older ones (slower)",
      onclick: () => {
        pastAll = !pastAll;
        requestPast();
      },
    }, pastAll ? "Last 30d" : "Show all (slower)");
    const headTitle = h("button", {
      class: "past-toggle-head",
      "aria-expanded": "true",
      onclick: closePast,
    }, `▾ Past sessions (${scope})`);
    kids.push(h("div", { class: "past-head" }, headTitle, all));
    if (pastLoading) {
      kids.push(
        h(
          "p",
          { class: "hint past-loading", role: "status", "aria-live": "polite" },
          h("span", { class: "spinner past-spinner", "aria-hidden": "true" }),
          h("span", null, "Loading past sessions…"),
        ),
      );
    }
    const visible = query ? pastPrepared.filter((item) => matchesQuery(item.searchText, query)) : pastPrepared;
    const shown = visible.slice(0, pastLimit);
    if (shown.length) {
      kids.push(
        h(
          "div",
          { class: "past-list" },
          ...shown.map((item) => {
            if (item.row) return item.row;
            const { past, label, subtitle, details } = item;
            const btn = h(
              "button",
              { class: "row past-session", onclick: () => confirmOpenPast(past) },
              h(
                "span",
                { class: "past-session-main" },
                h("span", { class: "past-title" }, label),
                subtitle ? h("span", { class: "past-subtitle" }, subtitle) : null,
                h("span", { class: "hint" }, details),
              ),
              h("span", { class: "past-badge" }, "Past"),
            );
            item.row = swipeRow(`past:${past.transcript}`, btn, {
              name: label,
              actions: [{ label: "Delete", icon: crossIcon(), kind: "end", run: () => confirmDeletePast(past) }],
              rightActions: [{ label: "Resume", icon: freeIcon(), kind: "new", run: () => confirmOpenPast(past) }],
              hold: false,
              menu: () =>
                menuSheet(label, [
                  { label: "Resume", run: () => confirmOpenPast(past) },
                  { label: "Delete transcript", danger: true, run: () => confirmDeletePast(past) },
                ]),
              selecting: () => false,
              select: () => {},
              drop: () => {},
              swiped: () => {},
            });
            return item.row;
          }),
        ),
      );
    }
    if (visible.length > shown.length) {
      const remaining = visible.length - shown.length;
      kids.push(
        h(
          "button",
          {
            class: "recent-past-toggle",
            onclick: () => {
              pastLimit += PAST_PAGE;
              render();
            },
          },
          `Show more (${remaining} remaining)`,
        ),
      );
    }
    if (!pastLoading && !visible.length) {
      kids.push(
        h(
          "p",
          { class: "empty" },
          query && pastPrepared.length
            ? `No past sessions in ${scope} match “${query}”.`
            : pastAll
              ? "No past sessions found."
              : "No past sessions in the last 30 days.",
        ),
      );
    }
    if (shown.length > 4) {
      kids.push(h("button", { class: "recent-past-toggle", onclick: closePast }, `Hide past sessions (${scope})`));
    }
    lastPastEl = h("section", { class: "past-results", "aria-label": "Past sessions" }, ...kids);
    return lastPastEl;
  }

  /** The sort in use, which a tap changes, and whether the search/sort row is needed. */
  function updateSort(sort: Sort, show: boolean) {
    controls.hidden = !(show || pastOpen || !!sessionQuery.trim());
    const name = SORTS.find((s) => s.id === sort)!.name;
    sortBtn.textContent = `Sort: ${name} ▾`;
    sortBtn.setAttribute("aria-label", `Sort: ${name}. Change`);
    sortBtn.onclick = () =>
      menuSheet(
        "Sort agents by",
        SORTS.map((s) => ({
          label: `${s.id === sort ? "✓ " : ""}${s.name}`,
          run: () => {
            if (s.id === "name") localStorage.removeItem(SORT_KEY);
            else localStorage.setItem(SORT_KEY, s.id);
            render();
          },
        })),
      );
  }

  /** The label chips under the header: tap one to show only its sessions, hold one to rename
   * or delete it, drop a session on one to give it that label. */
  function renderBar(t: Tree, label: string | null) {
    bar.hidden = !t.labels.length;
    if (bar.hidden) return;
    const sessions = t.servers.flatMap((s) => s.sessions).filter((s) => !s.aside && !s.archived);
    const scroll = bar.scrollLeft;
    const chip = (value: string | null, name: string, count: number | null, drop: boolean) => {
      const el = h(
        "button",
        {
          class: `label-chip${label === value ? " on" : ""}`,
          "aria-pressed": `${label === value}`,
          "data-drop-label": drop && value !== null ? value : undefined,
          onclick: () => {
            chooseLabel(label === value ? null : value);
            render();
          },
        },
        drop ? labelName(name) : name,
        count === null ? null : h("span", { class: "chip-count" }, String(count)),
      );
      if (drop && value !== null) onLongPress(el, () => labelMenu(value));
      return el;
    };
    bar.replaceChildren(
      chip(null, "All", sessions.length, false),
      ...t.labels.map((l) => chip(l, l, sessions.filter((s) => s.labels.includes(l)).length, true)),
      chip(UNLABELLED, "No label", sessions.filter((s) => !s.labels.length).length, false),
      h("a", { class: "label-chip edit", href: "#/labels", title: "Create/edit labels", "aria-label": "Create/edit labels" }, pencilIcon()),
    );
    bar.scrollLeft = scroll;
  }

  /** A label chip's menu. */
  function labelMenu(label: string) {
    menuSheet(`Label: ${label}`, [
      { label: "Edit label", run: () => editLabel(label) },
      {
        label: "Delete label",
        danger: true,
        run: () =>
          confirmSheet(`Delete the label "${label}"?`, "Its sessions keep running; they just lose the label.", "Delete label", () =>
            conn.send({ t: "label_delete", name: label }),
          ),
      },
      { label: "Create/edit labels", run: () => (location.hash = "#/labels") },
    ]);
  }

  /** What the home page shows when no agent runs: what mobimux does and a way to start one. */
  function welcome(t: Tree): HTMLElement {
    const recent = recentStarts().filter((s) => t.agents.includes(s.agent));
    const offers = (recent.length ? recent : t.agents.map((agent) => ({ agent, dir: t.home }))).slice(0, 3);
    return h(
      "section",
      { class: "welcome" },
      h("img", { class: "welcome-icon", src: "/mobimux.svg", alt: "" }),
      h("h2", null, "No agents running yet"),
      h(
        "p",
        null,
        "Start one here and talk to it like a chat. Agents you start yourself in tmux on ",
        h("b", null, t.host),
        " show up here on their own, within a few seconds.",
      ),
      t.settings.templates.length ? h("div", { class: "group-name" }, "Your templates") : null,
      ...t.settings.templates.map((tp) => templateButton(tp, () => start(tp))),
      h("div", { class: "group-name" }, recent.length ? "Start again" : "Start one"),
      ...offers.map((s) =>
        h(
          "button",
          { class: "welcome-start", onclick: () => startIn(s.agent, s.dir) },
          agentIcon(s.agent),
          h("span", { class: "welcome-start-text" }, h("span", { class: "welcome-agent" }, s.agent), h("span", { class: "welcome-dir" }, shortPath(s.dir, home))),
          h("span", { class: "welcome-go", "aria-hidden": "true" }, "›"),
        ),
      ),
      h("button", { class: "welcome-other", onclick: () => openNew() }, "Start something else…"),
      h(
        "div",
        { class: "welcome-tips" },
        h("div", { class: "group-name" }, "Good to know"),
        h("p", null, "When an agent asks you something, its question shows under it on this page, with the answers as buttons."),
        h("p", null, "Swipe a session right for Rename or New, left for Follow-up or End. Hold one to select several."),
        h("p", null, "Pinch any page with two fingers to make text bigger or smaller; A− / A+ in Settings does the same."),
      ),
    );
  }

  /** A tip on what rows do, until the user swipes one or puts it away. */
  function rowTip(labels: boolean): HTMLElement {
    return h(
      "div",
      { class: "row-tip" },
      h(
        "span",
        null,
        "Swipe a session right for Rename or New, left for Follow-up or End. Hold one to select several",
        labels ? "; hold one and drag it onto a label above to label it." : ".",
      ),
      h(
        "button",
        {
          onclick: () => {
            localStorage.setItem(TIP_KEY, "1");
            render();
          },
        },
        "Got it",
      ),
    );
  }

  /** The question an agent waits on, answered from its row. */
  function dialogBox(pane: Pane, d: Dialog, slot: string): HTMLElement {
    const key = dialogCardKey(slot, pane.key);
    seenDialogKeys.add(key);
    const done = answered.has(answeredKey(pane.key, d.sig));
    const cached = dialogCards.get(key);
    if (cached && cached.sig === d.sig && cached.done === done) {
      updateDialogQuestion(cached.el, d);
      return cached.el;
    }
    const el = h(
      "div",
      { class: "row-dialog" },
      ...dialogView(pane.key, d, render, done, () => answered.set(answeredKey(pane.key, d.sig), 0)),
    );
    dialogCards.set(key, { paneKey: pane.key, sig: d.sig, done, el });
    return el;
  }

  /** An aside waiting on a question: answered here as well as under its conversation. */
  function asideAsking(pane: Pane, d: Dialog, name: string, slot: string): HTMLElement {
    return h(
      "div",
      { class: "agent-group asking" },
      h(
        "a",
        { class: "row agent asking", href: `#/chat/${pane.key}` },
        h("div", { class: "row-top" }, h("span", { class: "aside-tag", title: "Aside" }, asideIcon()), h("span", { class: "row-title" }, name), h("span", { class: "state asking" }, "needs you")),
      ),
      dialogBox(pane, d, slot),
    );
  }

  /** A pinned session's mark, beside its name. */
  function pinMark(session: Session): HTMLElement | null {
    return session.pinned ? h("span", { class: "pin-mark", title: "Pinned", "aria-label": "Pinned" }, pinIcon()) : null;
  }

  /** The marks at the end of a session row's folder line: uncommitted changes in its project
   * folder, then what its follow-ups will do. Reviewer sessions show none. */
  function statusMarks(session: Session): HTMLElement | null {
    if (session.reviewer) return null;
    const git = session.git_dirty
      ? h(
          "span",
          {
            class: "status-mark git-dirty",
            title: "Uncommitted changes in the project folder",
            role: "img",
            "aria-label": "Uncommitted changes in the project folder",
          },
          gitDirtyIcon(),
        )
      : null;
    const followups = followupMarks(session);
    return git || followups ? h("span", { class: "status-marks" }, git, followups) : null;
  }

  function chips(session: Session): HTMLElement | null {
    return session.labels.length ? h("div", { class: "chips" }, ...session.labels.map((l) => h("span", { class: "chip" }, labelName(l)))) : null;
  }

  /** Ends sessions. The caller's button has already armed its confirmation. `done` runs once they
   * are sent. */
  function endSessions(targets: { pane: Pane; session: Session }[], done: () => void = () => {}) {
    for (const t of targets) conn.send({ t: "kill", pane: t.pane.key });
    done();
  }

  /** Moves one screen (its whole tmux window) into an agent, after the user confirms how the
   * sessions combine. */
  function moveInto(pane: Pane, session: Session, targetKey: string) {
    if (selected) {
      if (selected.size !== 1 || !selected.has(pane.key)) {
        toast("Move one screen at a time", "error");
        return;
      }
      void endSelect().then(() => moveInto(pane, session, targetKey));
      return;
    }
    const target = sessionOf(targetKey);
    if (!target) return toast("That target session is gone", "error");
    if (target.key === session.key) return toast("This screen is already in that session", "error");
    if (!movableScreen(session, pane)) return toast("This screen cannot move to another session", "error");
    if (sessionPanes(target).primary?.pane.key !== targetKey) {
      return toast("Drop it on the target session's primary agent", "error");
    }
    const sourceWindow = session.windows.find((w) => w.panes.some((p) => p.key === pane.key));
    if (!sourceWindow) return toast("That screen is gone", "error");
    const sourceName = paneLabel(session, sourceWindow.index, pane);
    const panes = sourceWindow.panes.length;
    const remains = session.windows.length > 1;
    const count = panes === 1 ? "Its window and processes move intact." : `Its whole window (${panes} panes) and all their processes move intact.`;
    const source = remains ? `${session.name} keeps its other windows.` : `${session.name} disappears as a separate session because it becomes empty.`;
    confirmSheet(
      `Move ${sourceName} into ${target.name}?`,
      `${count} ${source} The moved screen takes on ${target.name}'s labels and session settings.`,
      "Move screen",
      () => conn.send({ t: "move_screen", pane: pane.key, target: targetKey }),
    );
  }

  /** The menu of a row, for a right click. */
  function rowMenu(pane: Pane, session: Session) {
    const caps = pane.caps;
    menuSheet(session.name, [
      { label: "Select", run: () => select(pane.key) },
      { label: session.pinned ? "Unpin" : "Pin to the top", run: () => conn.send({ t: "pin", pane: pane.key, on: !session.pinned }) },
      ...(caps?.archive !== false
        ? [{ label: session.archived ? "Unarchive" : "Archive", run: () => conn.send({ t: "archive", pane: pane.key, on: !session.archived }) }]
        : []),
      ...(caps?.rename !== false
        ? [{ label: "Rename session", run: () => renameSession(pane.key, session.name) }]
        : []),
      ...(caps?.labels !== false
        ? [{ label: "Labels…", run: () => pickLabels([{ pane: pane.key, session }], latest?.labels ?? []) }]
        : []),
      ...(pane.agent && !session.reviewer && caps?.followups !== false
        ? [{ label: "Follow-ups…", run: () => openFollowups(pane, session) }]
        : []),
      ...(pane.agent && !session.reviewer && !session.aside && caps?.followups !== false
        ? [{ label: "Idle re-prompting…", run: () => openIdle(pane.key, session) }]
        : []),
      ...(caps?.files !== false
        ? [{ label: "Copy folder path", run: () => copyText(pane.cwd, "Folder path copied") }]
        : []),
      ...(caps?.terminal !== false
        ? [{ label: "Continue on the computer", run: () => continueOnComputer(pane.key) }]
        : []),
      ...(caps?.close !== false
        ? [
            {
              label: endsWholeSession(session, pane) ? "End session" : pane.agent ? "End agent" : "End shell",
              danger: true,
              confirm: "Confirm",
              run: () => endSessions([{ pane, session }]),
            },
          ]
        : []),
    ]);
  }

  /** Frees a nested shell into a top-level tmux session. Its labels follow it; every other pane
   * stays in the session it came from. */
  function freeShell(pane: Pane, session: Session) {
    const sourceWindow = session.windows.find((w) => w.panes.some((p) => p.key === pane.key));
    if (!sourceWindow) return toast("That shell is gone", "error");
    const name = paneLabel(session, sourceWindow.index, pane);
    confirmSheet(
      `Free ${name}?`,
      `It becomes its own top-level tmux session, with this shell and its processes and the labels shown here. Everything else stays in ${session.name}.`,
      "Free",
      () => conn.send({ t: "free_screen", pane: pane.key }),
    );
  }

  /** Ends one subprocess of a pane, leaving the session and its agent. The row's End button arms
   * first, so a second tap is the confirmation. */
  function endProcess(pane: Pane, p: Subprocess) {
    conn.send({ t: "end_process", pane: pane.key, pid: p.pid });
    toast("Ending process");
  }

  /** Ends the nested agents and child processes scoped to `pane` (whole session for a primary or
   * sole pane; only that pane for a nested pane), leaving the pane and its agent running. The
   * caller's button has already armed its confirmation. */
  function endSubprocesses(pane: Pane) {
    conn.send({ t: "end_subprocesses", pane: pane.key });
    toast("Ending subprocesses");
  }

  /** Opens the start sheet pre-populated with this row's session settings: its agent (or shell),
   * model, project path and labels. Starting a shell from an agent session or a pane inside it
   * nests the new shell window inside that same session. */
  function startLike(pane: Pane, session: Session) {
    const req = startReqFromPane(pane, session);
    if (req.agent !== "shell" && !latest?.agents.includes(req.agent)) {
      return toast(`mobimux cannot start ${req.agent}`, "error");
    }
    openNew(
      undefined,
      req,
      pane.agent ? pane.key : undefined,
      nestShellTarget(session, pane) ?? undefined,
    );
  }

  /** A session's row with its gestures: swipe right for Rename (or Free for a nested shell) and
   * New, left for Follow-up and end actions, hold to select it, drag onto a label or a movable
   * screen onto an agent. Reviewers have no right-side actions. */
  function gestures(row: HTMLElement, pane: Pane, session: Session): HTMLElement {
    const whole = endsWholeSession(session, pane);
    const agents = reviewersOf(session, pane).length;
    const nestedShell = freeableShell(session, pane);
    const subprocesses = whole
      ? session.windows.flatMap((w) => w.panes).reduce((n, p) => n + (p.subprocesses?.length ?? 0), 0)
      : (pane.subprocesses?.length ?? 0);
    const caps = pane.caps;
    const actions = [
      ...(pane.agent && !session.reviewer && !session.aside && caps?.followups !== false
        ? [{ label: "Follow-up", icon: followupsIcon(), kind: "new", run: () => openFollowups(pane, session) }]
        : []),
      ...((agents || subprocesses) && caps?.tasks !== false
        ? [
            {
              label: "End subs",
              icon: crossIcon(),
              kind: "end",
              confirm: "Confirm",
              run: () => endSubprocesses(pane),
            },
          ]
        : caps?.close !== false
          ? [{ label: "End", icon: crossIcon(), kind: "end", confirm: "Confirm", run: () => endSessions([{ pane, session }]) }]
          : []),
    ];
    const rightActions = session.reviewer
      ? []
      : [
          ...(caps?.rename !== false
            ? [
                nestedShell
                  ? { label: "Free", icon: freeIcon(), kind: "free", run: () => freeShell(pane, session) }
                  : { label: "Rename", icon: pencilIcon(), kind: "rename", run: () => renameSession(pane.key, session.name) },
              ]
            : []),
          ...(caps?.start !== false && !session.aside
            ? [
                {
                  label: "New",
                  icon: plusIcon(),
                  kind: "new",
                  run: () => startLike(pane, session),
                },
              ]
            : []),
        ];
    return swipeRow(pane.key, row, {
      name: session.name,
      actions,
      rightActions,
      movable: movableScreen(session, pane) && pane.caps?.terminal !== false,
      dropPane:
        pane.agent &&
        pane.caps?.terminal !== false &&
        !session.aside &&
        !session.reviewer &&
        !session.parent &&
        sessionPanes(session).primary?.pane.key === pane.key
          ? pane.key
          : undefined,
      menu: () => rowMenu(pane, session),
      selecting: () => selected !== null,
      select: () => select(pane.key),
      // A selected row dropped on a label gives it to every session selected.
      drop: (target) => {
        if (target.kind === "pane") return moveInto(pane, session, target.pane);
        const label = target.label;
        const targets = selected?.has(pane.key) ? chosen() : [{ pane, session }];
        const without = targets.filter((t) => !t.session.labels.includes(label));
        for (const t of without) conn.send({ t: "labels", pane: t.pane.key, labels: [...t.session.labels, label] });
        const what = targets.length === 1 ? session.name : `${targets.length} sessions`;
        toast(without.length ? `Labelled ${what}: ${label}` : `${what} already ${targets.length === 1 ? "has" : "have"} the label ${label}`);
        if (selected?.has(pane.key)) void endSelect();
      },
      swiped: () => {
        localStorage.setItem(TIP_KEY, "1");
        body.querySelector(".row-tip")?.remove();
      },
    });
  }

  /** Ends an aside after confirmation, from its swipe action or long-press menu. */
  function endAside(a: AsideRef) {
    conn.send({ t: "kill", pane: a.pane });
  }

  /** The long-press menu of an aside's row. */
  function asideMenu(a: AsideRef) {
    menuSheet(`Aside: ${a.question}`, [
      { label: "Open aside", run: () => (location.hash = `#/chat/${a.pane}`) },
      { label: "Delete aside", danger: true, confirm: "Confirm", run: () => endAside(a) },
    ]);
  }

  /** What an agent's row says of its state, with how long it has been so. */
  function stateTag(a: Agent): HTMLElement {
    if (a.usage_limit) return usageStateTag(a.usage_limit);
    if (a.alert) return timed("span", "state alert", a.alert.kind, a.alert.since);
    if (a.state === "asking") return h("span", { class: "state asking" }, "needs you");
    const kind = a.state === "working" ? "working" : a.unread ? "finished" : "idle";
    return timed("span", `state ${kind === "finished" ? "unread" : a.state}`, kind, a.since);
  }

  /** A stuck/loop warning under the row, with the fix the setting allows. */
  function alertRow(pane: Pane, alert: AgentAlert): HTMLElement {
    const mode = currentTree()?.settings.auto_fix ?? "prompt";
    return h(
      "div",
      { class: "row-alert" },
      h("span", { class: "alert-text" }, `${alert.kind === "loop" ? "Loop" : "Stuck"}: ${alert.detail}`),
      h(
        "span",
        { class: "alert-actions" },
        mode === "off"
          ? null
          : h("button", { onclick: () => conn.send({ t: "fix", pane: pane.key }) }, "Fix"),
        h("button", { onclick: () => conn.send({ t: "dismiss_alert", pane: pane.key }) }, "Dismiss"),
      ),
    );
  }

  /** How full the agent's context is, as a bar. */
  function contextLine(c: number): HTMLElement {
    const level = c >= CTX_BAD ? " bad" : c >= CTX_WARN ? " warn" : "";
    return h(
      "div",
      { class: `row-ctx${level}` },
      h("span", null, "Context"),
      h("span", { class: "ctx-bar" }, h("span", { class: "ctx-fill", style: `width: ${c}%` })),
      h("span", null, c >= CTX_BAD ? `${c}% · nearly full` : `${c}%`),
    );
  }

  /** The collapsed subprocess tree under one pane's row. Empty when it has no descendants. */
  function subprocessSection(pane: Pane): (Node | string)[] {
    const processes = pane.subprocesses ?? [];
    if (!processes.length) return [];
    const id = `${pane.key}:subprocesses`;
    const expanded = openGroups().has(id);
    const out: (Node | string)[] = [
      h(
        "button",
        {
          class: "sub-toggle",
          "aria-expanded": `${expanded}`,
          onclick: () => (toggleGroup(id), render()),
        },
        `${expanded ? "▾" : "▸"} Subprocesses · ${processes.length}${pane.subprocesses_truncated ? "+" : ""}`,
      ),
    ];
    if (expanded) {
      out.push(...processes.map((p) => processRow(pane, p)));
      if (pane.subprocesses_truncated) {
        out.push(h("div", { class: "sub-note" }, "Process list capped; some descendants are not shown."));
      }
    }
    return out;
  }

  /** Opens or closes a subprocess's details, fetching its full arguments the first time. */
  function toggleProcess(pane: Pane, p: Subprocess) {
    const id = processDetailsId(pane.key, p.pid);
    const opening = !openGroups().has(id);
    toggleGroup(id);
    if (opening && typeof processInfo.get(processInfoKey(pane.key, p.pid)) === "string") {
      processInfo.delete(processInfoKey(pane.key, p.pid));
    }
    if (opening) requestProcessInfo(pane.key, p.pid);
    render();
  }

  /** Full arguments and identity of an expanded subprocess, read on demand. */
  function processDetails(pane: Pane, p: Subprocess): HTMLElement | null {
    if (!openGroups().has(processDetailsId(pane.key, p.pid))) return null;
    const info = processInfo.get(processInfoKey(pane.key, p.pid));
    const box = h("div", {
      class: "process-details",
      style: `margin-left: ${22 + p.depth * 16}px`,
    });
    if (info === undefined) {
      requestProcessInfo(pane.key, p.pid);
      box.append("Reading process…");
    } else if (typeof info === "string") {
      box.append(info);
    } else {
      const started = info.started ? createdText(info.started, conn.serverNow()) : "unknown";
      const parent = info.parent_name ? `${info.parent_name} (${info.ppid})` : `${info.ppid}`;
      box.append(
        h(
          "div",
          { class: "process-info-meta" },
          h("div", null, `PID: ${info.pid}`),
          h("div", null, `Parent: ${parent}`),
          h("div", null, `Program: ${info.name}`),
          h("div", null, `Started: ${started}`),
          info.descendants
            ? h(
                "div",
                null,
                `Descendants: ${info.descendants}${info.descendants_truncated ? "+" : ""}`,
              )
            : null,
        ),
      );
      if (info.args_available && info.args.length) {
        box.append(
          h(
            "ol",
            { class: "process-args" },
            ...info.args.map((arg) => h("li", null, h("code", null, arg))),
          ),
        );
      }
    }
    return box;
  }

  /** One OS process below a pane, indented by its place in the process tree. A tap expands its
   * full argument list; swiping left offers to end it and its children. */
  function processRow(pane: Pane, p: Subprocess): HTMLElement {
    const marks: Record<Subprocess["kind"], string> = {
      agent: "●",
      subagent: "◐",
      task: "▶",
      tool: "⚙",
      process: "·",
    };
    const label = p.label ? `${p.name} · ${p.label}` : p.name;
    const expanded = openGroups().has(processDetailsId(pane.key, p.pid));
    const row = h(
      "div",
      {
        class: `row sub process k-${p.kind}`,
        style: `margin-left: ${22 + p.depth * 16}px`,
        title: `pid ${p.pid}, parent ${p.ppid}`,
        role: "button",
        tabindex: "0",
        "aria-expanded": `${expanded}`,
        onclick: () => toggleProcess(pane, p),
        onkeydown: (e: Event) => {
          const key = (e as KeyboardEvent).key;
          if (key === "Enter" || key === " ") {
            e.preventDefault();
            toggleProcess(pane, p);
          }
        },
      },
      h("span", { class: "sub-state", "aria-hidden": "true" }, marks[p.kind]),
      h("span", { class: "kind" }, p.kind === "process" ? "proc" : p.kind),
      h("span", { class: "row-title" }, label),
      h("span", { class: "row-label" }, `#${p.pid}`),
    );
    const swipe = swipeRow(`${pane.key}:process:${p.pid}`, row, {
      name: `${p.name} (pid ${p.pid})`,
      actions: [{ label: "End", confirm: "Confirm", icon: crossIcon(), kind: "end", run: () => endProcess(pane, p) }],
      rightActions: [],
      menu: () => {},
      selecting: () => false,
      select: () => {},
      drop: () => {},
      swiped: () => {},
      hold: false,
    });
    return h("div", { class: "process-entry" }, swipe, processDetails(pane, p));
  }

  function agentRow(
    pane: Pane,
    agent: Agent,
    label: string,
    session: Session,
    server: string | null,
    nested = false,
    slot = "all",
  ): HTMLElement {
    const open = openGroups();
    const running = agent.subagents.filter((s) => !s.done);
    const finished = agent.subagents.filter((s) => s.done);
    const finishedId = `${pane.key}:finished`;
    const tasksRunning = agent.tasks.filter((t) => !t.ended);
    const tasksEnded = agent.tasks.filter((t) => t.ended).reverse();
    const tasksId = `${pane.key}:tasks`;
    const working = agent.state === "working";
    const model = modelLabel(agent);
    const created = session.created ? timed("span", "row-created", "created", session.created) : null;
    const layout = sessionPanes(session);
    const children = layout.primary?.pane.key === pane.key ? layout.nested : [];
    const main = h(
      "a",
      { class: `row agent ${agent.state}${agent.unread ? " unread" : ""}${session.pinned ? " pinned" : ""}`, href: `#/chat/${pane.key}` },
      h("div", { class: "row-top" }, pinMark(session), agentIcon(agent.kind), h("span", { class: "row-title" }, label === session.name ? sessionName(session) : label), stateTag(agent)),
      model || created
        ? h(
            "div",
            { class: "row-meta" },
            model ? h("div", { class: "row-model", title: `Model: ${model}` }, h("span", { dir: "ltr" }, model)) : null,
            created,
          )
        : null,
      h(
        "div",
        { class: "row-bottom" },
        h("div", { class: "row-cwd" }, shortPath(pane.cwd, home)),
        h(
          "span",
          { class: "row-label" },
          // The agent's own name for the conversation, when it has one of its own.
          [agent.title && agent.title !== session.name ? agent.title : "", server ? `tmux: ${server}` : "", session.owned ? "mobimux" : "", session.reviewer ? `review: ${session.reviewer.name}` : "", agent.source === "screen" ? "screen" : ""]
            .filter(Boolean)
            .join(" · "),
        ),
        statusMarks(session),
      ),
      working && agent.preview
        ? h(
            "div",
            { class: "row-activity" },
            h("span", { class: "spinner", "aria-hidden": "true" }),
            h("span", { class: "activity-text" }, agent.preview),
            timed("span", "activity-time", "clock", agent.active_since),
          )
        : agent.preview
          ? h("div", { class: "row-preview" }, agent.preview)
          : null,
      agent.context === null ? null : contextLine(agent.context),
      chips(session),
    );
    const asideRow = (a: AsideRef) => {
      const row = h(
        "a",
        { class: `row sub aside ${a.state}${a.unread ? " unread" : ""}`, href: `#/chat/${a.pane}` },
        h("span", { class: "sub-state" }, a.state === "working" ? "…" : a.unread ? "●" : "✓"),
        h("span", { class: "aside-tag", title: "Aside", "aria-label": "Aside" }, asideIcon()),
        h("span", { class: "row-title" }, a.question),
        a.unread ? h("span", { class: "state unread" }, "new reply") : a.state === "asking" ? h("span", { class: "state asking" }, "needs you") : null,
      );
      onLongPress(row, () => asideMenu(a));
      return swipeRow(`aside:${a.pane}`, row, {
        name: a.question || "Aside",
        actions: [{ label: "End", confirm: "Confirm", icon: crossIcon(), kind: "end", run: () => endAside(a) }],
        rightActions: [],
        menu: () => asideMenu(a),
        selecting: () => selected !== null,
        select: () => {},
        drop: () => {},
        swiped: () => {},
        hold: false,
      });
    };
    const subRow = (s: Agent["subagents"][number]) =>
      h(
        "a",
        { class: `row sub ${s.done ? "done" : "working"}`, href: `#/chat/${pane.key}/${s.id}` },
        h("span", { class: "sub-state" }, s.done ? "✓" : "◐"),
        h("span", { class: "kind" }, s.kind),
        h("span", { class: "row-title" }, s.description),
      );
    const group = h(
      "div",
      { class: `agent-group ${agent.state}` },
      gestures(main, pane, session),
      agent.state === "asking" && openDialog(pane.key, agent.dialog) ? dialogBox(pane, agent.dialog!, slot) : null,
      agent.alert ? alertRow(pane, agent.alert) : null,
      automationBanner(pane.key, agent, session),
      ...children.map(({ window, pane: child }) =>
        child.agent
          ? agentRow(child, child.agent, paneLabel(session, window.index, child), session, server, true, slot)
          : otherRow(child, paneLabel(session, window.index, child), session, server, true),
      ),
      ...reviewersOf(session, pane).map((r) => reviewerRows(r, server, slot)),
      ...running.map(subRow),
      ...tasksRunning.map((t) => taskRow(pane.key, t, true)),
      ...(pane.asides ?? []).map(asideRow),
      finished.length
        ? h(
            "button",
            { class: "sub-toggle", onclick: () => (toggleGroup(finishedId), render()) },
            `${open.has(finishedId) ? "▾" : "▸"} ${finished.length} finished subagent${finished.length === 1 ? "" : "s"}`,
          )
        : null,
      ...(open.has(finishedId) ? finished.map(subRow) : []),
      tasksEnded.length
        ? h(
            "button",
            { class: "sub-toggle", onclick: () => (toggleGroup(tasksId), render()) },
            `${open.has(tasksId) ? "▾" : "▸"} ${tasksEnded.length} ended background task${tasksEnded.length === 1 ? "" : "s"}`,
          )
        : null,
      ...(open.has(tasksId) ? tasksEnded.map((t) => taskRow(pane.key, t, true)) : []),
      ...subprocessSection(pane),
    );
    return nested ? h("div", { class: "pane-nest" }, group) : group;
  }

  /** The reviewer sessions that belong under this pane: their parent pane, or the session's first
   * agent pane when that pane is gone. */
  function reviewersOf(session: Session, pane: Pane): Session[] {
    const all = (latest?.servers ?? [])
      .flatMap((s) => s.sessions)
      .filter((s) => s.parent === session.key);
    if (!all.length) return [];
    const paneKeys = new Set(session.windows.flatMap((w) => w.panes.map((p) => p.key)));
    const first = session.windows.flatMap((w) => w.panes).find((p) => p.agent)?.key;
    const mine = all.filter((s) => s.parent_pane === pane.key);
    // A reviewer whose parent pane is gone shows under the session's first agent pane.
    const orphans = pane.key === first ? all.filter((s) => !s.parent_pane || !paneKeys.has(s.parent_pane)) : [];
    return [...mine, ...orphans];
  }

  /** A reviewer session, nested under the agent that started it. */
  function reviewerRows(session: Session, server: string | null, slot: string): HTMLElement {
    const primary = sessionPanes(session).primary;
    return h(
      "div",
      { class: "reviewer-session" },
      primary?.pane.agent ? agentRow(primary.pane, primary.pane.agent, session.name, session, server, true, slot) : null,
    );
  }

  /** A background task under its agent: what it is, how long it has run or how it ended, what it
   * said last, and a stop button while it runs (not for agents only read). Opens the chat. */
  function taskRow(key: string, t: Task, stoppable: boolean): HTMLElement {
    return h(
      "a",
      { class: `row sub task ${t.ended ? "done" : "working"}`, href: `#/chat/${key}` },
      h("span", { class: "sub-state" }, taskMark(t)),
      h("span", { class: "kind" }, t.kind),
      h(
        "div",
        { class: "task-text" },
        h("span", { class: "row-title" }, t.description),
        h(
          "span",
          { class: "task-news" },
          t.ended ? `${taskEnd(t)}${t.latest ? ` · ${t.latest}` : ""}` : timed("span", "task-time", "running", t.started),
          t.ended || !taskNews(t) ? "" : ` · ${taskNews(t)}`,
        ),
      ),
      stoppable && !t.ended ? taskStopButton(key, t) : null,
    );
  }

  /** An agent outside tmux: its conversation to read, and its running subagents. Its questions
   * are for the application that runs it, so it never shows as needing you. */
  function outsideRow(o: OutsideAgent): HTMLElement {
    const a = o.agent;
    const state = a.state === "asking" ? "waiting" : a.state;
    return h(
      "div",
      { class: "agent-group" },
      h(
        "a",
        { class: `row agent outside ${state}`, href: `#/chat/${o.key}` },
        h("div", { class: "row-top" }, agentIcon(a.kind), h("span", { class: "row-title" }, o.name), h("span", { class: `state ${state}` }, state)),
        h("div", { class: "row-bottom" }, h("div", { class: "row-cwd" }, shortPath(o.cwd, home)), h("span", { class: "row-label" }, "view only")),
        a.preview ? h("div", { class: "row-preview" }, a.preview) : null,
        a.alert
          ? h(
              "div",
              { class: "row-alert" },
              h("span", { class: "alert-text" }, `${a.alert.kind === "loop" ? "Loop" : "Stuck"}: ${a.alert.detail} · view only`),
            )
          : null,
      ),
      ...a.subagents
        .filter((s) => !s.done)
        .map((s) =>
          h(
            "a",
            { class: "row sub working", href: `#/chat/${o.key}/${s.id}` },
            h("span", { class: "sub-state" }, "◐"),
            h("span", { class: "kind" }, s.kind),
            h("span", { class: "row-title" }, s.description),
          ),
        ),
      ...a.tasks.filter((t) => !t.ended).map((t) => taskRow(o.key, t, false)),
    );
  }

  function otherRow(pane: Pane, label: string, session: Session, server: string | null, nested = false): HTMLElement {
    const row = h(
      "a",
      { class: `row other${session.pinned ? " pinned" : ""}`, href: `#/term/${pane.key}` },
      h(
        "div",
        { class: "row-top" },
        pinMark(session),
        h("span", { class: "kind" }, pane.cmd),
        h("span", { class: "row-title" }, label),
        session.created ? timed("span", "row-created", "created", session.created) : null,
      ),
      h("div", { class: "row-bottom" }, h("div", { class: "row-cwd" }, shortPath(pane.cwd, home)), server ? h("span", { class: "row-label" }, `tmux: ${server}`) : null),
      chips(session),
    );
    const group = h("div", { class: "agent-group" }, gestures(row, pane, session), ...subprocessSection(pane));
    return nested ? h("div", { class: "pane-nest" }, group) : group;
  }

  const off = conn.on((m: ServerMsg) => {
    if (m.t === "locked") {
      if (pastOpen || pastPrepared.length || pastLoading) closePast();
      return;
    }
    if (m.t === "past_sessions" && !conn.locked && m.req === pastRequest && pastOpen) {
      pastLoading = false;
      pastLoadedAll = pastAll;
      pastPrepared = preparePast(m.sessions);
      render();
    }
    if (m.t === "session_deleted") {
      const gone = (path: string) => path === m.transcript || path === m.requested;
      pastPrepared = pastPrepared.filter((item) => !gone(item.past.transcript));
      toast("Transcript deleted");
      render();
    }
    if (m.t === "tree") {
      if (dialogCards.size > 0 && !waiting && latest && treeShape(latest) === lastTreeShape && updateOpenDialogQuestions(latest)) return;
      render();
    }
    if (m.t === "error" && m.pane && m.sig) {
      answered.delete(answeredKey(m.pane, m.sig));
      for (const card of dialogCards.values()) {
        if (card.paneKey === m.pane && card.sig === m.sig) {
          card.done = false;
          unlockDialog(card.el);
        }
      }
      render();
    }
    if (m.t === "process_info") {
      const key = processInfoKey(m.pane, m.pid);
      processInfoPending.delete(key);
      processInfo.set(key, m.info ?? m.error ?? "No details");
      if (openGroups().has(processDetailsId(m.pane, m.pid))) render();
    }
    if (m.t === "unlocked") {
      if (pastLoading && pastOpen) requestPast();
      else if (pastLoading) {
        pastLoading = false;
        render();
      }
    }
    // A prompt sent to several agents' queues that one of them refused.
    if (m.t === "queue.failed") toast(`${sessionOf(m.pane)?.name ?? "A session"}: ${m.error}`, "error");
  });
  const offStatus = conn.onStatus((online) => {
    if (conn.locked) {
      if (pastOpen || pastPrepared.length || pastLoading) closePast();
      return;
    }
    if (online) {
      processInfoPending.clear();
      if (pastLoading && pastOpen) requestPast();
      else pastLoading = false;
    }
  });
  const offSettled = onRowSettled(() => {
    if (waiting) render();
  });
  // Times on the page count on between trees.
  const ticker = window.setInterval(() => {
    for (const el of body.querySelectorAll<HTMLElement>("[data-since]")) {
      el.textContent = timeText(el.dataset.kind ?? "", Number(el.dataset.since));
    }
    refreshAutomation(body);
  }, 1000);
  render();
  return () => {
    off();
    offStatus();
    offSettled();
    connection.stop();
    bell.stop();
    clearInterval(ticker);
    window.removeEventListener("popstate", onPop);
  };
}
