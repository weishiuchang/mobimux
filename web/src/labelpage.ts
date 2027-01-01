// The label pages, from the drawer and the label chips: every label with its sessions and
// instructions (#/labels), and the editor that creates one or changes it (#/label[/<name>]):
// its name, the instructions agents started with it get, and which sessions have it.

import { conn } from "./conn";
import { clearable, h, shortPath, switchRow, toast } from "./dom";
import { JARVIS_ON_OPEN } from "./jarvisstate";
import { editLabel, labelName, leaveLabelEditor, sessionName } from "./labels";
import { pathCompletion } from "./pathcomplete";
import { projectFolderInput } from "./projectfolder";
import { confirmSheet } from "./sheet";
import { agentIcon, currentTree } from "./tree";
import type { Pane, ServerMsg, Session, Tree } from "./types";

/** The longest label name and instructions, as the server allows. */
const NAME_MAX = 40;
const INSTRUCTIONS_MAX = 2000;
const PLACEHOLDER = `For example:
You are working on the billing service in ~/src/billing.
Use pnpm, never npm. Run pnpm test before you call a change done.
Never push to main: make a branch named after the ticket (BILL-123).
Ask me before adding a dependency or changing the database schema.`;

/** A session the editor can label: by its server and name, and one of its panes. */
interface Row {
  id: string;
  pane: Pane;
  session: Session;
}

/** Every session that can be labelled (asides cannot), archived ones last, by name. */
function rows(t: Tree): Row[] {
  const by = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" }).compare;
  return t.servers
    .flatMap((server) =>
      server.sessions
        .filter((s) => !s.aside)
        .flatMap((session) => {
          const pane = session.windows.flatMap((w) => w.panes)[0];
          return pane ? [{ id: `${server.name}/${session.name}`, pane, session }] : [];
        }),
    )
    .sort((a, b) => Number(a.session.archived) - Number(b.session.archived) || by(a.session.name, b.session.name));
}

function header(title: string, back: () => void): HTMLElement {
  return h(
    "header",
    null,
    h("button", { class: "icon back", title: "Back", "aria-label": "Back", onclick: back }, "‹"),
    h("div", { class: "titles" }, h("div", { class: "title" }, title)),
  );
}

/** The labels page: each label with how many sessions have it and the start of its
 * instructions; a tap edits it. */
export function labelsView(root: HTMLElement): () => void {
  const list = h("div", { class: "page" });
  root.append(header("Labels", () => (location.hash = "#/")), list);
  let drawn = "";
  function render() {
    const t = currentTree();
    const key = JSON.stringify([t?.labels, t?.instructions, t?.label_projects, t?.label_jarvis, !!t?.voice, t && rows(t).map((r) => [r.id, r.session.labels])]);
    if (key === drawn) return;
    drawn = key;
    if (!t) return void list.replaceChildren(h("div", { class: "empty" }, "Connecting…"));
    const all = rows(t);
    list.replaceChildren(
      h("button", { class: "primary wide", onclick: () => editLabel(null) }, "+ New label"),
      t.labels.length
        ? h(
            "section",
            { class: "card label-cards" },
            ...t.labels.map((l) => {
              const n = all.filter((r) => r.session.labels.includes(l)).length;
              return h(
                "button",
                { class: "label-card", onclick: () => editLabel(l) },
                h(
                  "span",
                  { class: "label-card-text" },
                  h("span", { class: "label-name" }, "🏷 ", labelName(l)),
                  h(
                    "span",
                    { class: "label-instructions" },
                    [t.label_projects[l] ? `Project: ${shortPath(t.label_projects[l], t.home)}` : "", t.instructions[l] ?? "No instructions"]
                      .filter(Boolean)
                      .join(" · "),
                  ),
                ),
                h("span", { class: "label-count" }, `${n} session${n === 1 ? "" : "s"}`),
                h("span", { class: "welcome-go", "aria-hidden": "true" }, "›"),
              );
            }),
          )
        : h(
            "p",
            { class: "hint" },
            "No labels yet. A label sorts sessions on the home page, and its instructions tell the agents started with it how to work.",
          ),
    );
  }
  const off = conn.on((m: ServerMsg) => {
    if (m.t === "tree") render();
  });
  render();
  return off;
}

