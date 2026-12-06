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
  event. `stopReason: "aborted"` adds an "Interrupted" note (`agents::INTERRUPTED`).
- **Locate**, in order:
  1. A receipt `<pid>.json` (`procStart`, `sessionFile`, `status`) in `/run/user/<uid>/mobimux-pi/`
     (or `/tmp/mobimux-<uid>-pi/` without a runtime directory, as on macOS), written by the companion extension
     in [extension/](extension/) on every `session_start`, `agent_start` (status `working`) and
     `agent_settled` (`idle`: pi will not go on by itself, after its retries, compactions and
     follow-ups), and removed when pi quits. `procStart` (a number on Linux, `ps -o lstart` text on
     macOS) is checked like Claude Code's; `status` is
     the reported state (receipts without it leave the state to the screen).
  2. Without a receipt: the only pi in its folder, with no `PI_CODING_AGENT_SESSION_DIR`, and the
     newest session file in that folder's session directory written since the process started.
  3. Anything else: no transcript, and chat shows the screen.
- **Aside**: `--fork <session file> --tools read,grep,find,ls <prompt>`. The fork is a new session
  file in the folder's session directory; the receipt extension reports it like any other.
- **Usage**: `message.usage` (`input`, `output`, `cacheRead`, `cacheWrite`, `cost.total`) with
  `message.provider` and `model`. Totals count each entry id once over every branch; the context
  is the shown branch's newest reply, or unknown after its newest `compaction`. The window is
  `contextWindow` in pi's catalog `~/.pi/agent/models-store.json` (`<provider>.models[]`), read
  when the model changes.
- **Screen**: pi draws no numbered dialogs. Its input box sits between the last two horizontal
  rules (`screen::ruled_input`); the folder, branch, tokens and cost below it are the footer.
- **Suggestions**: `pi -p --no-session --no-tools --no-extensions --no-mcp --no-skills
  --no-prompt-templates --no-context-files --no-themes --thinking off --model {small_model}`, with
  `{model}` the conversation's `provider/model` and `{small_model}` the provider's cheapest model
  that takes text, by input price, in pi's catalog ([models.rs](models.rs)).
- **Commands**: `/new` starts over; `/reload` reloads pi's settings, extensions and skills, keeping
  the conversation (Reload harness).
- **The extension** ([extension/](extension/)) is TypeScript that pi loads itself; nothing builds
  it. Its receipt folder must match `receipt_dir` in [mod.rs](mod.rs). Release archives carry it
  as `pi-extension/`.
