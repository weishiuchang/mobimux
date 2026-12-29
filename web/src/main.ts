// Entry point: routes between the pages by the URL's hash.
//   #/                     the tree
//   #/chat/<pane>[/<sub>]  chat mode for a pane's agent, or one of its subagents
//   #/term/<pane>          terminal mode
//   #/aside/<pane>/<at>    a new aside about the reply at event <at> of a pane's conversation
//   #/status               connection status
//   #/devices              connected devices, now and lately
//   #/connections          the accounts the agents reach through mobimux (see connectionsPage.ts)
//   #/settings             settings
//   #/labels               every label, to create or edit one
//   #/label[/<name>]       the label editor: a new label, or the one named
//   #/share                what another app shared, to send to an agent (see share.ts)
//   #/followups/<id>       a follow-up run's reviewers and post-actions
//   #/servers=<list>       another mobimux handing over the phone's server list (see servers.ts)

import { newAsideView } from "./aside";
import { chatView } from "./chat";
import "./connections";
import { devicesView } from "./devices";
import { followupsView } from "./followups";
import { pruneDrafts } from "./drafts";
import { pruneFiles } from "./filestore";
import { conn } from "./conn";
import { h, toast } from "./dom";
import "./install";
import { labelEditView, labelsView } from "./labelpage";
import "./passkey";
import { syncBadge, watchDefaultNotifications } from "./notifications";
import { nameHere, takeHandoff } from "./servers";
import { settingsView } from "./settings";
import { shareView } from "./share";
import { statusView } from "./status";
import "./style.css";
import "./theme-lcars.css";
import "./theme-8bit.css";
import { textSizeGestures } from "./textsize";
import "./theme";
import { offerFolder, rememberModel, treeView, watchTree } from "./tree";
import { watchForUpdate } from "./update";
import { consumeJarvisCreate } from "./jarvissettings";
import type { ServerMsg } from "./types";

const app = document.getElementById("app")!;
let cleanup: (() => void) | null = null;
let currentHash = "";

