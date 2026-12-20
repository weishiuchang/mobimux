// Connections (#/connections): the owner's accounts elsewhere that the agents on mobimux's
// machine reach through its MCP server (see MCP.md), with their sign-ins, grants and log. Loaded
// only when it opens; what every page needs is in connections.ts.

import { ask, askState, CLASSES, className, gatewayBrief, onGatewayBrief, signInAt, unlockConnections } from "./connections";
import { clearable, copyField, h, toast } from "./dom";
import { askText, confirmSheet, openSheet } from "./sheet";
import type { GatewayAgent, GatewayAnswer, GatewayConnection, GatewayEntry, GatewayState, Grant } from "./types";

const GRANTS: { id: Grant; name: string }[] = [
  { id: "allowed", name: "Allowed" },
  { id: "ask", name: "Ask me" },
  { id: "denied", name: "Denied" },
];
/** Calls the log shows at first, and how many more each Show older adds (the log keeps 1000). */
const LOG_FIRST = 50;
const LOG_MORE = 100;

/** A Google name for the redirect address: Google takes no `.local` name nor a bare address. */
function publicName(): boolean {
  const host = location.hostname;
  return !host.endsWith(".local") && !/^[\d.]+$/.test(host) && !host.includes(":");
}

function select<T extends string>(label: string, value: T, options: { id: T; name: string }[], change: (v: T) => void): HTMLElement {
  return h(
    "label",
    { class: "pick-row" },
    h("span", null, label),
    h(
      "select",
      { onchange: (e: Event) => change((e.target as HTMLSelectElement).value as T) },
      ...options.map((o) => h("option", { value: o.id, selected: o.id === value }, o.name)),
    ),
  );
}

function when(secs: number): string {
  const d = new Date(secs * 1000);
  const time = d.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });
  return d.toDateString() === new Date().toDateString() ? time : `${d.toLocaleDateString(undefined, { day: "numeric", month: "short" })} ${time}`;
}

