# Claude Code plugin

Checked against the files Claude Code 2.1.336 writes. What mobimux relies on in Claude Code's
files and screen; the plugin contract is in [../README.md](../README.md).

- **Match**: process name `claude`.
- **Title**: the session record's `name`, unless its `nameSource` is "derived" (Claude Code ignores
  those too); else the transcript's last `custom-title` (`customTitle`, from `/rename`), else its
  last `ai-title` (`aiTitle`). Claude Code writes both again as the conversation goes on, so the
  end the monitor reads usually holds them; a title once found stays until another is read.
- **Locate**: `~/.claude/sessions/<pid>.json` gives `sessionId`, `cwd`, `status`, `name`, and
  `procStart`, which must equal the process's `start_label` (Linux: field 22 of `/proc/<pid>/stat`;
  macOS: `ps -o lstart=` with `LC_ALL=C TZ=UTC`, as Claude Code's own code does), so a reused pid
  never maps to an old session. The transcript is `~/.claude/projects/<cwd with every
  non-alphanumeric → ->/<sessionId>.jsonl`, or found by name under `projects/` if not there; before
  the first prompt writes it, the path it will have in the folder's project, so chat opens empty
  rather than on the screen. `CLAUDE_CONFIG_DIR` in the process's environment
  (`/proc/<pid>/environ`; sysinfo on macOS) moves `~/.claude`.
- **Theme**: `theme` in `~/.claude/settings.json`; `light` and `light-…` draw for a light
  background.
- **State**: `status` in the session file (`busy` and similar are working; `needs_user` and
  similar are asking; `idle` and `shell`, idle with a background shell or task running, are
  idle), plus the screen for dialogs.
- **Transcript**: a tree of records, each with a `uuid` and its parent's (`parentUuid`; a
  compaction's boundary has none and names `logicalParentUuid` instead). Shown: `user`, `assistant`
  and `system` records, and `attachment` records of type `queued_command` (a prompt sent while the
  agent works, `origin.kind` `human`, or a background task's notice, as given to the model);
  `isMeta` and `isCompactSummary` records are hidden; an AskUserQuestion result's record also
  gives the user's answers (`toolUseResult.answers`, by question text, in `questions` order, with
  `annotations.<question>.notes`) as an `answer` event after the call's result; `system-reminder` blocks are stripped; slash
  commands and their output become notes; `system` `informational` records become status notes
  (never user prompts); `isApiErrorMessage` assistant records become `error` events. Nothing is
  matched by its text, so a prompt sent again shows again. The conversation is
  the branch that ends at the newest record. Going back to edit a prompt writes the new one beside
  the old (same parent; back to the start, a new root), and the abandoned branch stays in the file.
  A reply's blocks are records one after another, but calls made together hang off one another as
  siblings with their results, so beside the branch the conversation holds the other records of a
  shown reply (its message id) and records of nothing but results of shown calls. Each record is
  decided as it comes: it extends the conversation (its parent is shown and has no shown child yet),
  joins it as above, or starts it over from itself (`rebuild`, which bumps `epoch` only when what
  was shown is not where the new conversation starts). In 36 real transcripts, rebuilds happen only
  at real forks (at most 4 in 6,087 records; read in 154 ms). `api-request-blob` records (each
  distinct message of a model request, stored once) are not read: every message in them is also a
  record.
- **Stored sessions and usage limits**: `${CLAUDE_CONFIG_DIR:-~/.claude}/projects/*/*.jsonl`
  supplies canonical session discovery; `cwd`, custom/ai titles and text-only user/assistant
  records feed the index. Resume is `--resume <sessionId>`.   Temporary usage limits match both transcript errors (`You've hit your 5-hour/weekly limit ·
  resets …`, structured 429 / `rate_limit_error`) and screen notices (below the ruled input box
  when one is present so scrolled-up history cannot re-arm after reset, or the whole screen
  bottom-up for modal dialogs and bare screens). Wall-clock parsing handles `resets 6pm`, `resets
  at 9pm`, date-before-time (`resets Dec 7, 1pm`), `Continuing automatically at 6pm`, and
  parenthesized IANA zones; when the footer shows `Continuing automatically … · esc to cancel`,
  `agent_timer` exposes the built-in timer and `Escape` as its cancel key (leaving
  `dismiss_keys` empty). 401/403, `invalid_api_key` and permanent `insufficient_quota` do not
  match.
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
 - **Aside**: `aside.rs` runs an ephemeral `claude -p --input-format stream-json --output-format
   stream-json --verbose --include-partial-messages --no-session-persistence --permission-mode plan
   --permission-prompts none` subprocess (never a tmux session), inheriting `CLAUDE_CONFIG_DIR` from
   the parent process. Turn-only and summarized asides pass `--model` when known; full-copy asides
   pass `--resume <sessionId> --fork-session`. Prompts, `interrupt`, and `set_model` control
   requests travel over stdin JSONL; unexpected `control_request` permission prompts are denied
   immediately.
- **Subagents**: `<project dir>/<sessionId>/subagents/agent-<id>.jsonl` with `agent-<id>.meta.json`
  (`agentType`, `description`, `finished`, `toolUseId`, which links the subagent to the tool call
  that started it). The newest 30 are listed; metadata is cached by modification time.
