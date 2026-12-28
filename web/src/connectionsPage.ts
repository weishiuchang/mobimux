// Connections (#/connections): the owner's accounts elsewhere that the agents on mobimux's
// machine reach through its MCP server (see MCP.md), with their sign-ins, grants and log. Loaded
// only when it opens; what every page needs is in connections.ts.

import { ask, askState, CLASSES, className, gatewayBrief, onGatewayBrief, signInAt, unlockConnections } from "./connections";
import { clearable, copyField, h, toast } from "./dom";
import { askText, confirmSheet, openSheet } from "./sheet";
import type { GatewayAccount, GatewayAgent, GatewayAnswer, GatewayConnection, GatewayEntry, GatewayState, Grant, ToolClass } from "./types";

const GRANTS: { id: Grant; name: string }[] = [
  { id: "allowed", name: "Allowed" },
  { id: "ask", name: "Ask me" },
  { id: "denied", name: "Denied" },
];
/** The longest group name Alarm Sync keeps, in characters (not UTF-16 units, as `maxlength` counts). */
const ALARM_GROUP_MAX = 32;
/** Calls the log shows at first, and how many more each Show older adds (the log keeps 1000). */
const LOG_FIRST = 50;
const LOG_MORE = 100;

type GoogleServiceKey = "gmail" | "drive" | "calendar" | "docs";

interface GoogleServiceDef {
  key: GoogleServiceKey;
  label: string;
  shortLabel: string;
  defaultName: string;
  description: string;
  /** What each class of its tools covers, in the service's own terms. */
  hints: Record<ToolClass, string>;
  matches: (u: GatewayConnection["upstream"]) => boolean;
}

function sameUrl(a: string, b: string): boolean {
  const norm = (s: string) => {
    try {
      const u = new URL(s.trim());
      return `${u.protocol}//${u.host.toLowerCase()}${u.pathname.replace(/\/+$/, "")}`;
    } catch {
      return s.trim().replace(/\/+$/, "").toLowerCase();
    }
  };
  return norm(a) === norm(b);
}

const GOOGLE_SERVICES: GoogleServiceDef[] = [
  {
    key: "gmail",
    label: "Gmail",
    shortLabel: "Gmail",
    defaultName: "gmail",
    description: "The owner's personal Gmail.",
    hints: { read: "Search and read mail.", write: "Label, draft and trash mail.", outbound: "Send, reply and forward mail." },
    matches: (u) => u.kind === "remote" && sameUrl(u.url, "https://gmailmcp.googleapis.com/mcp/v1"),
  },
  {
    key: "drive",
    label: "Google Drive",
    shortLabel: "Drive",
    defaultName: "drive",
    description: "The owner's personal Google Drive, all of it: use these tools for changes that other Drive tools refuse.",
    hints: {
      read: "Search and read files.",
      write: "Make, change, move, download and trash files.",
      outbound: "Share files, or put files where others see them.",
    },
    matches: (u) => u.kind === "google_drive",
  },
  {
    key: "calendar",
    label: "Google Calendar",
    shortLabel: "Calendar",
    defaultName: "calendar",
    description: "The owner's personal Google Calendar.",
    hints: {
      read: "Look at calendars and events, and suggest times.",
      write: "Make, change and delete events that involve no one else.",
      outbound: "Invite people, answer invites, or change shared calendars and events.",
    },
    matches: (u) => u.kind === "remote" && sameUrl(u.url, "https://calendarmcp.googleapis.com/mcp/v1"),
  },
  {
    key: "docs",
    label: "Google Docs",
    shortLabel: "Docs",
    defaultName: "docs",
    description: "The owner's personal Google Docs, for structured reading and editing by document ID (same as Drive file_id).",
    hints: {
      read: "Read documents and their comments.",
      write: "Edit documents only you have.",
      outbound: "Comment, mention people, or edit shared documents.",
    },
    matches: (u) => u.kind === "remote" && sameUrl(u.url, "https://docsmcp.googleapis.com/mcp/v1"),
  },
];

/** What each class covers on connection `c`, in its service's terms; null for a class none of its
 * tools can reach, whose row is left out. */