/** How long after the last keystroke typed instructions are saved. */
const TYPED_MS = 700;

/** What `label_save` changes of a label; what is left out stays as it is. */
interface LabelChange {
  name?: string;
  instructions?: string;
  project_dir?: string;
  jarvis_open?: boolean;
  add?: string[];
  remove?: string[];
}

/** The label editor. A new label (`opened` null) is sent whole by Create label; an existing one
 * has each change saved as it is made. */
export function labelEditView(root: HTMLElement, opened: string | null): () => void {
  /** The label's name on the server, or about to be there after a rename. */
  let label = opened;
  /** Whether the tree has had `label`: if it then goes, the label was deleted or renamed elsewhere. */
  let seen = false;
  const page = h("div", { class: "page" });
  root.append(header(label === null ? "New label" : "Edit label", () => leaveLabelEditor()), page);
  /** The sessions ticked for a new label, by session id: kept as the tree updates under them. */
  const ticked = new Map<string, boolean>();
  let sessionList: HTMLElement | null = null;
  let filter: HTMLInputElement | null = null;
  let jarvisSwitch: HTMLInputElement | null = null;
  let stopCompletion: (() => void) | null = null;
  let stopProjectCompletion: (() => void) | null = null;
  let typing = 0;
  /** The form's typed fields, and what the server has of each. Null until the form is built, and
   * once the label is gone. */
  let fields: { name: HTMLInputElement; project: HTMLInputElement; text: HTMLTextAreaElement; drawn: () => void } | null = null;
  const saved = { project: "", text: "" };

  /** Saves part of an existing label; false when disconnected. */
  function change(part: LabelChange): boolean {
    if (label === null || !conn.online) return false;
    conn.send({ t: "label_save", from: label, name: label, ...part });
    return true;
  }
  const notSaved = () => toast("Not connected: nothing was saved", "error");

  function saveText() {
    clearTimeout(typing);
    const text = fields?.text.value.trim() ?? "";
    if (label !== null && fields && text !== saved.text && change({ instructions: text })) saved.text = text;
  }
  function saveProject() {
    const dir = fields?.project.value.trim() ?? "";
    if (label !== null && fields && dir !== saved.project && change({ project_dir: dir })) saved.project = dir;
  }
  function nameProblem(name: string): string | null {
    if (!name) return "Give the label a name";
    return /[\u0000-\u001f\u007f]/.test(name) ? "A label's name cannot hold control characters" : null;
  }
  /** Renames the label; `leaving`: there is no asking any more, so a merge is not made. */
  function saveName(leaving = false) {
    const name = fields?.name.value.trim() ?? "";
    if (label === null || !fields || name === label) return;
    const from = label;
    const problem = nameProblem(name);
    const taken = currentTree()?.labels.includes(name);
    const rename = () => {
      // What is being typed belongs to the old name.
      saveText();
      saveProject();
      if (!change({ name })) return notSaved();
      label = name;
      seen = false;
      if (fields) fields.name.value = name;
      const at = (l: string) => `#/label/${encodeURIComponent(l)}`;
      if (location.hash === at(from)) history.replaceState(history.state, "", at(name));
    };
    if (!problem && !taken) {
      if (!conn.online) fields.name.value = from;
      return rename();
    }
    fields.name.value = from;
    if (leaving) return;
    if (problem) return toast(problem, "error");
    confirmSheet(
      `Merge into "${name}"?`,
      `There is already a label named ${name}. Its sessions and those of ${from} share it, with the instructions, project folder and switches here.`,
      "Merge labels",
      rename,
    );
  }
  function flush() {
    saveText();
    saveProject();
    saveName(true);
  }

  function gone() {
    fields = null;
    sessionList = null;
    page.replaceChildren(h("p", { class: "hint" }, `There is no label named ${label} any more.`), h("a", { class: "button wide", href: "#/labels" }, "All labels"));
  }

  function build(t: Tree) {
    saved.project = label === null ? "" : (t.label_projects[label] ?? "");
    saved.text = label === null ? "" : (t.instructions[label] ?? "");
    const name = h("input", { type: "text", value: label ?? "", maxlength: NAME_MAX, placeholder: "api, urgent, personal…", autocapitalize: "off", spellcheck: "false", required: true, onchange: () => saveName() });
    const projectField = projectFolderInput(saved.project, () => {
      drawn();
      saveProject();
    });
    const project = projectField.input;
    stopProjectCompletion = projectField.stop;
    const apply = h(
      "button",
      {
        type: "button",
        onclick: () => {
          if (label === null) return;
          if (!conn.online) return notSaved();
          saved.project = project.value.trim();
          conn.send({ t: "label_apply", name: label, project_dir: saved.project });
          toast("Project folder applied to sessions with this label");
        },
      },
      "Apply to sessions",
    ) as HTMLButtonElement;
    if (t.voice) {
      jarvisSwitch = switchRow(
        JARVIS_ON_OPEN,
        "For every session with this label: opening one starts Jarvis there, or moves him there from another session. A session can choose for itself on its session page.",
        label !== null && t.label_jarvis.includes(label),
        false,
        (on) => {
          if (label === null || change({ jarvis_open: on })) return;
          notSaved();
          if (jarvisSwitch) jarvisSwitch.checked = !on;
        },
      ).querySelector("input");
    }
    const text = h("textarea", { class: "instructions", rows: 8, maxlength: INSTRUCTIONS_MAX, placeholder: PLACEHOLDER, onchange: saveText }, saved.text);
    const count = h("span", { class: "hint count" });
    /** What follows from the fields' text. */
    const drawn = () => {
      count.textContent = `${text.value.length} / ${INSTRUCTIONS_MAX}`;
      apply.disabled = !project.value.trim();
    };
    const typed = () => {
      drawn();
      clearTimeout(typing);
      typing = window.setTimeout(saveText, TYPED_MS);
    };
    // A label can reach agents in different folders, so only paths that name a place on their own
    // complete here, as in Send a prompt… to several agents.
    const completion = pathCompletion(text, { rooted: true }, typed);
    stopCompletion = completion.stop;
    text.addEventListener("input", typed);
    project.addEventListener("input", drawn);
    drawn();
    fields = { name, project, text, drawn };
    filter = h("input", { type: "search", placeholder: "Find a session", autocapitalize: "off", spellcheck: "false", oninput: () => drawSessions(currentTree() ?? t) });
    sessionList = h("div", { class: "check-list label-sessions" });
    const form = h(
      "form",
      {
        class: "label-form",
        onsubmit: (e: Event) => {
          e.preventDefault();
          if (label === null) create();
        },
      },
      h(
        "section",
        { class: "card" },
        h("label", { class: "field" }, h("span", null, "Name"), clearable(name)),
        h(
          "label",
          { class: "field" },
          h("span", null, "Project folder"),
          clearable(project),
          projectField.box,
        ),
        label === null ? null : apply,
        h(
          "p",
          { class: "hint" },
          "Applied once when this label is added to a session, overriding its project folder. Empty = no project folder from this label.",
        ),
        h(
          "label",
          { class: "field" },
          h("span", { class: "field-head" }, "Instructions", count),
          clearable(text),
          completion.box,
        ),
        h(
          "p",
          { class: "hint" },
          "Added to the instructions of every agent mobimux starts with this label, without showing in its conversation. An agent already running gets them only when you send them: Put the instructions in the message box, on its session page.",
        ),
        jarvisSwitch?.closest("label"),
      ),
      h(
        "section",
        { class: "card" },
        h("h3", null, "Sessions with this label"),
        rows(t).length > 6 ? clearable(filter) : null,
        sessionList,
      ),
      label === null
        ? h("button", { type: "submit", class: "primary wide" }, "Create label")
        : h(
            "button",
            {
              type: "button",
              class: "wide danger",
              onclick: () =>
                confirmSheet(`Delete the label "${label}"?`, "Its sessions keep running; they just lose the label, and its instructions are gone.", "Delete label", () => {
                  if (!conn.online) return toast("Not connected: nothing was deleted", "error");
                  conn.send({ t: "label_delete", name: label });
                  fields = null;
                  leaveLabelEditor();
                }),
            },
            "Delete label",
          ),
    );
    page.replaceChildren(form);
    drawSessions(t);
    if (label === null) name.focus();
  }

  /** Shows what another device changed, except in a field being typed in or not saved yet. */
  function follow(t: Tree, name: string) {
    if (!fields) return;
    if (jarvisSwitch) jarvisSwitch.checked = t.label_jarvis.includes(name);
    const put = (field: HTMLInputElement | HTMLTextAreaElement, was: string, now: string) => {
      if (document.activeElement === field || field.value.trim() !== was) return was;
      if (now !== was) field.value = now;
      return now;
    };
    saved.project = put(fields.project, saved.project, t.label_projects[name] ?? "");
    saved.text = put(fields.text, saved.text, t.instructions[name] ?? "");
    fields.drawn();
    // Typed while disconnected, and left.
    if (document.activeElement !== fields.text) saveText();
    if (document.activeElement !== fields.project) saveProject();
  }

  const isTicked = (r: Row) => (label === null ? (ticked.get(r.id) ?? false) : r.session.labels.includes(label));

  function tick(r: Row, box: HTMLInputElement) {
    if (label === null) return void ticked.set(r.id, box.checked);
    if (change({ [box.checked ? "add" : "remove"]: [r.pane.key] })) return;
    notSaved();
    box.checked = !box.checked;
  }

  /** What the session list shows, so a tree that changes nothing there leaves it be. */
  let listed = "";
  function drawSessions(t: Tree) {
    if (!sessionList) return;
    const all = rows(t);
    const q = filter?.value.trim().toLowerCase() ?? "";
    const key = JSON.stringify([label, q, t.label_jarvis, !!t.voice, all.map((r) => [r.id, r.pane.key, r.pane.cwd, r.pane.agent?.kind, r.session.labels, r.session.archived, r.session.jarvis_open])]);
    if (key === listed) return;
    listed = key;
    const shown = q ? all.filter((r) => r.session.name.toLowerCase().includes(q) || r.pane.cwd.toLowerCase().includes(q)) : all;
    sessionList.replaceChildren(
      ...shown.map((r) => {
        const box = h("input", {
          type: "checkbox",
          checked: isTicked(r),
          onchange: (e: Event) => tick(r, e.target as HTMLInputElement),
        });
        const others = r.session.labels.filter((l) => l !== label);
        return h(
          "label",
          { class: "check-row label-session" },
          box,
          r.pane.agent ? agentIcon(r.pane.agent.kind) : h("span", { class: "kind" }, r.pane.cmd),
          h(
            "span",
            { class: "label-session-text" },
            h("span", { class: "label-session-name" }, r.pane.agent ? sessionName(r.session) : r.session.name, r.session.archived ? h("span", { class: "hint" }, " · archived") : null),
            h("span", { class: "hint" }, shortPath(r.pane.cwd, t.home)),
            others.length ? h("span", { class: "chips" }, ...others.map((l) => h("span", { class: "chip" }, labelName(l)))) : null,
          ),
        );
      }),
      all.length ? (shown.length ? "" : h("p", { class: "hint" }, "No session matches.")) : h("p", { class: "hint" }, "No sessions are running."),
    );
  }

  function create() {
    const t = currentTree();
    if (!t || !fields || !conn.online) return notSaved();
    const name = fields.name.value.trim();
    const problem = nameProblem(name) ?? (t.labels.includes(name) ? `There is already a label named ${name}` : null);
    if (problem) return toast(problem, "error");
    conn.send({
      t: "label_save",
      from: null,
      name,
      instructions: fields.text.value.trim(),
      project_dir: fields.project.value.trim(),
      jarvis_open: !!jarvisSwitch?.checked,
      add: rows(t).filter(isTicked).map((r) => r.pane.key),
    });
    leaveLabelEditor();
  }

  function render() {
    const t = currentTree();
    if (!t) return void (fields || page.replaceChildren(h("div", { class: "empty" }, "Connecting…")));
    if (label !== null) {
      if (t.labels.includes(label)) seen = true;
      else if (seen || !fields) return gone();
      else return; // Renamed just now: the tree has yet to follow.
    }
    if (!fields) return build(t);
    drawSessions(t);
    if (label !== null) follow(t, label);
  }
  const off = conn.on((m: ServerMsg) => {
    if (m.t === "tree") render();
  });
  const onHide = () => {
    if (document.hidden) flush();
  };
  document.addEventListener("visibilitychange", onHide);
  render();
  return () => {
    flush();
    fields = null;
    off();
    document.removeEventListener("visibilitychange", onHide);
    stopCompletion?.();
    stopProjectCompletion?.();
  };
}
