// The label pages, from the drawer and the label chips: every label with its sessions and
// instructions (#/labels), and the editor that creates or changes one whole (#/label[/<name>]):
// its name, the instructions agents started with it get, and which sessions have it.

import { conn } from "./conn";
import { clearable, h, shortPath, toast } from "./dom";
import { editLabel, leaveLabelEditor } from "./labels";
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
    const key = JSON.stringify([t?.labels, t?.instructions, t?.label_projects, t && rows(t).map((r) => [r.id, r.session.labels])]);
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
                  h("span", { class: "label-name" }, "🏷 ", l),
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

/** The label editor: a new label (`label` null) or an existing one. Saving sends the name, the
 * instructions and the sessions ticked or unticked in one change. */
export function labelEditView(root: HTMLElement, label: string | null): () => void {
  const page = h("div", { class: "page" });
  root.append(header(label === null ? "New label" : "Edit label", () => leaveLabelEditor()), page);
  /** Ticks the user changed, by session id: kept as the tree updates under them. */
  const ticked = new Map<string, boolean>();
  let built = false;
  let sessionList: HTMLElement | null = null;
  let filter: HTMLInputElement | null = null;
  let stopCompletion: (() => void) | null = null;
  let stopProjectCompletion: (() => void) | null = null;

  function build(t: Tree) {
    if (label !== null && !t.labels.includes(label)) {
      page.replaceChildren(h("p", { class: "hint" }, `There is no label named ${label} any more.`), h("a", { class: "button wide", href: "#/labels" }, "All labels"));
      return;
    }
    built = true;
    const name = h("input", { type: "text", value: label ?? "", maxlength: NAME_MAX, placeholder: "api, urgent, personal…", autocapitalize: "off", spellcheck: "false", required: true });
    const projectField = projectFolderInput(
      label === null ? "" : (t.label_projects[label] ?? ""),
      () => {
        apply.disabled = label === null || !project.value.trim();
      },
    );
    const project = projectField.input;
    stopProjectCompletion = projectField.stop;
    const apply = h(
      "button",
      {
        type: "button",
        disabled: label === null || !project.value.trim(),
        onclick: () => {
          if (label === null) return;
          conn.send({ t: "label_apply", name: label, project_dir: project.value.trim() });
          toast("Project folder applied to sessions with this label");
        },
      },
      "Apply to sessions",
    ) as HTMLButtonElement;
    project.addEventListener("input", () => {
      apply.disabled = label === null || !project.value.trim();
    });
    const text = h("textarea", { class: "instructions", rows: 8, maxlength: INSTRUCTIONS_MAX, placeholder: PLACEHOLDER }, label === null ? "" : (t.instructions[label] ?? ""));
    const count = h("span", { class: "hint count" });
    const counted = () => (count.textContent = `${text.value.length} / ${INSTRUCTIONS_MAX}`);
    // A label can reach agents in different folders, so only paths that name a place on their own
    // complete here, as in Send a prompt… to several agents.
    const completion = pathCompletion(text, { rooted: true }, counted);
    stopCompletion = completion.stop;
    text.addEventListener("input", counted);
    counted();
    filter = h("input", { type: "search", placeholder: "Find a session", autocapitalize: "off", spellcheck: "false", oninput: () => drawSessions(currentTree() ?? t) });
    sessionList = h("div", { class: "check-list label-sessions" });
    const form = h(
      "form",
      {
        class: "label-form",
        onsubmit: (e: Event) => {
          e.preventDefault();
          save(name.value.trim(), text.value.trim(), project.value.trim());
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
      ),
      h(
        "section",
        { class: "card" },
        h("h3", null, "Sessions with this label"),
        rows(t).length > 6 ? clearable(filter) : null,
        sessionList,
      ),
      h(
        "div",
        { class: "label-form-actions" },
        h("button", { type: "button", onclick: () => leaveLabelEditor() }, "Cancel"),
        h("button", { type: "submit", class: "primary" }, label === null ? "Create label" : "Save"),
      ),
      label === null
        ? null
        : h(
            "button",
            {
              type: "button",
              class: "wide danger",
              onclick: () =>
                confirmSheet(`Delete the label "${label}"?`, "Its sessions keep running; they just lose the label, and its instructions are gone.", "Delete label", () => {
                  conn.send({ t: "label_delete", name: label });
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

  /** Whether a session is ticked: as the user left it, else as it is. */
  const isTicked = (r: Row) => ticked.get(r.id) ?? (label !== null && r.session.labels.includes(label));

  /** What the session list shows, so a tree that changes nothing there leaves it be. */
  let listed = "";
  function drawSessions(t: Tree) {
    if (!sessionList) return;
    const all = rows(t);
    const q = filter?.value.trim().toLowerCase() ?? "";
    const key = JSON.stringify([q, all.map((r) => [r.id, r.pane.key, r.pane.cwd, r.pane.agent?.kind, r.session.labels, r.session.archived])]);
    if (key === listed) return;
    listed = key;
    const shown = q ? all.filter((r) => r.session.name.toLowerCase().includes(q) || r.pane.cwd.toLowerCase().includes(q)) : all;
    sessionList.replaceChildren(
      ...shown.map((r) => {
        const box = h("input", {
          type: "checkbox",
          checked: isTicked(r),
          onchange: (e: Event) => ticked.set(r.id, (e.target as HTMLInputElement).checked),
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
            h("span", { class: "label-session-name" }, r.session.name, r.session.archived ? h("span", { class: "hint" }, " · archived") : null),
            h("span", { class: "hint" }, shortPath(r.pane.cwd, t.home)),
            others.length ? h("span", { class: "chips" }, ...others.map((l) => h("span", { class: "chip" }, l))) : null,
          ),
        );
      }),
      all.length ? (shown.length ? "" : h("p", { class: "hint" }, "No session matches.")) : h("p", { class: "hint" }, "No sessions are running."),
    );
  }

  function save(name: string, instructions: string, project_dir: string) {
    const t = currentTree();
    if (!t || !conn.online) return toast("Not connected: nothing was saved", "error");
    if (!name) return toast("Give the label a name", "error");
    if (/[\u0000-\u001f\u007f]/.test(name)) return toast("A label's name cannot hold control characters", "error");
    const taken = name !== label && t.labels.includes(name);
    if (taken && label === null) return toast(`There is already a label named ${name}`, "error");
    const add: string[] = [];
    const remove: string[] = [];
    for (const r of rows(t)) {
      const had = label !== null && r.session.labels.includes(label);
      const want = isTicked(r);
      if (want && !had) add.push(r.pane.key);
      if (!want && had) remove.push(r.pane.key);
    }
    const send = () => {
      conn.send({ t: "label_save", from: label, name, instructions, project_dir, add, remove });
      leaveLabelEditor();
    };
    if (taken)
      confirmSheet(
        `Merge into "${name}"?`,
        `There is already a label named ${name}. Its sessions and those of ${label} share it, with the instructions here.`,
        "Merge labels",
        send,
      );
    else send();
  }

  function render() {
    const t = currentTree();
    if (!t) return void (built || page.replaceChildren(h("div", { class: "empty" }, "Connecting…")));
    if (!built) build(t);
    else drawSessions(t);
  }
  const off = conn.on((m: ServerMsg) => {
    if (m.t === "tree") render();
  });
  render();
  return () => {
    off();
    stopCompletion?.();
    stopProjectCompletion?.();
  };
}
