// The settings page (theme, text size, what chats show, suggestions, saved prompts,
// notifications, passkey lock, and about mobimux) and the servers sheet shown when the app's name is tapped.

import { jarvisSettingsSearchText, jarvisSettingsSummary, openJarvisSettings } from "./jarvissettings";
import { conn } from "./conn";
import { shortKey } from "./devices";
import { clearable, copyField, h, onLongPress, switchRow, toast } from "./dom";
import { BELL_PREF_ROW, blocked, DEFAULT_PREFS, disable, enable, onSubscriptionChange, PREF_ROWS, prefsSummary, sessionLabel, subscription, unsupported } from "./notifications";
import { addServer, here, removeServer, serverUrl, servers, switchTo } from "./servers";
import { lockNow } from "./passkey";
import { askText, confirmSheet, openSheet } from "./sheet";
import { DEFAULT_TEXT, setTextPx, textPx } from "./textsize";
import { sessionViews, setSessionView, setViewDefaults, VIEW_ROWS, viewDefaults, viewSummary } from "./chatview";
import { renderFollowupSettings } from "./followups";
import { idleDefaultsSearchText, idleDefaultsSummary, openIdleDefaults } from "./idle";
import { openRecovery } from "./recovery";
import { gatewayBrief, onGatewayBrief } from "./connections";
import { currentTheme, cycleHoliday, setTheme } from "./theme";
import { currentTree } from "./tree";
import { lockIcon, searchIcon, unlockIcon } from "./icons";
import { filterSettings, indexSettingsPopup, searchGroup, searchItem, searchPopup, type SettingsSearchEntry } from "./settingssearch";
import { canSpeak, setVoiceRate, speak, voiceRate } from "./speak";
import { isAndroidDevice, playPcm16Preview, setVoiceAudioRoute, stopPcm16Preview, unlockPreviewAudio, voiceAudioRoute } from "./voiceaudio";
import { activeServiceVoice, formatVoiceName, voiceRowSummary, voiceStatus } from "./voicestatus";
import { settingsRow, type SettingsRowStatus } from "./settingsrow";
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
  const stuckCard = h("section", { class: "card" });
  const followupsCard = h("section", { class: "card" });
  const aboutCard = h("section", { class: "card" });
  const chatGroup = h("section", { class: "card settings-popup-group" }, h("h3", null, "Chat & prompts"));
  const automationGroup = h("section", { class: "card settings-popup-group" }, h("h3", null, "Automation"));
  const systemGroup = h("section", { class: "card settings-popup-group" }, h("h3", null, "System & security"));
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
  const searchBar = h("div", { class: "settings-search" }, searchIcon(), clearable(searchInput));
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
    notifyCard,
    chatGroup,
    automationGroup,
    systemGroup,
  );
  aboutCard.replaceChildren(
    h("h3", null, "About"),
    searchItem(h("div", { class: "kv" }, h("span", { class: "k" }, "Author"), h("span", { class: "v" }, AUTHOR)), `Author ${AUTHOR}`),
    versionRow,
    searchItem(copyField("Project", PROJECT_URL, true), `Project ${PROJECT_URL}`),
  );
  root.append(header, searchBar, page);

  function applySearch() {
    const shown = filterSettings(page, query);
    noMatches.hidden = !query.trim() || shown > 0;
  }

  function mountPopup(
    group: HTMLElement,
    title: string,
    content: HTMLElement | null,
    summary: () => string,
    open?: () => void,
    index?: () => SettingsSearchEntry[],
    status?: () => SettingsRowStatus,
  ) {
    const row = settingsRow(title, summary(), open ?? (() => content && openSheet(content)));
    group.append(row.el);
    return {
      row,
      update() {
        const current = summary();
        const st = status?.() ?? null;
        row.update(current, "", st);
        row.el.dataset.settingsSearch = `${title} ${current}`;
        searchPopup(row.el, index?.() ?? (content ? indexSettingsPopup(content) : []));
        applySearch();
      },
    };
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
    viewPopup.update();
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
    promptsPopup.update();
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
    stuckPopup.update();
  }

  /** Suggested next prompts: on/off and how many suggestions to generate after a turn. */
  function showSuggestSettings() {
    const current = currentTree()?.settings.suggest ?? { on: true, count: 3 };
    let on = current.on;
    let count = current.count ?? 3;
    const countInput = h("input", {
      type: "number",
      min: 1,
      max: 10,
      value: count,
      disabled: !on,
      "aria-label": "Number of suggested prompts",
    }) as HTMLInputElement;
    const save = () => conn.send({ t: "suggest", on, count });
    countInput.addEventListener("change", () => {
      const parsed = Math.round(Number(countInput.value));
      if (!Number.isFinite(parsed)) {
        countInput.value = String(count);
        return;
      }
      count = Math.min(10, Math.max(1, parsed));
      countInput.value = String(count);
      save();
    });
    const close = openSheet(
      h("h2", null, "Suggested prompts"),
      switchRow(
        "Suggest next prompts",
        "After each turn of a chat you have open, the agent's own program asks a small model for likely next prompts, shown before your saved prompts. This costs extra tokens on every turn.",
        on,
        false,
        (v) => {
          on = v;
          countInput.disabled = !on;
          save();
        },
      ),
      h("label", null, "Number of suggestions (1–10)", countInput),
      h("div", { class: "sheet-actions" }, h("button", { class: "primary", onclick: () => close() }, "Done")),
    );
    void close.done.then(() => suggestPopup.update());
  }

  function renderSuggest() {
    suggestPopup.update();
  }

  const themeButtons = THEMES.map((t) => {
    const mark = h("span", { class: "choice-mark" });
    const btn = h(
      "button",
      {
        class: "choice",
        onclick: () => {
          setTheme(t.id);
          renderThemes();
        },
      },
      mark,
      h("span", null, h("div", null, t.name), t.note ? h("div", { class: "hint" }, t.note) : null),
    );
    if (t.id === "8bit") {
      onLongPress(btn, () => {
        cycleHoliday();
        renderThemes();
      });
    }
    themeBox.append(searchItem(btn, `Theme ${t.name} ${t.note}`));
    return { id: t.id, btn, mark };
  });

  function renderThemes() {
    const now = currentTheme();
    for (const { id, btn, mark } of themeButtons) {
      const on = id === now;
      btn.classList.toggle("on", on);
      mark.textContent = on ? "●" : "○";
    }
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
    const masterSwitch = switchRow(
      "Enable notifications?",
      paused
        ? "Paused on this phone from the home page's bell. Turn on to have them again, with the settings below."
        : "On this phone. Each one looks like a text message from the session, with the start of its message.",
      on,
      busy || prefs === undefined,
      (v) => void turn(v),
    );
    masterSwitch.dataset.notifyMaster = "1";
    const parts: (HTMLElement | null)[] = [
      h("h3", null, "Notifications"),
      why
        ? searchItem(h("p", { class: "hint" }, why), why)
        : h(
            "div",
            { class: "switch-list" },
            masterSwitch,
            searchGroup(
              h(
                "div",
                { class: "switch-sub" },
                h("p", { class: "hint" }, "The defaults for the sessions they apply to. A session can have its own, in its ⚙ menu."),
                ...[...PREF_ROWS.slice(0, 3), BELL_PREF_ROW, ...PREF_ROWS.slice(3)].map(([k, label, hint]) => switchRow(label, hint, p[k], !on || busy, setPref(k))),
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

  let stopped = false;
  let loadSeq = 0;

  async function turn(v: boolean) {
    busy = true;
    note = "";
    renderNotify();
    let failed = false;
    try {
      if (v && paused && endpoint) conn.send({ t: "push_pause", endpoint, paused: false });
      else if (v) await enable(prefs ?? DEFAULT_PREFS);
      else {
        await disable();
        prefs = null;
      }
    } catch (e) {
      failed = true;
      note = e instanceof Error ? e.message : String(e);
    }
    if (stopped) return;
    busy = false;
    if (failed) await load();
    else renderNotify();
  }

  /** Asks the server whether this phone's subscription gets notifications. */
  async function load() {
    if (stopped) return;
    const seq = ++loadSeq;
    if (unsupported() || conn.pushKey === undefined) {
      renderNotify();
      return;
    }
    const sub = await subscription().catch(() => null);
    if (stopped || seq !== loadSeq) return;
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
      lockPopup.update();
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
    lockPopup.update();
  }

  function removeKey(k: PasskeyInfo) {
    confirmSheet(
      `Remove ${k.name}?`,
      `${k.this ? "This device" : "That device"} will need a new setup code to get in again.`,
      "Remove",
      () => conn.send({ t: "auth_remove", id: k.id }),
    );
  }

  let voiceProbed = false;
  function probeVoiceHealth() {
    if (!currentTree()?.voice) return;
    voiceProbed = true;
    conn.send({ t: "voice_probe" });
  }

  function showVoiceSettings() {
    probeVoiceHealth();
    let chosenVoice = activeServiceVoice(currentTree()?.voice, currentTree()?.settings.voice);
    let pendingVoice: string | null = null;
    let renderedVoicesKey = "";

    const statusDot = h("span", { class: "dot", "aria-hidden": "true" });
    const statusText = h("span", { class: "voice-status-text" });
    const statusBox = h("div", { class: "voice-status", role: "status", hidden: true }, statusDot, statusText);
    const fallbackNote = h("p", { class: "hint", hidden: true });
    const voiceHint = h("p", { class: "hint", hidden: true }, "Shared voice for hands-free, Jarvis mode, and Read aloud across every session.");
    const voiceSelect = h("select", { "aria-label": "Voice" }) as HTMLSelectElement;
    const voiceLabel = h("label", { hidden: true }, "Voice", voiceSelect);
    voiceSelect.addEventListener("change", () => {
      chosenVoice = voiceSelect.value;
      pendingVoice = chosenVoice;
      conn.send({ t: "voice_set", voice: chosenVoice });
      renderVoice();
    });

    const speedHint = h("p", { class: "hint" });
    const speedValue = h("span", null, `${voiceRate().toFixed(1)}×`);
    const speed = h("input", { type: "range", min: "0.6", max: "1.6", step: "0.1", value: String(voiceRate()), "aria-label": "Speed" });
    speed.addEventListener("input", () => {
      const value = Number(speed.value);
      setVoiceRate(value);
      speedValue.textContent = `${value.toFixed(1)}×`;
      renderVoice();
    });

    const testBtn = h("button", null, "Test voice") as HTMLButtonElement;
    let testingService = false;
    const isServiceReady = () => Boolean(voiceStatus(currentTree()?.voice)?.healthy);
    const syncTestBtn = () => {
      if (testingService) {
        testBtn.disabled = true;
        testBtn.textContent = "Testing…";
      } else {
        testBtn.disabled = !isServiceReady() && !canSpeak();
        testBtn.textContent = "Test voice";
      }
    };
    const syncSheet = () => {
      const tree = currentTree();
      const info = tree?.voice;
      const st = voiceStatus(info);
      if (st) {
        statusBox.hidden = false;
        statusDot.classList.toggle("online", st.healthy);
        statusText.textContent = st.label;
      } else {
        statusBox.hidden = true;
      }
      if (st?.fallbackHint) {
        fallbackNote.hidden = false;
        fallbackNote.textContent = st.fallbackHint;
      } else {
        fallbackNote.hidden = true;
      }
      const ready = Boolean(st?.healthy && info);
      voiceHint.hidden = !ready;
      voiceLabel.hidden = !ready;
      if (ready && info) {
        const nextKey = info.voices.join("\0");
        const active = activeServiceVoice(info, tree?.settings.voice);
        if (pendingVoice && active === pendingVoice) pendingVoice = null;
        if (nextKey !== renderedVoicesKey) {
          renderedVoicesKey = nextKey;
          chosenVoice = info.voices.includes(chosenVoice) ? chosenVoice : active;
          voiceSelect.replaceChildren(
            ...info.voices.map((v) => h("option", { value: v, selected: v === chosenVoice }, formatVoiceName(v))),
          );
          voiceSelect.value = chosenVoice;
        } else if (active && !pendingVoice && document.activeElement !== voiceSelect) {
          chosenVoice = active;
          voiceSelect.value = chosenVoice;
        }
      }
      speedHint.textContent = ready
        ? "Browser speech speed (used when voice service is unavailable)."
        : "For this browser only. Used by hands-free and Read aloud. Voice comes from your device's text-to-speech settings.";
      syncTestBtn();
    };
    syncSheet();

    const resetTestBtn = () => {
      testingService = false;
      syncTestBtn();
    };
    const offTestStatus = conn.onStatus((online) => {
      if (!online && testingService) {
        resetTestBtn();
        toast("Connection lost during voice test", "error");
      }
    });
    const offSheet = conn.on((m: ServerMsg) => {
      if (m.t === "tree") syncSheet();
      if (!testingService) return;
      if (m.t === "voice.test_audio") {
        resetTestBtn();
        void playPcm16Preview(m.pcm16, m.sample_rate).catch((e) =>
          toast(e instanceof Error ? e.message : "Could not play voice preview", "error"),
        );
      } else if (m.t === "voice.test_error") {
        resetTestBtn();
        toast(m.text, "error");
        probeVoiceHealth();
      }
    });
    testBtn.addEventListener("click", () => {
      if (isServiceReady() && chosenVoice) {
        if (!conn.online) {
          toast("Offline — cannot test voice service", "error");
          return;
        }
        unlockPreviewAudio();
        testingService = true;
        syncTestBtn();
        conn.send({ t: "voice_test", voice: chosenVoice });
      } else {
        speak("This is your voice preview. Pull request forty two is ready.", (problem) => problem && toast(problem, "error"));
      }
    });

    const onHide = () => {
      if (document.visibilityState !== "visible") stopPcm16Preview();
    };
    document.addEventListener("visibilitychange", onHide);
    const offLockPreview = conn.onLocked(() => stopPcm16Preview());

    let androidRouteField: HTMLElement | null = null;
    if (isAndroidDevice()) {
      const routeSel = h(
        "select",
        { "aria-label": "Android audio route" },
        h("option", { value: "earpiece", selected: voiceAudioRoute() === "earpiece" }, "Echo-cancelled (full-duplex)"),
        h("option", { value: "speaker", selected: voiceAudioRoute() === "speaker" }, "Loud speaker (half-duplex)"),
      ) as HTMLSelectElement;
      routeSel.addEventListener("change", () => {
        setVoiceAudioRoute(routeSel.value === "speaker" ? "speaker" : "earpiece");
      });
      androidRouteField = h(
        "label",
        null,
        "Audio route (this Android device)",
        routeSel,
        h(
          "span",
          { class: "hint" },
          "Echo-cancelled enables voice Stop barge-in (Android uses call volume); Loud speaker keeps phone loudspeaker & media volume.",
        ),
      );
    }

    const close = openSheet(
      h("h2", null, "Voice"),
      statusBox,
      fallbackNote,
      voiceHint,
      voiceLabel,
      androidRouteField,
      speedHint,
      h("label", null, "Speed ", speedValue, speed),
      h("div", { class: "sheet-actions" }, testBtn, h("button", { class: "primary", onclick: () => close() }, "Done")),
    );
    void close.done.then(() => {
      testingService = false;
      offSheet();
      offTestStatus();
      offLockPreview();
      document.removeEventListener("visibilitychange", onHide);
      stopPcm16Preview();
      renderVoice();
    });
  }

  function renderVoice() {
    const hasVoice = Boolean(currentTree()?.voice);
    voicePopup.row.el.disabled = !hasVoice && !canSpeak();
    voicePopup.update();
    jarvisPopup.row.el.hidden = !hasVoice;
    jarvisPopup.update();
  }

  const viewPopup = mountPopup(chatGroup, "What chats show", viewCard, () => {
    const own = sessionViews().size;
    return `${viewSummary(viewDefaults())}${own ? ` · ${own} session${own === 1 ? "" : "s"} with their own` : ""}`;
  });
  const voicePopup = mountPopup(
    chatGroup,
    "Voice",
    null,
    () => {
      const tree = currentTree();
      return voiceRowSummary(tree?.voice, tree?.settings.voice, canSpeak(), voiceRate());
    },
    showVoiceSettings,
    () => {
      const voice = currentTree()?.voice;
      const st = voiceStatus(voice);
      const voices = voice?.voices ?? [];
      return [
        ...(st
          ? [{ label: "Service status", text: `Voice hands-free read aloud ${st.label} ${st.source} status health llm models` }]
          : []),
        ...(voices.length
          ? [{ label: "Voice", text: `Voice hands-free read aloud concierge speaker ${voices.join(" ")}` }]
          : []),
        { label: "Speed", text: `Voice hands-free read aloud Speed rate ${voiceRate().toFixed(1)} slider 0.6 1.6` },
        { label: "Test voice", text: "Voice hands-free read aloud Test voice per browser only device text-to-speech" },
      ];
    },
    () => {
      const st = voiceStatus(currentTree()?.voice);
      return st ? (st.healthy ? "ok" : "bad") : null;
    },
  );
  const jarvisPopup = mountPopup(
    chatGroup,
    "Jarvis",
    null,
    () => jarvisSettingsSummary(currentTree()),
    () => openJarvisSettings(),
    () =>
      currentTree()?.voice
        ? [{ label: "Jarvis", text: jarvisSettingsSearchText(currentTree()) }]
        : [],
  );
  const promptsPopup = mountPopup(chatGroup, "Saved prompts", promptsCard, () => {
    const tree = currentTree();
    const defaults = tree?.default_prompts ?? [];
    const own = (tree?.settings.prompts ?? []).filter((prompt) => !defaults.includes(prompt)).length;
    return `${own} of your own · ${defaults.length - (tree?.settings.prompts_off ?? []).length} defaults on`;
  });
  const suggestPopup = mountPopup(
    chatGroup,
    "Suggested prompts",
    null,
    () => {
      const s = currentTree()?.settings.suggest;
      const count = s?.count ?? 3;
      return s?.on === false ? "Off" : `On · ${count} after a turn`;
    },
    showSuggestSettings,
    () => {
      const s = currentTree()?.settings.suggest ?? { on: true, count: 3 };
      const count = s.count ?? 3;
      return [
        {
          label: "Suggest next prompts",
          text: `Suggest next prompts small model tokens ${s.on ? "on" : "off"}`,
        },
        {
          label: "Number of suggestions",
          text: `Number of suggestions count ${count} 1 10 after a turn`,
        },
      ];
    },
  );
  const stuckPopup = mountPopup(automationGroup, "Stuck & loop detection", stuckCard, () => {
    const mode = currentTree()?.settings.auto_fix ?? "prompt";
    return `Auto fix: ${mode === "prompt" ? "Prompt" : mode === "auto" ? "Auto" : "Off"}`;
  });
  const followupsPopup = mountPopup(automationGroup, "Follow-ups", followupsCard, () => {
    const config = currentTree()?.settings.followup_defaults;
    if (!config) return "Loading…";
    return `${config.reviewers.length} reviewers · ${Object.values(config.actions).filter(Boolean).length} actions in defaults`;
  });
  const idlePopup = mountPopup(
    automationGroup,
    "Idle re-prompting",
    null,
    idleDefaultsSummary,
    openIdleDefaults,
    () => [{ label: "Idle re-prompting", text: idleDefaultsSearchText() }],
  );
  const recoveryPopup = mountPopup(
    systemGroup,
    "Session recovery",
    null,
    () => "Back up now or choose a snapshot to restore",
    openRecovery,
    () => [{ label: "Session recovery", text: "Session recovery backup now save snapshot snapshots restore reboot crash Recover selected ordinary sessions Asides never restored Plain shells original folders Already running editable session name Cancel" }],
  );
  const lockPopup = mountPopup(systemGroup, "Passkey lock", lockCard, () => {
    const name = LOCK_RULES.find((item) => item.id === rule)?.name ?? rule;
    return keys === null ? "Loading…" : `${name} · ${keys.length} passkey${keys.length === 1 ? "" : "s"}`;
  });
  const connectionsPopup = mountPopup(
    systemGroup,
    "Connections",
    null,
    () => {
      const b = gatewayBrief();
      if (!b) return "Your accounts the agents reach through mobimux";
      const n = `${b.connections} connection${b.connections === 1 ? "" : "s"}`;
      return b.vault === "locked" ? `${n} · locked` : b.problems ? `${n} · sign in again` : n;
    },
    () => (location.hash = "#/connections"),
    () => [{ label: "Connections", text: "Connections Gmail Google Drive Calendar Docs MCP server accounts agents sign in grants" }],
  );
  const offGateway = onGatewayBrief(() => connectionsPopup.update());
  const aboutPopup = mountPopup(systemGroup, "About", aboutCard, () => `mobimux ${conn.version ?? "—"} · ${AUTHOR}`);
  renderThemes();
  renderView();
  renderVoice();
  renderLock();
  renderPrompts();
  renderSuggest();
  renderStuck();
  renderFollowupSettings(followupsCard, () => followupsPopup.update());
  idlePopup.update();
  recoveryPopup.update();
  connectionsPopup.update();
  aboutPopup.update();
  conn.send({ t: "auth_keys" });
  probeVoiceHealth();
  void load();
  applySearch();
  const off = conn.on((m: ServerMsg) => {
    if (m.t === "tree") {
      if (!voiceProbed && currentTree()?.voice) probeVoiceHealth();
      renderVoice();
      renderPrompts();
      renderSuggest();
      renderStuck();
      renderFollowupSettings(followupsCard, () => followupsPopup.update());
      idlePopup.update();
    }
    if (m.t === "hello") {
      versionText.textContent = m.version;
      versionRow.dataset.settingsSearch = `Version ${m.version}`;
      aboutPopup.update();
      void load();
      conn.send({ t: "auth_keys" });
      voiceProbed = false;
      probeVoiceHealth();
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
  const offSub = onSubscriptionChange((ep) => {
    if (stopped) return;
    ++loadSeq;
    endpoint = ep;
    if (!ep) {
      prefs = null;
      paused = false;
      sessions = {};
      renderNotify();
    }
  });
  return () => {
    stopped = true;
    stopPcm16Preview();
    off();
    offSub();
    offGateway();
    offZoomLock();
    window.removeEventListener("mobimux:textsize", onTextSize);
  };
}
