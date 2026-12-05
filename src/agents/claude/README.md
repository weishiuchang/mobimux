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
  under `projects/` if not there. `CLAUDE_CONFIG_DIR` in the process's environment (`/proc/<pid>/environ`; `KERN_PROCARGS2`) moves
  `~/.claude`.
- **State**: `status` in the session file (`busy` and similar are working; `needs_user` and
  similar are asking), plus the screen for dialogs.
- **Transcript**: `user`, `assistant`, and `system` records; `isMeta` and `isCompactSummary` records
  are hidden; `system-reminder` blocks are stripped; slash commands and their output become notes;
  `isApiErrorMessage` assistant records become `error` events.
  Messages also appear as `api-request-blob` records (each distinct message of a model request,
  stored once), and after some compactions only there. Every content block is keyed (tool call and
  result by id, text and thinking by content), so a block shown from one kind of record is never
  shown again from the other.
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
- **Screen**: dialogs are numbered options with `❯` on the selected one (`screen::numbered_dialog`);
  the input box sits between the last two horizontal rules (`screen::ruled_input`), and the mode
  and notices below it are the footer.
- **Suggestions**: `claude -p --no-session-persistence --tools "" --strict-mcp-config
  --setting-sources project --output-format text --model {small_model}`, with `{small_model}`
  `haiku` and `{model}` the latest reply's. `--setting-sources project` keeps user hooks, plugins
  and settings from loading in mobimux's empty folder (a login through an `apiKeyHelper` in user
  settings needs the command changed). The agent's `CLAUDE_CONFIG_DIR` is passed on, so the run
  uses the same login.
- **Commands**: `/clear` starts over.
