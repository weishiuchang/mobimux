// Explicit recovery from the private topology journal. The server revalidates every transcript and
// every selected session; this popup only chooses a snapshot, names and ordinary sessions.

import { conn } from "./conn";
import { clearable, h, shortPath, toast } from "./dom";
import { confirmSheet, openSheet } from "./sheet";
import { currentTree } from "./tree";
import type { RecoverySession, RecoverySnapshot, ServerMsg } from "./types";

function sessionCount(snapshot: RecoverySnapshot): number {
  let count = 0;
  for (const server of snapshot.servers) {
    for (const session of server.sessions) {
      if (!session.aside) count += 1;
    }
  }
  return count;
}

function liveTranscripts(): Set<string> {
  const paths = new Set<string>();
  for (const server of currentTree()?.servers ?? []) {
    for (const session of server.sessions) {
      for (const window of session.windows) {
        for (const pane of window.panes) if (pane.agent?.transcript) paths.add(pane.agent.transcript);
      }
    }
  }
  for (const outside of currentTree()?.outside ?? []) if (outside.agent.transcript) paths.add(outside.agent.transcript);
  return paths;
}

export function openRecovery() {
  const backup = h("button", { class: "recovery-backup", type: "button" }, "Backup now") as HTMLButtonElement;
  const resetBackup = () => {
    backup.disabled = false;
    backup.textContent = "Backup now";
  };
  backup.addEventListener("click", () => {
    if (!conn.online) return toast("Offline — cannot back up right now", "error");
    backup.disabled = true;
    backup.textContent = "Backing up…";
    conn.send({ t: "recovery_backup" });
  });
  const content = h("div", null, h("p", { class: "hint" }, "Loading snapshots…"));
  const close = openSheet(
    h("div", { class: "recovery-head" }, h("h2", null, "Session recovery"), backup),
    h("p", { class: "hint" }, "Choose a snapshot. Asides are never restored; saved shells reopen as plain shells in their folders."),
    content,
  );
  const off = conn.on((m: ServerMsg) => {
    if (m.t === "hello") {
      resetBackup();
      conn.send({ t: "recovery_list" });
      return;
    }
    if (m.t === "recovery_list") draw(m.snapshots);
    if (m.t === "recovery_backed_up") {
      resetBackup();
      if (m.error) {
        toast(m.error, "error");
        if (m.snapshots.length) draw(m.snapshots);
      } else {
        draw(m.snapshots);
        toast(m.saved ? "Backup saved" : "Backup is already up to date");
      }
      return;
    }
    if (m.t !== "recovered") return;
    const errors = m.outcomes.filter((o) => o.error);
    for (const outcome of errors) toast(`${outcome.name}: ${outcome.error}`, "error");
    const first = m.outcomes.find((o) => o.pane);
    if (first?.pane) location.hash = `#/${first.terminal ? "term" : "chat"}/${first.pane}`;
    else {
      if (!errors.length) toast("Nothing needed restoring");
      const btn = content.querySelector<HTMLButtonElement>(".sheet-actions .primary");
      if (btn) btn.disabled = false;
    }
  });
  void close.done.then(off);
  conn.send({ t: "recovery_list" });

  function draw(snapshots: RecoverySnapshot[]) {
    content.replaceChildren();
    if (!snapshots.length) {
      content.append(
        h("p", { class: "empty" }, "No non-empty recovery snapshots have been recorded yet."),
        h("div", { class: "sheet-actions" }, h("button", { onclick: () => close() }, "Close")),
      );
      return;
    }
    let selected = snapshots[snapshots.length - 1];
    const timeline = h("select", { class: "recovery-snapshot", "aria-label": "Snapshot" }) as HTMLSelectElement;
    for (const snapshot of [...snapshots].reverse()) {
      const count = sessionCount(snapshot);
      const when = new Date(snapshot.at * 1000).toLocaleString(undefined, { dateStyle: "short", timeStyle: "short" });
      timeline.append(
        h(
          "option",
          { value: String(snapshot.at) },
          `${when} · ${count} session${count === 1 ? "" : "s"}`,
        ),
      );
    }
    const sessionsBox = h("div", { class: "recovery-sessions" });
    const restore = h("button", { class: "primary" }, "Recover selected");
    timeline.addEventListener("change", () => {
      selected = snapshots.find((s) => s.at === Number(timeline.value)) ?? selected;
      sessions();
    });
    restore.addEventListener("click", () => {
      const choices = [...sessionsBox.querySelectorAll<HTMLElement>("[data-recovery-session]")].flatMap((row) => {
        const checkbox = row.querySelector<HTMLInputElement>("input[type=checkbox]")!;
        if (!checkbox.checked) return [];
        const name = row.querySelector<HTMLInputElement>("input[type=text]")!.value.trim();
        return [{ server: row.dataset.server ?? "", name: row.dataset.name ?? "", new_name: name }];
      });
      if (!choices.length) return toast("Select at least one session", "error");
      const names = choices.map((c) => c.new_name || c.name);
      const shown = names.length <= 4 ? names.join(", ") : `${names.slice(0, 4).join(", ")} and ${names.length - 4} more`;
      confirmSheet(
        `Recover ${choices.length} session${choices.length === 1 ? "" : "s"}?`,
        `Restore ${shown} from this snapshot?`,
        "Recover",
        () => {
          restore.disabled = true;
          conn.send({ t: "recover", at: selected.at, choices });
        },
        false,
      );
    });
    const sessions = () => {
      restore.disabled = false;
      const live = liveTranscripts();
      const rows: HTMLElement[] = [];
      for (const server of selected.servers) {
        for (const session of server.sessions) {
          if (session.aside) continue;
          rows.push(sessionRow(server.name, session, live));
        }
      }
      sessionsBox.replaceChildren(...(rows.length ? rows : [h("p", { class: "hint" }, "No restorable sessions in this snapshot.")]));
    };
    content.append(
      h("label", null, "Snapshot", timeline),
      sessionsBox,
      h("div", { class: "sheet-actions" }, h("button", { onclick: () => close() }, "Cancel"), restore),
    );
    sessions();
  }
}

