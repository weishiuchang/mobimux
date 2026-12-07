// Sharing into mobimux: the installed app is a share target, so a screenshot, a file or a link
// shared from another app arrives here. The service worker keeps what was shared in its cache and
// opens #/share, where the user picks an agent; its chat then opens with the text in the message
// box and the files attached.

import { conn } from "./conn";
import { h, shortPath } from "./dom";
import { agentIcon, currentTree } from "./tree";
import type { Pane, ServerMsg } from "./types";

/** Where the service worker keeps what was shared (sw.js says the same). */
const SHARE_CACHE = "mobimux-share";
const SHARE_META = "/shared/meta";

interface Shared {
  text: string;
  files: File[];
}

/** What was shared, handed from the share page to the chat it picked, by pane. */
let handed: { pane: string; shared: Shared } | null = null;

/** What was shared for the chat of `pane`, once. */
export function takeShared(pane: string): Shared | null {
  if (handed?.pane !== pane) return null;
  const { shared } = handed;
  handed = null;
  return shared;
}

/** What the service worker kept from the last share, or null when there is none. */
async function readShared(): Promise<Shared | null> {
  const cache = await caches.open(SHARE_CACHE);
  const meta = await cache.match(SHARE_META);
  if (!meta) return null;
  const m = (await meta.json()) as { text: string; files: { key: string; name: string; type: string }[] };
  const files: File[] = [];
  for (const f of m.files) {
    const res = await cache.match(f.key);
    if (res) files.push(new File([await res.blob()], f.name, { type: f.type }));
  }
  return { text: m.text, files };
}

async function forgetShared() {
  await caches.delete(SHARE_CACHE);
}

/** The share page: what was shared, and the agents to send it to. */
export function shareView(root: HTMLElement): () => void {
  const what = h("section", { class: "card share-what" }, h("p", { class: "hint" }, "Reading what was shared…"));
  const list = h("section", { class: "card share-agents" });
  root.append(
    h(
      "header",
      null,
      h("button", { class: "icon back", title: "Cancel", onclick: () => void forgetShared().then(() => (location.hash = "#/")) }, "‹"),
      h("div", { class: "titles" }, h("div", { class: "title" }, "Share to an agent")),
    ),
    h("div", { class: "page" }, what, list),
  );
  let shared: Shared | null = null;

  function renderWhat() {
    if (!shared) {
      what.replaceChildren(h("p", { class: "hint" }, "Nothing was shared, or it was already sent."));
      return;
    }
    what.replaceChildren(
      ...(shared.text ? [h("p", { class: "share-text" }, shared.text)] : []),
      ...shared.files.map((f) => h("div", { class: "share-file" }, f.type.startsWith("image/") ? h("img", { src: URL.createObjectURL(f), alt: "" }) : null, h("span", null, f.name))),
      h("p", { class: "hint" }, "Pick an agent: its chat opens with this in the message box, ready to send."),
    );
  }

  /** Agents that can be typed to, by name. */
  function renderAgents() {
    const t = currentTree();
    const agents: { pane: Pane; name: string; kind: string }[] = [];
    for (const server of t?.servers ?? []) {
      for (const session of server.sessions) {
        if (session.aside) continue;
        for (const pane of session.windows.flatMap((w) => w.panes)) {
          if (pane.agent) agents.push({ pane, name: session.name, kind: pane.agent.kind });
        }
      }
    }
    agents.sort((a, b) => a.name.localeCompare(b.name, undefined, { numeric: true }));
    list.replaceChildren(
      h("h2", null, "Send to"),
      ...(agents.length
        ? agents.map((a) =>
            h(
              "button",
              { class: "welcome-start", disabled: !shared, onclick: () => pick(a.pane.key) },
              agentIcon(a.kind),
              h("span", { class: "welcome-start-text" }, h("span", { class: "welcome-agent" }, a.name), h("span", { class: "welcome-dir" }, shortPath(a.pane.cwd, t?.home ?? ""))),
              h("span", { class: "welcome-go", "aria-hidden": "true" }, "›"),
            ),
          )
        : [h("p", { class: "hint" }, t ? "No agent is running. Start one from the home page, then share again." : "Connecting…")]),
    );
  }

  function pick(pane: string) {
    if (!shared) return;
    handed = { pane, shared };
    void forgetShared();
    location.hash = `#/chat/${pane}`;
  }

  void readShared().then(
    (s) => {
      shared = s;
      renderWhat();
      renderAgents();
    },
    () => renderWhat(),
  );
  renderAgents();
  const off = conn.on((m: ServerMsg) => {
    if (m.t === "tree") renderAgents();
  });
  return off;
}