- **Models**: Claude Code has no model list to read; the start sheet offers the aliases
  `claude --help` names (`opus`, `sonnet`, `haiku`, `fable`), and `accepts_start_model` accepts
  both those aliases and full `claude-…` model names (such as a running session's model filled in by
  **New**), each optionally with `[1m]`. `--model <model>` starts on one, and a running session's
  model picker sends `/model <model>` the same way.
- **Usage**: `message.usage` of `assistant` records (`input_tokens`,
  `cache_read_input_tokens`, `cache_creation_input_tokens`, `output_tokens`). A reply's blocks are
  separate records repeating its usage, so each `message.id` counts once (its latest record wins).
  A `/model <alias>` command names the model at once; the next reply replaces it with the full
  model name. `<synthetic>` replies were never requests. Only replies on the file's own side
  (`isSidechain` of its first reply) size the context; a `compact_boundary` sets it to
  `compactMetadata.postTokens`.
  No cost: Claude Code writes a `cost-state` record only now and then, for its process, so it is
  not read. The window comes from the model name: 1M from the 4.6 models on and 200K before, per
  [Anthropic's model table](https://platform.claude.com/docs/en/about-claude/models/overview),
  or 1M when `requestedModel` ends in `[1m]`.
- **Screen**: dialogs (`dialog.rs`) are numbered options with `❯` on the selected one, read from
  the bottom 80 lines (a question form with long questions and descriptions is tall). The dialog's
  text runs from its top rule or heading to option 1; long questions are quoted with `│`, and a
  permission prompt's command stands between dashed lines (`╌`). The live unattended-session
  auto-block countdown (`⚠ Claude Code will automatically block this request in …, to avoid holding
  up an unattended session`) stays on its own line in `question`. It is omitted from `sig` only when
  it appears unquoted below the dashed command block, with `⚠` and a valid duration, so ticking
  seconds do not change the dialog's identity. An AskUserQuestion form has option
  descriptions indented under their labels, checkboxes `[ ]` / `[✔]` when several may be
  picked (with a `Next` line under them), and a tick after the answer given earlier. It comes in
  two drawings, both read, as sessions keep the version they started with:
  - Seen on 2.1.358: a heading under the rule, `Ask  Color ✔   Size   Submit` (`✔` answered;
    wrapped on a narrow screen), or `Ask · Color` for one question; `Type something else` is the
    last option, and the text typed there replaces its label. The review has a line per question
    (`Color:  teal`).
  - Seen on 2.1.337: a tab bar, `←  ☐ Color  ☒ Size  ✔ Submit  →` (arrows only with several
    questions; `☒` answered), a `Type something.` option, and `Chat about this` below a rule. The
    review starts with `Review your answers`.

  In both, a digit picks an option and moves to the next question (with one question, it sends the
  answer), or turns a checkbox on or off; `Right` and `Left` move between questions; the text
  option takes typing while the cursor is on it, and `Enter` sends it. The arrows take the cursor
  there: once it holds text, its digit sends that text. After the last question comes the review,
  with `1. Submit answers` and `2. Cancel`.
- **Input box**: between the last two horizontal rules (`screen::ruled_input`), its first line
  starting with `❯` (`!` for a shell command); the mode and notices below it are the footer. A
  named session has its name in the box's top rule (`───── my-name ─`), which `plain` makes a
  plain rule first. A dialog takes the box's place, so its rules are not an input box, and with a
  box on screen there is no dialog: a numbered list the user types or sent is drawn just like
  options (`❯ 1. …`). For the same reason options above a panel's `▔` line, or in the detailed
  transcript, are not a dialog.
- **Panels**: `/usage`, `/status`, `/config` and the detailed transcript (`ctrl+o`) are drawn in
  place of the input box, under a line of `▔` (none for the detailed transcript) and recorded
  nowhere. With no input box under the last `▔` line (or on the screen), what is under it is the
  panel. `/model` draws a numbered dialog under its `▔` line, which counts as its top. `/context`
  writes its output to the transcript as a command's output, so it shows as a note.
- **Suggestions & summaries**: `headless_command` runs one-shot `claude -p --input-format
  stream-json --output-format stream-json --verbose --no-session-persistence --tools ""
  --strict-mcp-config --setting-sources project --permission-prompts none --model <model>`, with
  `haiku` as small model and the latest reply's model as fallback. `--setting-sources project`
  keeps user hooks, plugins and settings from loading in mobimux's empty folder, and the parent
  agent's `CLAUDE_CONFIG_DIR` is inherited so the run uses the same login.
- **Commands**: `/clear` starts over; `/restart` restarts Claude Code in place, keeping the
  conversation (Reload harness).
- **MCP servers** (Connections): `claude mcp add --scope user <name> -- <command…>` and `claude mcp
  remove --scope user <name>` change Claude Code's own settings for every folder. `claude mcp list`
  checks each server's health (seconds) and prints `<name>: <command or URL> - <status>`, one per
  line, claude.ai connectors included (`claude.ai Gmail: https://gmailmcp.googleapis.com/mcp/v1 -
  ✔ Connected`); it exits non-zero when one is down, with the list still printed. Claude Code
  waits `MCP_TOOL_TIMEOUT` for a tool call, so a call waiting for the owner's approval needs it
  raised.