function route() {
  const prevHash = currentHash;
  currentHash = location.hash || "#/";
  cleanup?.();
  app.replaceChildren();
  const [, mode, pane, sub] = location.hash.replace(/^#/, "").split("/");
  if (mode === "chat" && pane) {
    app.className = "view-chat";
    cleanup = chatView(app, decodeURIComponent(pane), sub ? decodeURIComponent(sub) : null);
  } else if (mode === "term" && pane) {
    app.className = "view-term";
    // The terminal emulator is most of the app's code: it loads only when a terminal opens.
    let stop: (() => void) | null = null;
    let left = false;
    import("./term")
      .then(({ termView }) => {
        if (!left) stop = termView(app, decodeURIComponent(pane));
      })
      .catch(() => toast("Could not load the terminal. Reload mobimux and try again.", "error"));
    cleanup = () => {
      left = true;
      stop?.();
    };
  } else if (mode === "aside" && pane && sub) {
    app.className = "view-chat";
    cleanup = newAsideView(app, decodeURIComponent(pane), Number(sub));
  } else if (mode === "status") {
    app.className = "view-page";
    cleanup = statusView(app, prevHash && prevHash !== "#/status" ? prevHash : "#/");
  } else if (mode === "devices") {
    app.className = "view-page";
    cleanup = devicesView(app);
  } else if (mode === "connections") {
    app.className = "view-page";
    // Loaded when it opens; the approval sheet and the bar (connections.ts) are on every page.
    let stop: (() => void) | null = null;
    let left = false;
    import("./connectionsPage")
      .then(({ connectionsView }) => {
        if (!left) stop = connectionsView(app);
      })
      .catch(() => toast("Could not load Connections. Reload mobimux and try again.", "error"));
    cleanup = () => {
      left = true;
      stop?.();
    };
  } else if (mode === "jarvis") {
    app.className = "view-jarvis";
    let stop: (() => void) | null = null;
    let left = false;
    import("./jarvis")
      .then(({ jarvisView }) => {
        if (!left) stop = jarvisView(app);
      })
      .catch(() => toast("Could not load Jarvis mode. Reload mobimux and try again.", "error"));
    cleanup = () => {
      left = true;
      stop?.();
    };
  } else if (mode === "share") {
    app.className = "view-page";
    cleanup = shareView(app);
  } else if (mode === "followups" && pane) {
    app.className = "view-page";
    cleanup = followupsView(app, decodeURIComponent(pane));
  } else if (mode === "settings") {
    app.className = "view-page";
    cleanup = settingsView(app);
  } else if (mode === "labels") {
    app.className = "view-page";
    cleanup = labelsView(app);
  } else if (mode === "label") {
    app.className = "view-page";
    cleanup = labelEditView(app, pane ? decodeURIComponent(pane) : null);
  } else {
    app.className = "view-tree";
    cleanup = treeView(app);
  }
}

// Errors in the page show on screen and go to the server's log: a phone has no console to read.
const pageErrors: string[] = [];
function pageError(what: string) {
  toast(`Something went wrong in this page: ${what.split("\n")[0]}`, "error");
  pageErrors.push(`${what} | at ${location.hash || "#/"} | ${navigator.userAgent}`);
  flushPageErrors();
}
function flushPageErrors() {
  if (!conn.online) return;
  for (const text of pageErrors.splice(0)) conn.send({ t: "page_error", text });
}
window.addEventListener("error", (e) => {
  // Chrome reports a resize that took two frames as an error; nothing is wrong.
  if (e.message.startsWith("ResizeObserver loop")) return;
  pageError(e.error instanceof Error && e.error.stack ? e.error.stack : `${e.message} (${e.filename}:${e.lineno}:${e.colno})`);
});
window.addEventListener("unhandledrejection", (e) => pageError(e.reason instanceof Error && e.reason.stack ? e.reason.stack : String(e.reason)));
conn.onStatus(flushPageErrors);

conn.on((m: ServerMsg) => {
  if (m.t === "error") toast(m.text, "error");
  if (m.t === "withdrawn" && m.typed && m.client === conn.client) {
    toast("That message had reached the agent already: your edit goes as a new message that replaces it");
  }
  if (m.t === "resumed") {
    location.hash = `#/chat/${m.pane}`;
  }
  if (m.t === "no_folder") offerFolder(m.dir, m.create);
  if (m.t === "created") {
    if (m.agent !== "aside") rememberModel(m.agent, m.model ?? "");
    if (consumeJarvisCreate(m.pane)) return;
    const to = m.agent === "shell" ? `#/term/${m.pane}` : `#/chat/${m.pane}`;
    // A new aside's page gives way to the aside itself, so back returns to the conversation.
    if (m.agent === "aside") location.replace(to);
    else location.hash = to;
  }
});
let prunedPanes = "";
watchTree((t) => {
  nameHere(t.host);
  const panes = new Set(t.servers.flatMap((s) => s.sessions.flatMap((se) => se.windows.flatMap((w) => w.panes.map((p) => p.key)))));
  pruneDrafts(panes);
  // Opening IndexedDB and walking its keys is only needed when the set of panes changes.
  const key = [...panes].sort().join("\n");
  if (key === prunedPanes) return;
  prunedPanes = key;
  void pruneFiles(panes).catch(() => {});
});
takeHandoff();
// Through the relay, while mobimux's computer is away: say so, and since when. The page connects
// by itself once it is back.
const away = h("div", { class: "away-bar", role: "status", hidden: true });
document.body.append(away);
conn.onAway((since) => {
  away.hidden = since === undefined;
  const when = since ? ` since ${new Date(since * 1000).toLocaleString([], { dateStyle: "medium", timeStyle: "short" })}` : "";
  away.textContent = since === undefined ? "" : `mobimux's computer is away${when}. This page connects when it is back.`;
});
window.addEventListener("hashchange", route);
watchDefaultNotifications();
conn.start();
watchForUpdate();
// The app icon's badge counts the notifications on screen: those the system cleared while
// mobimux was away come off it when it is back in view.
void syncBadge();
document.addEventListener("visibilitychange", () => {
  if (document.visibilityState === "visible") void syncBadge();
});
conn.watchWake();
textSizeGestures();
route();

if ("serviceWorker" in navigator && window.isSecureContext) {
  navigator.serviceWorker.register("/sw.js").catch(() => {});
  // A tapped notification opens its chat in this window. Before showing one, the service worker
  // asks what this window shows.
  navigator.serviceWorker.addEventListener("message", (e: MessageEvent) => {
    const m = e.data as { t?: string; url?: string } | null;
    if (m?.t === "route") return e.ports[0]?.postMessage(location.hash);
    if (m?.t !== "open" || typeof m.url !== "string") return;
    const url = new URL(m.url, location.origin);
    if (url.origin === location.origin) location.hash = url.hash || "#/";
  });
}
