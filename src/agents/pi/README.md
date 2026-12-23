# pi plugin

Checked against pi 1.8.0, session format version 3. What mobimux relies on in pi's files and
screen; the plugin contract is in [../README.md](../README.md).

- **Match**: process name `pi` (pi sets its process title, which also replaces its command line, so
  its arguments cannot be read).
- **Transcript**: `~/.pi/agent/sessions/--<cwd with / → ->--/<ISO time>_<sessionId>.jsonl`. Entries
  carry `id` and `parentId`, so the conversation is a tree. The parser keeps the active branch: an
  entry that does not extend it rebuilds the branch along its parent chain and bumps the epoch.
  Message roles: `user`, `assistant` (`text`, `thinking`, `toolCall`), `toolResult`,
  `bashExecution`. A failed request is an `assistant` message, usually with no content, with
  `stopReason: "error"` and `errorMessage` (such as `429 {"type":"error","error":{…}}`): an `error`
  event. `stopReason: "aborted"` adds an "Interrupted" note (`agents::INTERRUPTED`). An extension's
  `custom_message` with `display: true` is a `note` from its `customType`, as pi labels it; one
  without is for the model only.
- **Locate**, in order:
  1. A receipt `<pid>.json` (`procStart`, `sessionFile`, `status`, `smallModel`, `rename`) in
     `/run/user/<uid>/mobimux-pi/` (or `/tmp/mobimux-<uid>-pi/` without a runtime directory, as on
     macOS), written by the companion extension in [extension/](extension/) on every
     `session_start`, `agent_start` (status `working`), `agent_settled` (`idle`: pi will not go on
     by itself, after its retries, compactions and follow-ups) and `model_select`. On a `quit`
     shutdown, the extension instance with a session file removes the receipt; an auxiliary
     in-memory SDK session has no session file and leaves the active pi process's receipt alone.
     `procStart` (a number on Linux, `ps -o lstart` text on macOS) is checked like Claude Code's;
     `status` is the reported state (receipts without it leave the state to the screen); `rename`
     says the extension can rename the session.
  2. Without a receipt: the only pi in its folder, with no `PI_CODING_AGENT_SESSION_DIR`, and the
     newest session file in that folder's session directory written since the process started.
  3. Anything else: no transcript, and chat shows the screen.
 - **Aside**: `aside.rs` runs an ephemeral `pi --mode rpc --tools read,grep,find,ls` subprocess
   (never a tmux session). Turn-only and summarized asides pass `--no-session` and `--model
   <provider/model>` when the parent names one; full-copy asides pass `--fork <session file>
   --session-dir <scratch>`, keeping the temporary fork file inside mobimux's private scratch folder
   and removing it on close. Prompts, steers, aborts, and `/model` changes travel over stdin JSONL;
   blocking `extension_ui_request` dialogs are cancelled automatically.
- **Stored sessions and usage limits**: `PI_CODING_AGENT_SESSION_DIR`, else
  `$PI_CODING_AGENT_DIR/sessions`, else `~/.pi/agent/sessions`, supplies canonical discovery from
  `*/*.jsonl`; `session` records supply cwd/id and `session_info` records update or clear the
  session title (both in live `PiTranscript::title()` and past discovery), and only user/assistant
  text is indexed. Resume is `--session <transcript path>`. Only an assistant error containing 429
  or `rate_limit_error` matches; nested reset timestamps and retry-after supply the schedule, and a
  generic one uses backoff. Auth errors and `insufficient_quota` without a reset never match.