function classHints(c: GatewayConnection): Record<ToolClass, string | null> {
  if (c.upstream.kind === "alarm_sync") {
    // None of its calls reaches other people, unless the owner moves a tool there.
    const moved = c.tools.some((t) => t.class === "outbound");
    return {
      read: "See the devices, alarms and timers.",
      write: "Set, arm, disarm and delete alarms, run timers, and stop rings.",
      outbound: moved ? "The tools you moved here." : null,
    };
  }
  const known = GOOGLE_SERVICES.find((svc) => svc.matches(c.upstream));
  if (known) return known.hints;
  const [read, write, outbound] = CLASSES.map((cl) => cl.hint);
  return { read, write, outbound };
}

function missingGoogleServices(s: GatewayState, accountId: string): GoogleServiceDef[] {
  const conns = s.connections.filter((c) => c.account === accountId);
  return GOOGLE_SERVICES.filter((svc) => !conns.some((c) => svc.matches(c.upstream)));
}

function serviceInputs(services: GoogleServiceDef[]) {
  const rows = services.map((svc) => {
    const box = h("input", { type: "checkbox", checked: true });
    const name = h("input", { type: "text", value: svc.defaultName, autocapitalize: "off", spellcheck: "false" });
    const sync = () => (name.disabled = !box.checked);
    box.addEventListener("change", sync);
    sync();
    return { svc, box, name };
  });
  const elements = rows.flatMap(({ svc, box, name }) => [
    h("label", { class: "check-row" }, box, svc.label),
    h("label", null, "Its name, for the agents", clearable(name)),
  ]);
  const payload = (): Partial<Record<GoogleServiceKey, { name: string; description: string } | null>> => {
    const out: Partial<Record<GoogleServiceKey, { name: string; description: string } | null>> = {};
    for (const { svc, box, name } of rows) {
      out[svc.key] = box.checked ? { name: name.value.trim(), description: svc.description } : null;
    }
    return out;
  };
  return { elements, payload };
}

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
  // The Alarm Sync group this machine's peer is in: read from the peer when the page first shows
  // its card or the add sheet, after a move (or one that failed), and when asked again. Only the
  // card's group row is redrawn as it changes.
  let alarmGroup: { group: string } | { error: string } | null = null;
  let alarmGroupReading: Promise<void> | null = null;
  let alarmGroupMoving = false;
  let alarmGroupShown: HTMLElement = h("div");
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
    const lock = vaultCard(s);
    body.replaceChildren(...(lock ? [lock] : []), agentsCard(s), ...s.connections.map((c) => connectionCard(s, c)), addCard(s), logShown);
    if (s.connections.some((c) => c.upstream.kind === "alarm_sync")) void readAlarmGroup();
  }

  function vaultCard(s: GatewayState): HTMLElement | null {
    if (s.vault === "missing") return null;
    const card = h("section", { class: "card" }, h("h3", null, "Your passkey's lock"));
    const unlock = (label: string) =>
      h("button", { class: "primary wide", onclick: () => void run(() => unlockConnections()) }, label);
    if (s.vault === "locked") {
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

  /** Reads the Alarm Sync group from this machine's peer: once, unless `again`. Resolves when it
   * is read or failed, never with an error. */
  function readAlarmGroup(again = false): Promise<void> {
    if (alarmGroupReading) return alarmGroupReading;
    if (alarmGroup && !again) return Promise.resolve();
    alarmGroup = null;
    redrawAlarmGroup();
    alarmGroupReading = ask({ op: "alarm_sync_group" }, 45_000)
      .then((r) => {
        alarmGroup = r.t === "gateway_alarm_sync_group" ? { group: r.group } : { error: "mobimux answered out of turn." };
      })
      .catch((e: Error) => {
        alarmGroup = { error: e.message };
      })
      .finally(() => {
        alarmGroupReading = null;
        redrawAlarmGroup();
      });
    return alarmGroupReading;
  }

  /** Redraws the group row of Alarm Sync's card, if it is on the page. */
  function redrawAlarmGroup() {
    if (stopped) return;
    const row = alarmGroupRow();
    alarmGroupShown.replaceWith(row);
    alarmGroupShown = row;
  }

  /** What moving this machine's Alarm Sync away from group `from` does, for the owner to read
   * before they move it. */
  function moveWarning(from: string): string {
    return `This machine leaves ${from}, and your agents then reach the group you name instead. The alarms and timers set from here for the whole group go with it: the devices in ${from} take their copies out of Clock. At home those devices go on syncing with each other; one away from home hears nothing new until it is back. To move a device too, tap its group name in Alarm Sync on it.`;
  }

  /** Gets the group name in `input`, as Alarm Sync keeps it: trimmed. */
  const groupIn = (input: HTMLInputElement) => input.value.trim();
  /** Checks whether `group` is short enough for Alarm Sync, counted in characters. */
  const groupFits = (group: string) => [...group].length <= ALARM_GROUP_MAX;

  /** Moves this machine's Alarm Sync to `group`, and returns the group it is in after, as Alarm
   * Sync says. After a move that failed, the group is read again, since the move may have gone
   * through. */
  async function moveAlarmGroup(group: string): Promise<string> {
    alarmGroupMoving = true;
    redrawAlarmGroup();
    try {
      const r = await ask({ op: "move_alarm_sync", group }, 45_000);
      if (r.t !== "gateway_alarm_sync_group") throw new Error("mobimux answered out of turn.");
      alarmGroup = { group: r.group };
      toast(`Moved to ${r.group}`);
      return r.group;
    } catch (e) {
      void readAlarmGroup(true);
      throw e;
    } finally {
      alarmGroupMoving = false;
      redrawAlarmGroup();
    }
  }

  /** Offers to move this machine's Alarm Sync from group `from` to another. */
  function groupSheet(from: string) {
    const input = h("input", { type: "text", value: from, autocapitalize: "off", autocorrect: "off", spellcheck: "false" });
    const tooLong = h("p", { class: "hint gateway-problem", hidden: true, "aria-live": "polite" }, `At most ${ALARM_GROUP_MAX} characters.`);
    const move = h("button", { type: "submit", class: "danger-btn", disabled: true }, "Move");
    const cancel = h("button", { type: "button", onclick: () => close() }, "Cancel");
    const ready = () => {
      const group = groupIn(input);
      return group !== "" && group !== from && groupFits(group);
    };
    input.oninput = () => {
      move.disabled = !ready();
      tooLong.hidden = groupFits(groupIn(input));
    };
    const moving = (on: boolean) => {
      input.disabled = cancel.disabled = on;
      move.disabled = on || !ready();
      move.textContent = on ? "Moving…" : "Move";
    };
    const close = openSheet(
      h(
        "form",
        {
          class: "sheet-form",
          onsubmit: (e: Event) => {
            e.preventDefault();
            if (!ready() || alarmGroupMoving) return;
            if (!alarmGroup || !("group" in alarmGroup) || alarmGroup.group !== from) {
              toast("Its group changed meanwhile: open Change group again.", "error");
              void close();
              return;
            }
            const group = groupIn(input);
            moving(true);
            void moveAlarmGroup(group)
              .then(() => close())
              .catch((err: Error) => {
                toast(err.message, "error");
                moving(false);
              });
          },
        },
        h("h2", null, "Move to another group"),
        h("p", { class: "sheet-text" }, moveWarning(from)),
        h("label", null, "Group", clearable(input)),
        tooLong,
        h("div", { class: "sheet-actions" }, cancel, move),
      ),
    );
    input.select();
  }

  /** Gets the group row of Alarm Sync's card: the group, while it is read or moved, or why it
   * couldn't be read. */
  function alarmGroupRow(): HTMLElement {
    const row = (...children: HTMLElement[]) => h("div", { class: "alarm-group" }, ...children);
    if (alarmGroupMoving) return row(h("div", { class: "device-line hint" }, "Group: moving…"));
    if (alarmGroup === null) return row(h("div", { class: "device-line hint" }, "Group: asking this machine's Alarm Sync…"));
    if ("error" in alarmGroup) {
      return row(
        h("div", { class: "device-line hint gateway-problem" }, `Group: could not read it. ${alarmGroup.error}`),
        h("button", { onclick: () => void readAlarmGroup(true) }, "Ask again"),
      );
    }
    const from = alarmGroup.group;
    return row(h("div", { class: "device-line" }, `Group: ${from}`), h("button", { onclick: () => groupSheet(from) }, "Change group"));
  }

  /** Creates or unlocks the passkey vault if it is not already open. */
  async function ensureVaultOpen(): Promise<void> {
    if (state?.vault === "open") return;
    show(await unlockConnections());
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
    const hints = classHints(c);
    const where =
      c.upstream.kind === "google_drive"
        ? "Google Drive"
        : c.upstream.kind === "alarm_sync"
          ? "Alarm Sync, on this machine"
          : new URL(c.upstream.url).host;
    const signIn = () =>
      void run(async () => {
        await ensureVaultOpen();
        signInAt(await ask({ op: "sign_in", account: account?.id }, 60_000));
      });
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
      c.upstream.kind === "alarm_sync" ? (alarmGroupShown = alarmGroupRow()) : null,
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
      ...CLASSES.filter((cl) => hints[cl.id] !== null).map((cl) =>
        select(`${cl.name} · ${hints[cl.id]}`, c.grants[cl.id], GRANTS, (g) => change({ op: "grant", connection: c.name, class: cl.id, grant: g })),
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

  function googleSheet(s: GatewayState) {
    const redirect = `${location.origin}${s.callback ?? "/oauth/callback"}`;
    const clientId = h("input", { type: "text", autocapitalize: "off", spellcheck: "false", placeholder: "….apps.googleusercontent.com" });
    const secret = h("input", { type: "password", autocomplete: "off", spellcheck: "false" });
    const { elements, payload } = serviceInputs(GOOGLE_SERVICES);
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
          "Open Google's Personal mode page (pre-fills Web application, “Use this client for an AI-powered agent”, and the Workspace/MCP APIs): ",
          h(
            "a",
            {
              href: "https://console.cloud.google.com/auth/overview/personal?apis=ws,wsmcp,tasksmcp&clientType=web&isAgent=true",
              target: "_blank",
              rel: "noopener noreferrer",
            },
            "console.cloud.google.com/auth/overview/personal",
          ),
        ),
        h("li", null, "Give it this redirect URI:", copyField("Redirect URI", redirect, false)),
        h(
          "li",
          null,
          "Personal mode enables the core Workspace APIs and MCP services automatically. For manual setup, enable the Gmail, Drive, Calendar, and Docs APIs plus the Gmail, Calendar, and Docs MCP APIs: ",
          h("a", { href: "https://console.cloud.google.com/apis/library", target: "_blank", rel: "noopener noreferrer" }, "console.cloud.google.com/apis/library"),
        ),
        h("li", null, "Paste the client's ID and secret here."),
      ),
      ok ? null : h("p", { class: "hint gateway-problem" }, "Google takes only a public name: open mobimux at its tailnet name (….ts.net) to add a Google account."),
      h("label", null, "Client ID", clearable(clientId)),
      h("label", null, "Client secret", clearable(secret)),
      ...elements,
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
                await ensureVaultOpen();
                const r = await ask(
                  {
                    op: "add_google",
                    client_id: clientId.value,
                    client_secret: secret.value,
                    ...payload(),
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

  function googleServicesSheet(account: GatewayAccount, missing: GoogleServiceDef[]) {
    const { elements, payload } = serviceInputs(missing);
    const ok = publicName();
    const who = account.email ?? account.id;
    const close = openSheet(
      h("h2", null, `Add to ${who}`),
      h("p", { class: "hint" }, "Reuses your saved Google OAuth client and opens Google to grant the added access."),
      ok ? null : h("p", { class: "hint gateway-problem" }, "Google takes only a public name: open mobimux at its tailnet name (….ts.net) to sign in with Google."),
      ...elements,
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
                await ensureVaultOpen();
                const r = await ask(
                  {
                    op: "add_google_services",
                    account: account.id,
                    ...payload(),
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
      h("label", null, "Its name, for the agents (lowercase letters and digits)", clearable(name)),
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
                await ensureVaultOpen();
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

  /** Offers to add Alarm Sync, which takes `name`: there is one at most, so nothing to choose.
   * It opens at once, then shows the group this machine's Alarm Sync is in, to keep or change as
   * it is added. */
  function alarmSyncSheet(name: string) {
    let known: string | null = null;
    let input: HTMLInputElement | null = null;
    const groupPart = h("div", { class: "alarm-group" }, h("p", { class: "hint" }, "Asking this machine's Alarm Sync for its group…"));
    const warning = h("p", { class: "hint", hidden: true, "aria-live": "polite" });
    const tooLong = h("p", { class: "hint gateway-problem", hidden: true, "aria-live": "polite" }, `At most ${ALARM_GROUP_MAX} characters.`);
    const add = h("button", { type: "submit", class: "primary", disabled: true }, "Add");
    let asking = true;
    const update = () => {
      const group = input ? groupIn(input) : "";
      const moving = known !== null && group !== "" && group !== known;
      warning.textContent = known ? moveWarning(known) : "";
      warning.hidden = !moving;
      tooLong.hidden = groupFits(group);
      add.textContent = moving ? "Move and add" : "Add";
      add.disabled = asking || (input !== null && (group === "" || !groupFits(group)));
    };
    const close = openSheet(
      h(
        "form",
        {
          class: "sheet-form",
          onsubmit: (e: Event) => {
            e.preventDefault();
            if (add.disabled) return;
            void run(async () => {
              asking = true;
              update();
              try {
                const group = input ? groupIn(input) : null;
                if (known !== null && group !== null && group !== known) {
                  try {
                    known = await moveAlarmGroup(group);
                  } catch (err) {
                    // It may have moved anyway: the sheet goes on from the group read after.
                    await readAlarmGroup();
                    if (alarmGroup && "group" in alarmGroup) known = alarmGroup.group;
                    throw err;
                  }
                }
                const r = await ask({ op: "add_alarm_sync" }, 60_000);
                // A group the sheet couldn't read is read again for the card.
                if (alarmGroup && "error" in alarmGroup) alarmGroup = null;
                await close();
                return r;
              } finally {
                asking = false;
                update();
              }
            });
          },
        },
        h("h2", null, "Add Alarm Sync"),
        h("p", { class: "hint" }, "Your alarms and timers in Google Clock, through the alarm-sync command on this machine. It needs no sign-in."),
        h("p", { class: "hint" }, `Your agents will see its tools as ${name}_status, ${name}_set_alarm and so on.`),
        groupPart,
        warning,
        tooLong,
        h("div", { class: "sheet-actions" }, h("button", { type: "button", onclick: () => close() }, "Cancel"), add),
      ),
    );
    let gone = false;
    void close.done.then(() => (gone = true));
    void readAlarmGroup(alarmGroup !== null && "error" in alarmGroup).then(() => {
      if (gone || stopped) return;
      asking = false;
      if (alarmGroup && "group" in alarmGroup) {
        known = alarmGroup.group;
        input = h("input", { type: "text", value: known, autocapitalize: "off", autocorrect: "off", spellcheck: "false" });
        input.oninput = update;
        groupPart.replaceChildren(h("label", null, "Group, as on your devices", clearable(input)));
      } else {
        groupPart.replaceChildren(h("p", { class: "hint gateway-problem" }, `Could not read its group. ${alarmGroup && "error" in alarmGroup ? alarmGroup.error : ""}`));
      }
      update();
    });
  }

  function addCard(s: GatewayState): HTMLElement {
    const alarmSyncName = s.alarm_sync;
    const existingGoogle = s.accounts
      .filter((a) => a.kind === "google")
      .map((a) => ({ account: a, missing: missingGoogleServices(s, a.id) }))
      .filter((x) => x.missing.length > 0);
    return h(
      "section",
      { class: "card" },
      h("h3", null, "Add"),
      s.vault === "missing"
        ? h("p", { class: "hint" }, "Sign-ins are sealed under your passkey automatically when you add your first connection that signs in.")
        : null,
      ...existingGoogle.map(({ account, missing }) =>
        h(
          "button",
          {
            class: "wide",
            onclick: () => googleServicesSheet(account, missing),
          },
          `Add ${missing.map((m) => m.shortLabel).join(", ")} to ${account.email ?? account.id}`,
        ),
      ),
      h("button", { class: "wide", onclick: () => googleSheet(s) }, "Google account (Gmail, Drive, Calendar, Docs)"),
      alarmSyncName !== null
        ? h("button", { class: "wide", onclick: () => alarmSyncSheet(alarmSyncName) }, "Alarm Sync (alarms and timers in Google Clock)")
        : null,
      h("button", { class: "wide", onclick: () => remoteSheet() }, "Another MCP server"),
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