export function connectionsView(root: HTMLElement): () => void {
  const header = h(
    "header",
    null,
    h("button", { class: "icon back", title: "Back", onclick: () => (location.hash = "#/settings") }, "‹"),
    h("div", { class: "titles" }, h("div", { class: "title" }, "Connections")),
  );
  const body = h("div", { class: "page" }, h("p", { class: "hint" }, "Asking the server…"));
  root.append(header, body);
  let state: GatewayState | null = null;
  // The log, once the owner asks for it: the newest `logLimit` calls, read again whenever one is
  // logged, redrawing only its own card.
  let log: { entries: GatewayEntry[]; total: number } | null = null;
  let logLimit = LOG_FIRST;
  let logCalls = -1;
  let logReading = false;
  let logShown: HTMLElement = h("section");
  let stopped = false;
  let busy = false;

  /** Runs one change, then shows the state it leaves; an error shows as a toast. */
  async function run(work: () => Promise<GatewayAnswer | void>) {
    if (busy) return;
    busy = true;
    try {
      const r = await work();
      if (r?.t === "gateway") show(r);
    } catch (e) {
      toast(e instanceof Error ? e.message : String(e), "error");
    } finally {
      busy = false;
    }
  }
  const change = (req: object, ms?: number) => void run(() => ask(req, ms));

  function show(s: GatewayState) {
    if (stopped) return;
    state = s;
    logShown = logCard();
    body.replaceChildren(vaultCard(s), agentsCard(s), ...s.connections.map((c) => connectionCard(s, c)), addCard(s), logShown);
  }

  function vaultCard(s: GatewayState): HTMLElement {
    const card = h("section", { class: "card" }, h("h3", null, "Your passkey's lock"));
    const unlock = (label: string) =>
      h("button", { class: "primary wide", onclick: () => void run(async () => (await unlockConnections(), ask({ op: "state" }))) }, label);
    if (s.vault === "missing") {
      card.append(
        h("p", { class: "hint" }, "Sign-ins are kept sealed under a secret only your passkey gives, so nobody who copies mobimux's files can use them. Turn this on first."),
        unlock("Turn on"),
      );
    } else if (s.vault === "locked") {
      card.append(
        h("p", { class: "hint" }, "Locked since mobimux started. Agents' calls wait until it opens: unlocking mobimux with your passkey opens it too."),
        unlock("Unlock"),
      );
    } else {
      card.append(h("p", { class: "hint" }, "Open. It locks again when mobimux restarts."));
      if (!s.unlocks_here) {
        card.append(h("p", { class: "hint" }, "This device's passkey does not open it yet."), unlock("Let this passkey open it too"));
      }
    }
    return card;
  }

  function agentRow(a: GatewayAgent): HTMLElement {
    const own = a.servers?.length ? `Its own MCP servers: ${a.servers.join(", ")}.` : a.servers ? "No MCP servers of its own." : "";
    const status = !a.installed ? "not on this machine" : a.registered ? "added" : "not added";
    const add = () =>
      confirmSheet(
        `Add mobimux to ${a.id}?`,
        `This adds an MCP server named mobimux to ${a.id}'s own settings, for every folder on this machine. Its sessions started from now on see the connections offered to it, and nothing else in its settings changes.`,
        "Add",
        () => change({ op: "register", agent: a.id }, 180_000),
        false,
      );
    const remove = () =>
      confirmSheet(`Remove mobimux from ${a.id}?`, `Its sessions started from now on no longer see your connections.`, "Remove", () =>
        change({ op: "unregister", agent: a.id }, 180_000),
      );
    return h(
      "div",
      { class: "device-row" },
      h("div", { class: "device-head" }, h("span", { class: "device-name" }, a.id), h("span", { class: `state${a.registered ? " unread" : ""}` }, status)),
      own ? h("div", { class: "device-line hint" }, own) : null,
      a.error ? h("div", { class: "device-line hint" }, `Could not list its servers: ${a.error}`) : null,
      a.installed ? h("button", { onclick: a.registered ? remove : add }, a.registered ? "Remove mobimux" : "Add mobimux") : null,
    );
  }

  function agentsCard(s: GatewayState): HTMLElement {
    const checked = s.agents.map((a) => a.checked ?? 0).reduce((a, b) => Math.max(a, b), 0);
    return h(
      "section",
      { class: "card" },
      h("h3", null, "Agents"),
      h("p", { class: "hint" }, "The agents on this machine reach your connections through mobimux once it is added to them. A connection an agent already has its own way to is not offered to it."),
      ...s.agents.map(agentRow),
      h(
        "button",
        { onclick: () => change({ op: "routes" }, 180_000) },
        checked ? `Check again (checked ${when(checked)})` : "Check their servers",
      ),
    );
  }

  function connectionCard(s: GatewayState, c: GatewayConnection): HTMLElement {
    const account = s.accounts.find((a) => a.id === c.account) ?? null;
    const where = c.upstream.kind === "google_drive" ? "Google Drive" : new URL(c.upstream.url).host;
    const signIn = () => void run(async () => signInAt(await ask({ op: "sign_in", account: account?.id }, 60_000)));
    const offers = c.agents.map((o) => {
      const auto = o.own ? `Automatic: off, it has ${o.own}` : "Automatic: on";
      const value = o.chosen === null ? "auto" : o.chosen ? "on" : "off";
      return select(o.agent, value, [{ id: "auto", name: auto }, { id: "on", name: "On" }, { id: "off", name: "Off" }], (v) =>
        change({ op: "offer", connection: c.name, agent: o.agent, on: v === "auto" ? null : v === "on" }),
      );
    });
    const tools = h(
      "details",
      { class: "gateway-tools" },
      h("summary", null, c.tools_error ? "Tools: could not list them" : `${c.tools.length} tools`),
      c.tools_error ? h("p", { class: "hint" }, c.tools_error) : null,
      ...c.tools.map((t) =>
        select(
          t.title ? `${t.title} (${t.name})` : t.name,
          t.auto ? "auto" : t.class,
          [{ id: "auto", name: `Automatic: ${className(t.class)}` }, ...CLASSES.map((x) => ({ id: x.id, name: x.name }))],
          (v) => change({ op: "class", connection: c.name, tool: t.name, class: v === "auto" ? null : v }),
        ),
      ),
      c.upstream.kind === "remote" ? h("button", { onclick: () => change({ op: "reload", connection: c.name }) }, "List its tools again") : null,
    );
    return h(
      "section",
      { class: "card" },
      h("h3", null, c.name, h("span", { class: "chip" }, where)),
      h("p", { class: "hint" }, c.description || "No description: agents see this, so say what it holds."),
      account
        ? h(
            "div",
            { class: "device-line" },
            account.signed_in ? `Signed in${account.email ? ` as ${account.email}` : ""}` : "Not signed in",
          )
        : null,
      account?.problem ? h("p", { class: "hint gateway-problem" }, account.problem) : null,
      account && (!account.signed_in || account.problem) ? h("button", { class: "primary", onclick: signIn }, "Sign in") : null,
      h("h4", null, "What agents may do"),
      ...CLASSES.map((cl) =>
        select(`${cl.name} · ${cl.hint}`, c.grants[cl.id], GRANTS, (g) => change({ op: "grant", connection: c.name, class: cl.id, grant: g })),
      ),
      h("h4", null, "Offered to"),
      ...offers,
      tools,
      h(
        "div",
        { class: "copy-actions" },
        h("button", { onclick: () => askText("Description", "What agents read about it", c.description, (d) => change({ op: "describe", connection: c.name, description: d })) }, "Describe"),
        h(
          "button",
          {
            onclick: () =>
              confirmSheet(`Remove ${c.name}?`, "Agents lose it at once. A sign-in no other connection uses is revoked.", "Remove", () =>
                change({ op: "remove", connection: c.name }),
              ),
          },
          "Remove",
        ),
      ),
    );
  }

  function googleSheet() {
    const redirect = `${location.origin}${state?.callback ?? "/oauth/callback"}`;
    const clientId = h("input", { type: "text", autocapitalize: "off", spellcheck: "false", placeholder: "….apps.googleusercontent.com" });
    const secret = h("input", { type: "password", autocomplete: "off", spellcheck: "false" });
    const gmail = h("input", { type: "checkbox", checked: true });
    const gmailName = h("input", { type: "text", value: "gmail", autocapitalize: "off", spellcheck: "false" });
    const drive = h("input", { type: "checkbox", checked: true });
    const driveName = h("input", { type: "text", value: "drive", autocapitalize: "off", spellcheck: "false" });
    const follow = (box: HTMLInputElement, name: HTMLInputElement) => {
      const set = () => (name.disabled = !box.checked);
      box.addEventListener("change", set);
      set();
    };
    follow(gmail, gmailName);
    follow(drive, driveName);
    const ok = publicName();
    const close = openSheet(
      h("h2", null, "Add a Google account"),
      h("p", { class: "hint" }, "mobimux signs in with an OAuth client of your own, made once in your Google account. Agents never see the sign-in."),
      h(
        "ol",
        { class: "gateway-steps" },
        h(
          "li",
          null,
          "On Google's Personal mode page, make a Web application client, with “Use this client for an AI-powered agent” ticked: ",
          h("a", { href: "https://console.cloud.google.com/auth/overview/personal", target: "_blank", rel: "noopener noreferrer" }, "console.cloud.google.com/auth/overview/personal"),
        ),
        h("li", null, "Give it this redirect URI:", copyField("Redirect URI", redirect, false)),
        h(
          "li",
          null,
          "In the same project, enable the Gmail API, the Gmail MCP API and the Google Drive API: ",
          h("a", { href: "https://console.cloud.google.com/apis/library", target: "_blank", rel: "noopener noreferrer" }, "console.cloud.google.com/apis/library"),
        ),
        h("li", null, "Paste the client's ID and secret here."),
      ),
      ok ? null : h("p", { class: "hint gateway-problem" }, "Google takes only a public name: open mobimux at its tailnet name (….ts.net) to add a Google account."),
      h("label", null, "Client ID", clearable(clientId)),
      h("label", null, "Client secret", clearable(secret)),
      h("label", { class: "check-row" }, gmail, "Gmail"),
      h("label", null, "Its name, for the agents", clearable(gmailName)),
      h("label", { class: "check-row" }, drive, "Google Drive"),
      h("label", null, "Its name, for the agents", clearable(driveName)),
      h(
        "div",
        { class: "sheet-actions" },
        h("button", { onclick: () => close() }, "Cancel"),
        h(
          "button",
          {
            class: "primary",
            disabled: !ok,
            onclick: () =>
              void run(async () => {
                const r = await ask(
                  {
                    op: "add_google",
                    client_id: clientId.value,
                    client_secret: secret.value,
                    gmail: gmail.checked ? { name: gmailName.value.trim(), description: "The owner's personal Gmail." } : null,
                    drive: drive.checked ? { name: driveName.value.trim(), description: "The owner's personal Google Drive, all of it: use these tools for changes that other Drive tools refuse." } : null,
                  },
                  60_000,
                );
                await close();
                signInAt(r);
              }),
          },
          "Sign in with Google",
        ),
      ),
    );
  }

  function remoteSheet() {
    const name = h("input", { type: "text", autocapitalize: "off", spellcheck: "false", placeholder: "docs" });
    const description = h("input", { type: "text", placeholder: "What it holds, for the agents" });
    const url = h("input", { type: "url", autocapitalize: "off", spellcheck: "false", placeholder: "https://example.com/mcp" });
    const clientId = h("input", { type: "text", autocapitalize: "off", spellcheck: "false" });
    const secret = h("input", { type: "password", autocomplete: "off" });
    const close = openSheet(
      h("h2", null, "Add an MCP server"),
      h("p", { class: "hint" }, "A remote MCP server (streamable HTTP). When it needs a sign-in, mobimux registers itself with it and you sign in next."),
      h("label", null, "Name (lowercase letters and digits)", clearable(name)),
      h("label", null, "Description", clearable(description)),
      h("label", null, "Address", clearable(url)),
      h(
        "details",
        null,
        h("summary", null, "A client from the server's owner"),
        h("p", { class: "hint" }, "Only for a server that takes no new clients."),
        h("label", null, "Client ID", clearable(clientId)),
        h("label", null, "Client secret", clearable(secret)),
      ),
      h(
        "div",
        { class: "sheet-actions" },
        h("button", { onclick: () => close() }, "Cancel"),
        h(
          "button",
          {
            class: "primary",
            onclick: () =>
              void run(async () => {
                const r = await ask(
                  {
                    op: "add_remote",
                    name: name.value.trim(),
                    description: description.value,
                    url: url.value.trim(),
                    client_id: clientId.value || null,
                    client_secret: secret.value || null,
                  },
                  60_000,
                );
                await close();
                if (r.t === "gateway_sign_in") signInAt(r);
                return r;
              }),
          },
          "Add",
        ),
      ),
    );
  }

  function addCard(s: GatewayState): HTMLElement {
    const open = s.vault === "open";
    return h(
      "section",
      { class: "card" },
      h("h3", null, "Add"),
      open ? null : h("p", { class: "hint" }, "Unlock with your passkey first."),
      h("button", { class: "wide", disabled: !open, onclick: googleSheet }, "Google account (Gmail, Drive)"),
      h("button", { class: "wide", disabled: !open, onclick: remoteSheet }, "Another MCP server"),
    );
  }

  /** Reads the newest `logLimit` calls and redraws the log's card. */
  async function readLog() {
    if (logReading) return;
    logReading = true;
    logCalls = gatewayBrief()?.calls ?? logCalls;
    let r: GatewayAnswer;
    try {
      r = await ask({ op: "log", limit: logLimit });
    } finally {
      logReading = false;
    }
    if (r.t !== "gateway_log" || stopped) return;
    log = { entries: r.entries, total: r.total };
    const card = logCard();
    logShown.replaceWith(card);
    logShown = card;
  }

  function logCard(): HTMLElement {
    const card = h("section", { class: "card" }, h("h3", null, "Recent calls"));
    if (log === null) {
      card.append(
        h("p", { class: "hint" }, "Every call an agent made, with its outcome: never what it read or sent."),
        h("button", { onclick: () => void run(readLog) }, "Show"),
      );
      return card;
    }
    if (!log.entries.length) card.append(h("p", { class: "hint" }, "No calls yet."));
    for (const e of log.entries) {
      card.append(
        h(
          "div",
          { class: "device-row" },
          h(
            "div",
            { class: "device-head" },
            h("span", { class: "device-name" }, `${e.connection} ${e.tool}`),
            h("span", { class: `state${e.outcome === "ok" ? "" : " alert"}` }, e.outcome),
            h("span", { class: "device-time" }, when(e.at)),
          ),
          h("div", { class: "device-line hint" }, [e.session ? `${e.agent} in ${e.session}` : e.agent, e.class ? className(e.class) : null, `${e.ms} ms`, ...e.ids].filter(Boolean).join(" · ")),
        ),
      );
    }
    if (log.total > log.entries.length) {
      card.append(
        h(
          "button",
          {
            onclick: () =>
              void run(async () => {
                logLimit += LOG_MORE;
                await readLog();
              }),
          },
          "Show older",
        ),
      );
    }
    return card;
  }

  // Opens once this page is in (only then does the brief come), and shows the state again
  // whenever the gateway changes. Generations start again from 0 when mobimux restarts.
  let asked = -1;
  let starting = false;
  const start = () => {
    if (starting) return;
    starting = true;
    void askState({ op: "open" })
      .then(show)
      .catch((e: Error) => body.replaceChildren(h("p", { class: "hint" }, e.message)))
      .finally(() => (starting = false));
  };
  const refresh = () => {
    const b = gatewayBrief();
    if (!b) return;
    if (!state) return start();
    if (log && b.calls !== logCalls) void readLog().catch(() => {});
    if (b.generation === state.generation || b.generation === asked || busy) return;
    asked = b.generation;
    void ask({ op: "state" })
      .then((r) => r.t === "gateway" && show(r))
      .catch(() => {});
  };
  const offBrief = onGatewayBrief(refresh);
  refresh();
  return () => {
    stopped = true;
    offBrief();
  };
}
