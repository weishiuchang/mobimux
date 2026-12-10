// The settings page (theme, text size, what chats show, suggestions, saved prompts,
// notifications, passkey lock, and about mobimux) and the servers sheet shown when the app's name is tapped.

import { conn } from "./conn";
import { shortKey } from "./devices";
import { clearable, copyText, h, switchRow, toast } from "./dom";
import { BELL_PREF_ROW, blocked, DEFAULT_PREFS, disable, enable, PREF_ROWS, prefsSummary, sessionLabel, subscription, unsupported } from "./notifications";
import { addServer, here, removeServer, serverUrl, servers, switchTo } from "./servers";
import { lockNow } from "./passkey";
import { askText, confirmSheet, openSheet } from "./sheet";
import { DEFAULT_TEXT, setTextPx, textPx } from "./textsize";
import { sessionViews, setSessionView, setViewDefaults, VIEW_ROWS, viewDefaults, viewSummary } from "./chatview";
import { renderFollowupSettings } from "./followups";
import { pathCompletion } from "./pathcomplete";
import { currentTheme, setTheme } from "./theme";
import { currentTree } from "./tree";
import { gearIcon, lockIcon, searchIcon, unlockIcon } from "./icons";
import { filterSettings, searchGroup, searchItem } from "./settingssearch";
import { onZoomLock, setZoomLocked, zoomControl, zoomLocked } from "./zoomlock";
import type { AutoFix, LockRule, PasskeyInfo, PushPrefs, ServerMsg, Theme } from "./types";

const PROJECT_URL = "https://github.com/weishiuchang/mobimux";
const AUTHOR = "Dave Chang";
const THEMES: { id: Theme; name: string; note: string }[] = [
  { id: "system", name: "System", note: "Follows the phone's dark or light mode" },
  { id: "dark", name: "Dark", note: "" },
  { id: "light", name: "Light", note: "" },
  { id: "contrast", name: "High contrast", note: "Black and white, bolder text" },
  { id: "lcars", name: "LCARS", note: "Orange, lilac and blue computer panels on black" },
  { id: "8bit", name: "8 bit", note: "" },
];
const LOCK_RULES: { id: LockRule; name: string; note: string }[] = [
  { id: "daily", name: "Once a day", note: "A day after you last unlocked." },
  { id: "away", name: "After 15 minutes away", note: "When mobimux was closed or out of sight that long." },
  { id: "open", name: "Every time you open mobimux", note: "Whenever you come back to it." },
];

/** Shows a one-time code for setting up another device. */
function showCode(code: string) {
  const close = openSheet(
    h("h2", null, "Add another device"),
    h("p", { class: "setup-code" }, code),
    h(
      "p",
      { class: "hint" },
      "On the other phone or computer, open mobimux, tap Set up this device on the lock screen, and type this code. It works once, for 10 minutes.",
    ),
    h("div", { class: "sheet-actions" }, h("button", { class: "primary", onclick: () => close() }, "Done")),
  );
}

/** An address to read, with a button to copy it and, when `open`, one to open it. */
function copyField(label: string, value: string, open: boolean): HTMLElement {
  return h(
    "div",
    { class: "copy-field" },
    h("div", { class: "copy-label" }, label),
    h("input", { type: "text", readonly: true, value, onfocus: (e: Event) => (e.target as HTMLInputElement).select() }),
    h(
      "div",
      { class: "copy-actions" },
      h("button", { class: "primary", onclick: () => copyText(value, `${label} copied`) }, "Copy"),
      open ? h("a", { class: "button", href: value, target: "_blank", rel: "noopener noreferrer" }, "Open") : null,
    ),
  );
}

/** The sheet behind the app's name: switching between mobimux servers, and this server's
 * address, ready to copy. */
