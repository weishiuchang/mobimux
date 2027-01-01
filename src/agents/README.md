# Agent plugins

Everything mobimux knows about one agent program lives in that agent's folder here, and nowhere
else. The rest of mobimux works through the `AgentPlugin` and `Transcript` traits in
[mod.rs](mod.rs) and never names an agent, so:

- **A connector says where an agent runs; a plugin says which harness it is.** Connectors
  (`../connectors/`) own sessions, discovery and actions. A local tmux session has both: the
  tmux connector finds it, and its plugin reads the harness. A hosted session may have only a
  connector until its event format is mapped.
- **The page works from `Ev`s and capabilities, never from a harness or platform name.**

- **A fix to one agent cannot break another.** Change only that agent's folder; its tests hold its
  own transcripts and screens.
- **A new agent is a new folder** plus one line in `registry()`.

```
agents/
  mod.rs        the plugin contract: AgentPlugin, Transcript, Located, registry()
  events.rs     the conversation every plugin reports and the page shows: Ev, Usage, Tokens, and
                Turns, which a transcript feeds each record's time and events to fill Usage.turns,
                working_secs, turn and previous_turn (each turn's requests, tokens, context
                from and to, time and cost)
  kit.rs        helpers for reading transcripts, shared by the plugins that want them
  discovery.rs  incremental transcript summary cache and verified deletion, shared by plugins
  claude/       Claude Code
  pi/           pi, with its companion pi extension in extension/
```

`Subagent`, `Task`, `Reported` and the conversation references live in `connector`, because a
connector reports them for hosted sessions too; `agents` re-exports them for plugins.

## What a plugin is

| File | Holds |
|---|---|
| `mod.rs` | the `AgentPlugin`: recognising the process, how it starts (with its labels' instructions and a first prompt), finding its conversation, its commands, how its screen reads, its structured headless command and stored-session discovery |
| `transcript.rs` | the `Transcript`: the agent's conversation file, fed one line at a time, turned into `Ev`s and `Usage` |
| `icon.svg` | its icon, served at `/agent-icon/<id>.svg` |
| `README.md` | what the plugin relies on in the agent's files and screens, and the agent version it was checked against |
| anything else | the agent's own parts, such as pi's `extension/` |

Shared code a plugin may use: `kit.rs` (tool input as text, results, diffs, readable API errors),
`discovery.rs` (incremental on-disk session summary cache and symlink-safe transcript deletion),
`crate::screen` (numbered dialogs, an input box between horizontal rules, box-drawn tables),
`crate::procs` (the process table, a process's folder, environment and start). A plugin that needs
a shared helper to behave differently writes its own instead of changing the shared one.

## Adding an agent

1. Make `agents/<id>/` with `mod.rs`, `transcript.rs`, `icon.svg` and `README.md`, using `claude/`
   or `pi/` as a pattern. `id` is the short name shown in the UI.
2. Implement `AgentPlugin`. The rules every plugin keeps:
   - `locate` returns a transcript only when it is **certain** it is this process's conversation
     (a record naming the process, checked against `procs::start_label` so a reused pid never
     matches). Unsure means none, and chat shows the screen.
   - `transcript()` reads the file as it grows: `feed` gets each complete line once; `epoch`
     changes when earlier events are replaced rather than appended.
   - Every event is one of `Ev`'s kinds, so the page never needs to know the agent.
   - `dialog`, `input_text`, `footer` and `panel` read the agent's screen, usually with
     `crate::screen`'s tools; leave them out if the agent draws no such thing. `panel` is what
     shows in the input box's place that is not a `dialog` (a panel, a picker), so the chat can
     show it too. `screen_model` reads the model from the screen for a new session whose
     transcript has none yet; leave it out when the screen names no model.
   - `start_models` lists the models a new session may use, as its command line names them (pi:
     its `pi --list-models` table, Claude Code: its aliases); `accepts_start_model` validates a
     requested model against `start_models` (by default an exact match; plugins whose CLI also
     accepts model ids it cannot enumerate override it). `start_args` adds the chosen model and a file holding its
     labels' instructions, as its command line allows. mobimux never puts the first prompt in
     argv: it pastes it into the new session once the agent is ready, so a long prompt cannot
     make the command line too long to start. `pane_env` returns static `(key, value)` environment
     variables that tmux panes created by mobimux (agents and plain shells alike) should receive
     via `-e KEY=VALUE` (default: none).
   - `clear_command` and `reload_command` name the agent's own commands for starting the
     conversation over and for reloading its program (settings, extensions, skills), or None.
   - `list_sessions` discovers this agent's transcript files from its own directory and records
     modified at or after `since`, keeping lightweight incremental summaries. `restore::resume`
     validates a transcript through `list_sessions` before calling `resume_args` (while recovery
     passes its previously verified snapshot path directly); `resume_args` returns `None` when
     resume is unsupported or the path cannot be encoded. `delete_session` permanently removes one
     transcript verified inside the plugin's own session directory (re-checking `still_allowed`
     immediately before unlinking), defaulting to unsupported when omitted.
   - `usage_limit` recognizes only this agent's temporary limit wording or structured 429, with
     reset details, dialog-dismiss keys, and any built-in agent auto-continue timer (target time
     and cancel keys). Ordinary prose and permanent auth/billing failures return None.
   - `aside_command` returns the agent's read-only JSONL subprocess arguments and environment
     for a turn, summary, or fork aside (never putting prompt text in argv), or `None` if the
     agent has no structured aside mode; `aside_session` returns the plugin's `AsideSession`
     adapter that encodes prompts/interrupts/model switches and parses stdout JSONL into `Ev`,
     usage, state, thinking excerpts, and auto-denials of unexpected interactive prompts.
   - `rename_session` gives the harness's own session a new name after mobimux renames its tmux
     session, or does nothing. pi writes a request file and signals its extension, which calls
     `pi.setSessionName`; Claude Code has no such name.
   - `light_screen` tells whether the agent draws for a light background (its own theme setting), so
     the terminal view shows it on one.
   - `Located.tasks` lists the agent's background tasks, if it has any; `runs_task` tells which of
     its child processes runs one, so mobimux can stop it (leave it out and none can be stopped).
   - `headless_command` builds the structured JSONL command for suggested next prompts and aside
     summaries (with `reusable: true` when one warm worker can be reused via `encode_reset` and
     `encode_headless_setup`, reusing `aside_session()` as the wire adapter); `suggest_models`
     names the conversation's model and cheapest model for that provider.
   - `mcp_add` and `mcp_remove` give the agent's own command lines that add and remove an MCP
     server for every folder, and `mcp_servers` lists the agent's own MCP servers with what each
     runs or reaches (Connections uses them; [MCP.md](../../MCP.md)). Leave all three out for an
     agent that takes no MCP servers: Connections then does not list it.
3. Add it to `registry()` in `mod.rs`.
4. Test it on its own: transcripts and screens written by hand (never a real conversation), in
   its own `tests` modules.
5. Document it: its `README.md`; SPEC.md's Agent support (what the user gets); README.md if the
   user must install anything.
