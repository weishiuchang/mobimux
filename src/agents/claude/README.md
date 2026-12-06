# Claude Code plugin

Checked against the files Claude Code 2.1.336 writes. What mobimux relies on in Claude Code's
files and screen; the plugin contract is in [../README.md](../README.md).

- **Match**: process name `claude`.
- **Title**: the session record's `name`, unless its `nameSource` is "derived" (Claude Code ignores
  those too); else the transcript's last `custom-title` (`customTitle`, from `/rename`), else its
  last `ai-title` (`aiTitle`). Claude Code writes both again as the conversation goes on, so the
  end the monitor reads usually holds them; a title once found stays until another is read.
- **Locate**: `~/.claude/sessions/<pid>.json` gives `sessionId`, `cwd`, `status`, `name`, and
  `procStart`, which must equal the process's `start_label` (Linux: field 22 of
  `/proc/<pid>/stat`; macOS: `ps -o lstart=` with `LC_ALL=C TZ=UTC`, as Claude Code's own code
  does), so a reused pid never maps to an old session. The transcript is
  `~/.claude/projects/<cwd with every non-alphanumeric → ->/<sessionId>.jsonl`, or found by name
  under `projects/` if not there; before the first prompt writes it, the path it will have in the
  folder's project, so chat opens empty rather than on the screen. `CLAUDE_CONFIG_DIR` in the process's environment (`/proc/<pid>/environ`; `KERN_PROCARGS2`) moves
  `~/.claude`.
- **State**: `status` in the session file (`busy` and similar are working; `needs_user` and
  similar are asking; `idle` and `shell`, idle with a background shell or task running, are
  idle), plus the screen for dialogs.
- **Transcript**: `user`, `assistant`, and `system` records; `isMeta` and `isCompactSummary` records
  are hidden; `system-reminder` blocks are stripped; slash commands and their output become notes;
  `isApiErrorMessage` assistant records become `error` events.
  Messages also appear as `api-request-blob` records (each distinct message of a model request,
  stored once), and after some compactions only there. Every content block is keyed (tool call and
  result by id, text and thinking by content), so a block shown from one kind of record is never
  shown again from the other.
- **Background tasks** (`tasks.rs`): from the transcript, read on from where the last look stopped
  (12 MB in about 20 ms the first time), parsing only lines that may concern a task. A `Bash` call
  whose result has `toolUseResult.backgroundTaskId` (run in the background, or sent there with
  Ctrl+B) is a shell task; a `Monitor` call whose result has `toolUseResult.taskId` a watch.
  `<task-notification>` messages, queued as `queue-operation` `enqueue` records, report: `<status>`
  (completed, failed, killed, stopped) ends a task with its `<summary>`; `<event>` is a watch's
  news, and a bracketed one (`[Monitor expired …]`, `[Monitor timed out …]`, `[Monitor stopped …]`)
  ends it. A successful `TaskStop` result stops one. A task left running that started before the
  agent's process did (a resumed conversation) is gone. Claude Code runs each through
  `bash -c '… eval '<command>' …'` (single quotes inside as `'"'"'`), in a process group of its
  own: `runs_task` finds it by that text.
- **Aside**: `--resume <sessionId> --fork-session --permission-mode plan <prompt>`. The fork gets a
  new session id and transcript; plan mode keeps it from editing or running commands. (Claude Code
  also has a hidden `--resume-session-at <message id>` that truncates at a turn, but only in print
  mode, so an interactive aside forks the whole conversation and quotes the reply instead.)
- **Subagents**: `<project dir>/<sessionId>/subagents/agent-<id>.jsonl` with `agent-<id>.meta.json`
  (`agentType`, `description`, `finished`, `toolUseId`, which links the subagent to the tool call
  that started it). The newest 30 are listed; metadata is cached by modification time.
- **Usage**: `message.usage` of `assistant` records (`input_tokens`,
  `cache_read_input_tokens`, `cache_creation_input_tokens`, `output_tokens`). A reply's blocks are
  separate records repeating its usage, so each `message.id` counts once (its latest record wins).
  `<synthetic>` replies were never requests. Only replies on the file's own side (`isSidechain` of
  its first reply) size the context; a `compact_boundary` sets it to `compactMetadata.postTokens`.
  No cost: Claude Code writes a `cost-state` record only now and then, for its process, so it is
  not read. The window comes from the model name: 1M from the 4.6 models on and 200K before, per
  [Anthropic's model table](https://platform.claude.com/docs/en/about-claude/models/overview),
  or 1M when `requestedModel` ends in `[1m]`.
- **Screen**: dialogs (`dialog.rs`) are numbered options with `❯` on the selected one, read from
  the bottom 80 lines (a question form with long questions and descriptions is tall). The dialog's
  text runs from its top rule or tab bar to option 1; long questions are quoted with `│`. An
  AskUserQuestion form has a tab bar (`←  ☐ Color  ☒ Size  ✔ Submit  →`, arrows only with several
  questions; `☒` answered), option descriptions indented under their labels, checkboxes `[ ]` /
  `[✔]` when several may be picked (with a `Next` line under them), a tick after the answer given
  earlier, a `Type something.` option, and `Chat about this` below a rule. Verified on Claude Code
  2.1.337: a digit picks an option and moves to the next question (with one question, it sends
  the answer), or turns a checkbox on or off; `Right` and `Left` move between questions; picking
  `Type something.` opens a text box in its place that `Enter` sends; after the last question
  comes `Review your answers` with `1. Submit answers` and `2. Cancel`. Otherwise the input box
  sits between the last two horizontal rules (`screen::ruled_input`), and the mode and notices
  below it are the footer; while a dialog shows, its rules are not an input box.
- **Suggestions**: `claude -p --no-session-persistence --tools "" --strict-mcp-config
  --setting-sources project --output-format text --model {small_model}`, with `{small_model}`
  `haiku` and `{model}` the latest reply's. `--setting-sources project` keeps user hooks, plugins
  and settings from loading in mobimux's empty folder (a login through an `apiKeyHelper` in user
  settings needs the command changed). The agent's `CLAUDE_CONFIG_DIR` is passed on, so the run
  uses the same login.
- **Commands**: `/clear` starts over; `/restart` restarts Claude Code in place, keeping the
  conversation (Reload harness).