export function showAbout() {
  const list = h("div", { class: "server-list" });
  const renderServers = () =>
    list.replaceChildren(
      ...servers().map((s) => {
        const me = s.url === here();
        return h(
          "div",
          { class: `server-entry${me ? " on" : ""}` },
          h(
            "button",
            { class: "server-pick", disabled: me, onclick: () => switchTo(s.url) },
            h("span", { class: "choice-mark" }, me ? "●" : "○"),
            h("span", { class: "server-names" }, h("div", null, s.name || new URL(s.url).hostname), h("div", { class: "hint" }, me ? `${s.url} · this server` : s.url)),
          ),
          me
            ? null
            : h("button", { class: "server-remove", title: `Forget ${s.url}`, "aria-label": `Forget ${s.url}`, onclick: () => (removeServer(s.url), renderServers()) }, "✕"),
        );
      }),
    );
  renderServers();
  const close = openSheet(
    h("h2", null, h("img", { class: "brand-icon", src: "/mobimux.svg", alt: "" }), "mobimux"),
    h("h3", { class: "sheet-sub" }, "Servers"),
    list,
    h(
      "button",
      {
        class: "wide",
        onclick: () =>
          close().then(() =>
            askText(
              "Add a server",
              "Address of another mobimux, like https://host.tailnet.ts.net",
              "",
              (text) => {
                const url = serverUrl(text);
                if (!url) toast("That is not a web address", "error");
                else addServer(url);
                showAbout();
              },
              "Add",
            ),
          ),
      },
      "Add a server",
    ),
    h("p", { class: "hint" }, "Kept on this phone only; no server learns of the others."),
    copyField("This server", here(), false),
    h("div", { class: "sheet-actions" }, h("button", { onclick: () => close() }, "Close")),
  );
}