- **Models**: the start sheet's list is `pi --list-models` in the destination folder (falling back
  to the source session's folder or the home folder, with the user's extensions, cached 10 minutes
  for up to 64 folders), each row's provider and model as `provider/model`; `--model
  <provider/model>` starts a session on one after validating against the destination folder's list.
  Empty when pi cannot list. A running session's model
  picker asks in the session's folder and sends `/model <provider/model>`; pi resolves the exact
  model and records `model_change`.
- **Usage**: `message.usage` (`input`, `output`, `cacheRead`, `cacheWrite`, `cost.total`) with
  `message.provider` and `model`. Totals count each entry id once over every branch. The model is
  the shown branch's newest `model_change` (`provider`, `modelId`) or reply, so a selection shows
  before the new model replies; the context is its newest reply's, or unknown after its newest
  `compaction`. The window is `contextWindow` in pi's catalog
  `~/.pi/agent/models-store.json` (`<provider>.models[]`), read when the model changes. Before a
  transcript names a model, the footer's `(provider) model • thinking` names it for the tree.
- **Screen**: pi draws no numbered dialogs. Its input box sits between the last two horizontal
  rules (`screen::ruled_input`); the folder, branch, tokens, cost and current model below it are
  the footer.
  Labels are set into those rules, each with a space either side: pi's working status at the top
  left and `↑ N more` / `↓ N more` when the prompt scrolls (`CustomEditor.renderTopBorder`,
  pi-tui's `createScrollBorder`), and pi-vim-editor's mode (` INSERT `, ` NORMAL `, pending keys)
  in a corner, bottom right by default. [editor.rs](editor.rs) draws labelled rules plain before
  the shared readers look, and `insert_mode` is ` INSERT ` in either: there Esc only leaves the
  mode (Esc in NORMAL interrupts), and the editor stays in NORMAL after an interrupt, so mobimux's
  `i` puts INSERT back. Checked against pi-vim-editor 0.10.1.
- **Pickers** ([panel.rs](panel.rs)): `/model`, `/settings`, `/tree`, `/resume`, `/login`,
  `/scoped-models` and the like take the input box's place between the same rules
  (`showSelector` swaps the editor out). One is told by a line in that box: the cancel key
  (`escape/ctrl+c`, as `tui.select.cancel` shows by default), a list's counter (`(1/16)`), or keys
  and what they do joined by ` · ` (`Enter toggle · Ctrl+A all`). Parts above it between rules
  that hold such a key line belong to it (`/tree`'s title). While one shows, there is no input
  box. pi handles its built-in commands in the editor before any extension event, so what
  `/session` and `/hotkeys` print is seen by no extension; mobimux reads it from the screen
  (`printed.rs`).
- **Suggestions & summaries**: `headless_command` spawns a warm reusable `pi --mode rpc
  --no-session --no-tools --no-extensions [-e <provider ext>] --no-mcp --no-skills
  --no-prompt-templates --no-context-files --no-themes` worker, resetting between requests with
  `new_session` and applying `set_model` + `set_thinking_level: "off"`. `suggest_models` picks the
  conversation's `provider/model` and the receipt's `smallModel` (cheapest text model of the
  selected model's provider, by `cost.input`, among `ctx.modelRegistry.getAvailable()`, priced ones
  first; without a receipt, the conversation's).
  conversation's model. `{provider_args}` is `-e <extension>` for a provider pi has only through an
  extension, and nothing otherwise. pi records no link from a provider to the extension that
  registered it, so [providers.rs](providers.rs) runs `pi --no-extensions --list-models` (a table
  whose first column is the provider), then the same with `-e` and each of the user's extensions
  in turn: the package folders `pi list` prints (indented under each source), then the entries of
  `~/.pi/agent/extensions/`. The first that lists the provider is kept for 10 minutes, as is
  "none". Each run takes about 0.3 s. An extension that also registers MCP servers may warn on
  stderr that nothing connects them: expected, since MCP stays off.
- **Rename**: the receipt's `rename` flag lets mobimux write `<pid>.rename` (the session file and
  `<tmux name>-<local yyyyMMddHHmmss>`) and send SIGUSR2. The extension's one process-wide listener
  dispatches it to the instance whose `sessionFile` matches, calls `pi.setSessionName`, and removes
  the file; the name shows in pi's footer and session list. Without the flag (an older extension),
  mobimux does not signal, since SIGUSR2 would terminate the process.
- **Commands**: `/new` starts over; `/reload` reloads pi's settings, extensions and skills, keeping
  the conversation (Reload harness).
- **Pane environment**: `pane_env` supplies `PI_HYPERLINKS=1`, passed via tmux `-e` to every new
  session, window and split mobimux creates (new, resumed, recovered and nested shells, plus the
  session environment of freed sessions for panes opened there later; moved panes keep their
  existing environment). pi checks tmux `client_termfeatures` once on startup and caches it; without
  `PI_HYPERLINKS=1`, panes started detached before any terminal client attaches disable OSC 8
  hyperlinks for the session's lifetime.
- **MCP servers** (Connections, built into pi since 0.99.0): `pi mcp add <name> -- <command…>`
  and `pi mcp remove <name>` change `~/.pi/agent/mcp.json` (or `$PI_CODING_AGENT_DIR/mcp.json`),
  `{"mcpServers": {<name>: {command, args} | {url}, enabled?}}`, which mobimux reads directly:
  `pi mcp list` connects to every server first. pi waits 60 s for a request, reset by each
  progress notification, and handles `notifications/tools/list_changed`.
- **The extension** ([extension/](extension/)) is TypeScript that pi loads itself; nothing builds
  it. Its receipt folder must match `receipt_dir` in [mod.rs](mod.rs). Release archives carry it
  as `pi-extension/`.
