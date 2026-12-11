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
  claude/       Claude Code
  pi/           pi, with its companion pi extension in extension/
```

`Subagent`, `Task`, `Reported` and the conversation references live in `connector`, because a
connector reports them for hosted sessions too; `agents` re-exports them for plugins.

## What a plugin is

| File | Holds |
|---|---|
| `mod.rs` | the `AgentPlugin`: recognising the process, how it starts (with its labels' instructions and a first prompt), finding its conversation, its commands, how its screen reads, its suggestion command |
| `transcript.rs` | the `Transcript`: the agent's conversation file, fed one line at a time, turned into `Ev`s and `Usage` |
| `icon.svg` | its icon, served at `/agent-icon/<id>.svg` |
| `README.md` | what the plugin relies on in the agent's files and screens, and the agent version it was checked against |
| anything else | the agent's own parts, such as pi's `extension/` |

Shared code a plugin may use: `kit.rs` (tool input as text, results, diffs, readable API errors),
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
     its `pi --list-models` table, Claude Code: its aliases); the start sheet offers them, and
     mobimux starts only one of them. `start_args` adds the chosen model and a file holding its
     labels' instructions, as its command line allows. mobimux never puts the first prompt in
     argv: it pastes it into the new session once the agent is ready, so a long prompt cannot
     make the command line too long to start.
   - `clear_command` and `reload_command` name the agent's own commands for starting the
     conversation over and for reloading its program (settings, extensions, skills), or None.
   - `aside_args` starts a read-only copy of a conversation, or None. mobimux pastes the aside's
     question into it afterwards, as it does a first prompt.
   - `rename_session` gives the harness's own session a new name after mobimux renames its tmux
     session, or does nothing. pi writes a request file and signals its extension, which calls
     `pi.setSessionName`; Claude Code has no such name.
   - `Located.tasks` lists the agent's background tasks, if it has any; `runs_task` tells which of
     its child processes runs one, so mobimux can stop it (leave it out and none can be stopped).
   - `suggest_command` runs the agent's own program headless, with no tools and no saved session,
     reading the turn on stdin; `suggest_provider_args` adds what such a run needs to reach a
     provider it would not otherwise load, if anything.
3. Add it to `registry()` in `mod.rs`.
4. Test it on its own: transcripts and screens written by hand (never a real conversation), in
   its own `tests` modules.
5. Document it: its `README.md`; SPEC.md's Agent support (what the user gets); README.md if the
   user must install anything.