export function settingsView(root: HTMLElement): () => void {
  const header = h(
    "header",
    null,
    h("button", { class: "icon back", title: "Back", onclick: () => (location.hash = "#/") }, "‹"),
    h("div", { class: "titles" }, h("div", { class: "title" }, "Settings")),
  );
  const themeBox = searchGroup(h("div", { class: "choice-list" }));
  const fontLabel = searchItem(h("span", { class: "font-size" }), "Current text size");
  const fontMinus = searchItem(
    zoomControl(h("button", { title: "Smaller text", onclick: () => showFont(setTextPx(textPx() - 1)) }, "A−")),
    "Smaller text A−",
  );
  const fontPlus = searchItem(
    zoomControl(h("button", { title: "Larger text", onclick: () => showFont(setTextPx(textPx() + 1)) }, "A+")),
    "Larger text A+",
  );
  const fontReset = searchItem(
    zoomControl(h("button", { title: "Default size", onclick: () => showFont(setTextPx(DEFAULT_TEXT, true)) }, "Reset")),
    "Reset default text size",
  );
  const lockButton = searchItem(
    h("button", {
      type: "button",
      class: "lock-toggle",
      onclick: () => setZoomLocked(!zoomLocked()),
    }),
    "Lock Unlock text size zoom",
  );
  const fontBar = searchGroup(
    h(
      "div",
      { class: "fontbar inline" },
      fontMinus,
      fontLabel,
      fontPlus,
      fontReset,
      lockButton,
    ),
  );
  const viewCard = h("section", { class: "card" });
  const notifyCard = h("section", { class: "card" });
  const lockCard = h("section", { class: "card" });
  const promptsCard = h("section", { class: "card" });
  const suggestCard = h("section", { class: "card" });
  const stuckCard = h("section", { class: "card" });
  const followupsCard = h("section", { class: "card" });
  const versionText = h("span", { class: "v" }, conn.version ?? "—");
  const versionRow = searchItem(
    h("div", { class: "kv" }, h("span", { class: "k" }, "Version"), versionText),
    `Version ${conn.version ?? ""}`,
  );
  const searchInput = h("input", {
    type: "search",
    placeholder: "Search settings",
    "aria-label": "Search settings",
    autocapitalize: "off",
    spellcheck: "false",
  }) as HTMLInputElement;
  const searchBar = h("div", { class: "settings-search" }, searchIcon(), searchInput);
  const noMatches = h("p", { class: "hint settings-no-matches", hidden: true }, "No settings match.");
  let query = "";

  const page = h(
    "div",
    { class: "page" },
    noMatches,
    h(
      "section",
      { class: "card" },
      h("h3", null, "Theme"),
      h("p", { class: "hint" }, "For this device only."),
      themeBox,
    ),
    h(
      "section",
      { class: "card" },
      h("h3", null, "Text size"),
      h("p", { class: "hint" }, "For this device, chat and every other page. Pinch a page with two fingers; the conversation has its own pinch. Lock stops every text-size and zoom control in mobimux."),
      fontBar,
      searchItem(h("p", { class: "sample", style: "font-size: var(--ui-font)" }, "Other pages: The quick brown fox jumps over the lazy dog."), "Other pages sample text size"),
      searchItem(h("p", { class: "sample", style: "font-size: var(--chat-font)" }, "Chat: The quick brown fox jumps over the lazy dog."), "Chat sample text size"),
    ),
    viewCard,
    notifyCard,
    suggestCard,
    stuckCard,
    followupsCard,
    promptsCard,
    lockCard,
    h(
      "section",
      { class: "card" },
      h("h3", null, "About"),
      searchItem(h("div", { class: "kv" }, h("span", { class: "k" }, "Author"), h("span", { class: "v" }, AUTHOR)), `Author ${AUTHOR}`),
      versionRow,
      searchItem(copyField("Project", PROJECT_URL, true), `Project ${PROJECT_URL}`),
    ),
  );
  root.append(header, searchBar, page);

  function applySearch() {
    const shown = filterSettings(page, query);
    noMatches.hidden = !query.trim() || shown > 0;
  }
  searchInput.addEventListener("input", () => {
    query = searchInput.value;
    applySearch();
  });

  function renderLockButton() {
    const on = zoomLocked();
    lockButton.replaceChildren(on ? lockIcon() : unlockIcon(), h("span", null, on ? "Unlock" : "Lock"));
    lockButton.title = on ? "Unlock text size and zoom" : "Lock text size and zoom";
    lockButton.setAttribute("aria-label", lockButton.title);
    lockButton.setAttribute("aria-pressed", String(on));
    lockButton.classList.toggle("on", on);
  }
  renderLockButton();
  const offZoomLock = onZoomLock(renderLockButton);

  function showFont(px: number) {
    fontLabel.textContent = `${px}px`;
    fontLabel.dataset.settingsSearch = `Current text size ${px}px`;
  }
  showFont(textPx());
  const onTextSize = () => showFont(textPx());
  window.addEventListener("mobimux:textsize", onTextSize);

  /** What chats show by default on this device, and the sessions with their own. */
  function renderView() {
    const defaults = viewDefaults();
    const own = [...sessionViews()];
    viewCard.replaceChildren(
      h("h3", null, "What chats show"),
      h("p", { class: "hint" }, "The default for every session, on this device. A session can have its own, in its ⚙ menu."),
      searchGroup(
        h(
          "div",
          { class: "switch-list" },
          ...VIEW_ROWS.map((r) =>
            switchRow(r.label, r.hint, defaults[r.key], false, (v) => {
              setViewDefaults({ ...viewDefaults(), [r.key]: v });
              renderView();
            }),
          ),
        ),
      ),
      ...(own.length
        ? [
            searchGroup(
              h(
                "div",
                { class: "own-sessions" },
                h("h4", null, "Sessions with their own settings"),
                ...own.reverse().map(([key, view]) =>
                  searchItem(
                    h(
                      "div",
                      { class: "own-session" },
                      h("span", { class: "own-session-text" }, h("div", null, sessionLabel(key)), h("div", { class: "hint" }, viewSummary(view))),
                      h("button", { class: "own-reset", onclick: () => (setSessionView(key, null), renderView()) }, "Reset to default"),
                    ),
                    `What chats show ${sessionLabel(key)} ${viewSummary(view)}`,
                  ),
                ),
              ),
            ),
          ]
        : []),
    );
    applySearch();
  }

  /** Saved prompts: the user's own first, then each default with its own on/off switch. Kept on
   * the server for every device. */
  function renderPrompts() {
    const tree = currentTree();
    const defaults = tree?.default_prompts ?? [];
    const off = tree?.settings.prompts_off ?? [];
    const ownPrompts = (tree?.settings.prompts ?? []).filter((p) => !defaults.includes(p));
    const saveOwn = (own: string[]) => conn.send({ t: "prompts", prompts: [...own, ...defaults] });
    promptsCard.replaceChildren(
      h("h3", null, "Saved prompts"),
      h(
        "p",
        { class: "hint" },
        "Shown above the message box: a tap sends one, a long press puts it in the box to change first. For all your devices. Your prompts come first; each default can be switched on or off.",
      ),
      searchGroup(
        h(
          "div",
          { class: "server-list" },
          ...ownPrompts.map((p, i) =>
            searchItem(
              h(
                "div",
                { class: "server-entry" },
                h(
                  "button",
                  { class: "server-pick", onclick: () => askText("Change saved prompt", "Prompt", p, (text) => saveOwn(ownPrompts.map((x, j) => (j === i ? text : x)))) },
                  h("span", { class: "server-names" }, p),
                ),
                h("button", { class: "server-remove", title: `Remove "${p}"`, "aria-label": `Remove "${p}"`, onclick: () => saveOwn(ownPrompts.filter((_, j) => j !== i)) }, "✕"),
              ),
              `Saved prompt ${p}`,
            ),
          ),
        ),
      ),
      searchGroup(
        h(
          "div",
          { class: "switch-list" },
          ...defaults.map((p) =>
            switchRow(p, off.includes(p) ? "Not included" : "Included", !off.includes(p), false, (on) =>
              conn.send({ t: "prompt_default", name: p, on }),
            ),
          ),
        ),
      ),
      ownPrompts.length >= 12
        ? searchItem(h("p", { class: "hint" }, "That is 12 of your own: remove one to add another."), "Saved prompt limit 12")
        : searchItem(
            h("button", { class: "wide", onclick: () => askText("Add a saved prompt", "Prompt", "", (text) => saveOwn([...ownPrompts, text]), "Add") }, "Add a prompt"),
            "Add a saved prompt",
          ),
    );
    applySearch();
  }

  /** Stuck and loop detection: what auto-fix does when an agent stops making progress. */
  function renderStuck() {
    const mode: AutoFix = currentTree()?.settings.auto_fix ?? "prompt";
    const select = h(
      "select",
      {
        "aria-label": "Auto fix",
        onchange: () => conn.send({ t: "auto_fix", mode: select.value as AutoFix }),
      },
      h("option", { value: "prompt" }, "Prompt — ask before fixing"),
      h("option", { value: "auto" }, "Auto — send the fix without asking"),
      h("option", { value: "off" }, "Off — only show the warning"),
    ) as HTMLSelectElement;
    select.value = mode;
    const note =
      mode === "prompt"
        ? "When an agent looks stuck or looping, its row and chat show a warning with Fix and Dismiss. A notification uses this device's \"needs you\" setting."
        : mode === "auto"
          ? "Sends one corrective prompt without asking, then leaves the agent to it."
          : "Shows the warning only: no notification and no corrective prompt.";
    stuckCard.replaceChildren(
      h("h3", null, "Stuck & loop detection"),
      h(
        "p",
        { class: "hint" },
        "For agents with transcripts, while they work: stuck means no transcript progress for 10 minutes; a loop is the same tool calls with the same results three times, still there 30 seconds later.",
      ),
      searchItem(
        h(
          "div",
          { class: "search-stack" },
          h("label", { class: "pick-row" }, h("span", null, "Auto fix"), select),
          h("p", { class: "hint" }, note),
        ),
        `Stuck loop detection Auto fix ${mode} ${note}`,
      ),
    );
    applySearch();
  }

  /** Suggested next prompts: on or off, and, behind the gear, each agent's command. */
  function renderSuggest() {
    const tree = currentTree();
    const s = tree?.settings.suggest ?? { on: true, commands: {} };
    const commandText = [
      ...Object.values(s.commands),
      ...Object.values(tree?.suggest_defaults ?? {}),
    ].join(" ");
    suggestCard.replaceChildren(
      h("h3", null, "Suggested prompts"),
      searchItem(
        h(
          "div",
          { class: "switch-gear" },
          switchRow(
            "Suggest next prompts",
            "After each turn of a chat you have open, the agent's own program asks a small model for 3 likely next prompts, shown before your saved prompts. This costs extra tokens on every turn.",
            s.on,
            false,
            (v) => conn.send({ t: "suggest", on: v }),
          ),
          h("button", { class: "icon gear-btn", title: "Suggestion commands", "aria-label": "Suggestion commands", onclick: () => editCommands() }, gearIcon()),
        ),
        `Suggest next prompts Suggestion commands small model tokens ${commandText}`,
      ),
    );
    applySearch();
  }

  /** Each agent's suggestion command, to change or reset. */
  function editCommands() {
    const t = currentTree();
    if (!t) return;
    const stops: (() => void)[] = [];
    const close = openSheet(
      h("h2", null, "Suggestion commands"),
      h(
        "p",
        { class: "hint" },
        "What runs for each agent's suggestions, quoted as in a shell (no shell runs it). It gets the turn on stdin and writes one suggestion per line. {model} is the conversation's model, {small_model} the agent's cheapest, and {provider_args}, an argument of its own, whatever the run needs to reach their provider (such as the extension that adds it). It runs in an empty folder of mobimux's.",
      ),
      ...t.agents.map((agent) => {
        const def = t.suggest_defaults[agent] ?? "";
        const own = t.settings.suggest.commands[agent];
        const area = h("textarea", { class: "command-edit", rows: 5, spellcheck: "false", autocapitalize: "off", autocorrect: "off", "aria-label": `${agent} command` });
        area.value = own ?? def;
        const completion = pathCompletion(area, { rooted: true }, () => {});
        stops.push(completion.stop);
        const save = (command: string | null, done: string) => {
          conn.send({ t: "suggest_command", agent, command });
          void close().then(() => toast(done));
        };
        return h(
          "div",
          { class: "command-row" },
          h("h3", { class: "sheet-sub" }, `${agent} · ${own ? "changed" : "default"}`),
          clearable(area),
          completion.box,
          h(
            "div",
            { class: "sheet-actions" },
            h("button", { disabled: !own, onclick: () => save(null, `${agent}: back to the default`) }, "Reset to default"),
            h(
              "button",
              {
                class: "primary",
                onclick: () => {
                  const c = area.value.trim();
                  save(c === def ? null : c, `${agent}: saved`);
                },
              },
              "Save",
            ),
          ),
        );
      }),
      h("div", { class: "sheet-actions" }, h("button", { onclick: () => close() }, "Done")),
    );
    void close.done.then(() => {
      for (const stop of stops) stop();
    });
  }

  function renderThemes() {
    const now = currentTheme();
    themeBox.replaceChildren(
      ...THEMES.map((t) =>
        searchItem(
          h(
            "button",
            { class: `choice${t.id === now ? " on" : ""}`, onclick: () => {
              setTheme(t.id);
              renderThemes();
            } },
            h("span", { class: "choice-mark" }, t.id === now ? "●" : "○"),
            h("span", null, h("div", null, t.name), t.note ? h("div", { class: "hint" }, t.note) : null),
          ),
          `Theme ${t.name} ${t.note}`,
        ),
      ),
    );
    applySearch();
  }

  // ---- notifications ----
  /** What the server says this phone gets: null when notifications are off here, undefined
   * while unknown. */
  let prefs: PushPrefs | null | undefined;
  /** Paused from the home page's bell: subscribed, nothing sent. */
  let paused = false;
  /** Sessions with notification settings of their own, by session key. */
  let sessions: Record<string, PushPrefs> = {};
  let endpoint: string | null = null;
  let note = "";
  let busy = false;

  /** Whether a session key is a terminal session with no supported agent (a shell). */
  function isShell(key: string): boolean {
    for (const server of currentTree()?.servers ?? []) {
      const session = server.sessions.find((s) => s.key === key);
      if (session) return session.windows.every((w) => w.panes.every((p) => !p.agent));
    }
    return false;
  }

  function renderNotify() {
    const why = unsupported();
    const on = !!prefs && !paused;
    const p = prefs ?? DEFAULT_PREFS;
    const setPref = (k: keyof PushPrefs) => (v: boolean) => {
      if (endpoint && prefs) conn.send({ t: "push_prefs", endpoint, prefs: { ...prefs, [k]: v } });
    };
    const parts: (HTMLElement | null)[] = [
      h("h3", null, "Notifications"),
      why
        ? searchItem(h("p", { class: "hint" }, why), why)
        : h(
            "div",
            { class: "switch-list" },
            switchRow(
              "Enable notifications?",
              paused
                ? "Paused on this phone from the home page's bell. Turn on to have them again, with the settings below."
                : "On this phone. Each one looks like a text message from the session, with the start of its message.",
              on,
              busy || prefs === undefined,
              (v) => void turn(v),
            ),
            searchGroup(
              h(
                "div",
                { class: "switch-sub" },
                h("p", { class: "hint" }, "The defaults for the sessions they apply to. A session can have its own, in its ⚙ menu."),
                ...[...PREF_ROWS, BELL_PREF_ROW].map(([k, label, hint]) => switchRow(label, hint, p[k], !on || busy, setPref(k))),
              ),
            ),
            on && Object.keys(sessions).length
              ? searchGroup(
                  h(
                    "div",
                    { class: "own-sessions" },
                    h("h4", null, "Sessions with their own settings"),
                    ...Object.entries(sessions).map(([key, own]) =>
                      searchItem(
                        h(
                          "div",
                          { class: "own-session" },
                          h(
                            "span",
                            { class: "own-session-text" },
                            h("div", null, sessionLabel(key)),
                            h("div", { class: "hint" }, prefsSummary(own, isShell(key) ? "shell" : "agent")),
                          ),
                          h(
                            "button",
                            { class: "own-reset", disabled: busy, onclick: () => endpoint && conn.send({ t: "push_session", endpoint, session: key, prefs: null }) },
                            "Reset to default",
                          ),
                        ),
                        `Notifications ${sessionLabel(key)} ${prefsSummary(own, isShell(key) ? "shell" : "agent")}`,
                      ),
                    ),
                  ),
                )
              : null,
            on
              ? searchItem(
                  h("button", { class: "wide", onclick: () => endpoint && conn.send({ t: "push_test", endpoint }) }, "Send a test notification"),
                  "Send a test notification",
                )
              : null,
          ),
      blocked()
        ? searchItem(
            h(
              "p",
              { class: "hint" },
              "Notifications are blocked for this site. In Chrome, tap the icon left of the address, then Permissions, then Notifications. For the installed app: long-press its icon, App info, Notifications.",
            ),
            "Notifications blocked browser permission",
          )
        : null,
      note ? searchItem(h("p", { class: "hint" }, note), note) : null,
    ];
    notifyCard.replaceChildren(...parts.filter((x) => x !== null));
    applySearch();
  }

  async function turn(v: boolean) {
    busy = true;
    note = "";
    renderNotify();
    try {
      if (v && paused && endpoint) conn.send({ t: "push_pause", endpoint, paused: false });
      else if (v) await enable(prefs ?? DEFAULT_PREFS);
      else {
        await disable();
        prefs = null;
      }
    } catch (e) {
      note = e instanceof Error ? e.message : String(e);
    }
    busy = false;
    await load();
  }

  /** Asks the server whether this phone's subscription gets notifications. */
  async function load() {
    if (unsupported() || conn.pushKey === undefined) {
      renderNotify();
      return;
    }
    const sub = await subscription().catch(() => null);
    endpoint = sub?.endpoint ?? null;
    if (endpoint) conn.send({ t: "push_get", endpoint });
    else prefs = null;
    renderNotify();
  }

  // ---- passkey lock ----
  let keys: PasskeyInfo[] | null = null;
  let rule: LockRule = "daily";

  function renderLock() {
    const head = h("h3", null, "Passkey lock");
    if (keys === null) {
      lockCard.replaceChildren(head, h("p", { class: "hint" }, "Loading…"));
      applySearch();
      return;
    }
    const only = keys.length === 1;
    const date = (t: number) => new Date(t * 1000).toLocaleDateString(undefined, { day: "numeric", month: "short", year: "numeric" });
    lockCard.replaceChildren(
      head,
      h("p", { class: "hint" }, "Ask for the fingerprint again:"),
      searchGroup(
        h(
          "div",
          { class: "choice-list" },
          ...LOCK_RULES.map((r) =>
            searchItem(
              h(
                "button",
                { class: `choice${r.id === rule ? " on" : ""}`, onclick: () => conn.send({ t: "auth_rule", rule: r.id }) },
                h("span", { class: "choice-mark" }, r.id === rule ? "●" : "○"),
                h("span", null, h("div", null, r.name), h("div", { class: "hint" }, r.note)),
              ),
              `Passkey lock ${r.name} ${r.note}`,
            ),
          ),
        ),
      ),
      searchGroup(
        h(
          "div",
          { class: "search-stack" },
          h("h3", { class: "sheet-sub" }, "Passkeys"),
          h(
            "div",
            { class: "server-list" },
            ...keys.map((k) =>
              searchItem(
                h(
                  "div",
                  { class: "server-entry" },
                  h("span", { class: "server-names" }, h("div", null, k.name), h("div", { class: "hint" }, `${k.this ? "This device · " : ""}${shortKey(k.id)} · added ${date(k.created)} · last used ${date(k.last_used)}`)),
                  only ? null : h("button", { class: "server-remove", title: `Remove ${k.name}`, "aria-label": `Remove ${k.name}`, onclick: () => removeKey(k) }, "✕"),
                ),
                `Passkey ${k.name} ${shortKey(k.id)} ${k.this ? "this device" : ""}`,
              ),
            ),
          ),
          only
            ? searchItem(h("p", { class: "hint" }, "To remove this passkey, add another device first: mobimux always needs one."), "Only passkey remove another device")
            : "",
          searchItem(
            h("button", { class: "wide", onclick: () => conn.send({ t: "auth_code" }) }, "Add another device"),
            "Add another device passkey",
          ),
        ),
      ),
      searchItem(h("button", { class: "wide", onclick: () => lockNow() }, "Lock now"), "Lock now passkey"),
    );
    applySearch();
  }

  function removeKey(k: PasskeyInfo) {
    confirmSheet(
      `Remove ${k.name}?`,
      `${k.this ? "This device" : "That device"} will need a new setup code to get in again.`,
      "Remove",
      () => conn.send({ t: "auth_remove", id: k.id }),
    );
  }

  renderThemes();
  renderView();
  renderLock();
  renderPrompts();
  renderSuggest();
  renderStuck();
  renderFollowupSettings(followupsCard, applySearch);
  conn.send({ t: "auth_keys" });
  void load();
  applySearch();
  const off = conn.on((m: ServerMsg) => {
    if (m.t === "tree") {
      renderPrompts();
      renderSuggest();
      renderStuck();
      renderFollowupSettings(followupsCard, applySearch);
    }
    if (m.t === "hello") {
      versionText.textContent = m.version;
      versionRow.dataset.settingsSearch = `Version ${m.version}`;
      applySearch();
      void load();
      conn.send({ t: "auth_keys" });
    }
    if (m.t === "auth_state") {
      keys = m.keys;
      rule = m.rule;
      renderLock();
    }
    if (m.t === "auth_code") showCode(m.code);
    if (m.t === "push_state" && m.endpoint === endpoint) {
      prefs = m.prefs;
      paused = m.paused;
      sessions = m.sessions ?? {};
      renderNotify();
    }
    if (m.t === "push_tested") {
      note = "Sent. It should arrive in a few seconds.";
      renderNotify();
    }
  });
  return () => {
    off();
    offZoomLock();
    window.removeEventListener("mobimux:textsize", onTextSize);
  };
}