function sessionRow(server: string, session: RecoverySession, live: Set<string>): HTMLElement {
  const collision = currentTree()?.servers.some((s) => s.name === server && s.sessions.some((saved) => saved.name === session.name));
  const checkbox = h("input", {
    type: "checkbox",
    class: "recovery-check",
    checked: !session.reviewer,
    "aria-label": `Recover ${session.name}`,
  }) as HTMLInputElement;
  const name = h("input", {
    type: "text",
    class: "recovery-name",
    value: collision ? `${session.name}-restored` : session.name,
    "aria-label": `Session name for ${session.name}`,
  }) as HTMLInputElement;
  const metaParts: string[] = [];
  if (server !== "default") metaParts.push(`tmux: ${server}`);
  if (session.reviewer) metaParts.push("reviewer · off by default");
  const meta = metaParts.length ? h("div", { class: "recovery-meta hint" }, metaParts.join(" · ")) : null;
  const windows = session.windows.map((window) =>
    h(
      "details",
      { class: "recovery-window" },
      h("summary", null, `Window ${window.index}: ${window.name} · ${window.panes.length} pane${window.panes.length === 1 ? "" : "s"}`),
      ...window.panes.map((pane) => {
        const running = !!pane.agent && live.has(pane.agent.transcript);
        return h(
          "div",
          { class: "recovery-pane" },
          h("span", null, `Pane ${pane.index}: ${pane.agent ? `${pane.agent.agent_id}${pane.agent.model ? ` · ${pane.agent.model}` : ""}` : "Plain shell"}`),
          running ? h("span", { class: "state idle" }, "Already running") : null,
          h("div", { class: "hint" }, shortPath(pane.cwd, currentTree()?.home ?? "")),
        );
      }),
    ),
  );
  const card = h(
    "section",
    {
      class: `recovery-session${checkbox.checked ? "" : " off"}`,
      "data-recovery-session": true,
      "data-server": server,
      "data-name": session.name,
    },
    h("div", { class: "recovery-row" }, checkbox, clearable(name)),
    meta,
    ...windows,
  );
  checkbox.addEventListener("change", () => card.classList.toggle("off", !checkbox.checked));
  return card;
}
