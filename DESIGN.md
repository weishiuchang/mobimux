# mobimux — design

How mobimux is built. What it does is in [SPEC.md](SPEC.md), which wins on any disagreement; how
it is tested is in [TESTING.md](TESTING.md). Keep this file current with the code: it describes the
design as it is, not its history. Designs for SPEC's Not yet items are under [Later](#later).

## Shape

```
phone / browser  ──HTTPS (tailscale serve)──▶  mobimux (one static binary, runs as the user)
   TypeScript UI     WebSocket + static assets     │
        │                                         ├── relay link (optional, --relay): one
        └──HTTPS──▶ relay (Cloudflare Worker, ◀───┤     WebSocket out to the user's relay,
                    Durable Object)               │     carrying every phone connection
        (every page connection is sealed end to end, page ⇄ mobimux, whichever way it comes)
                                                  ├── connectors: tmux (the first)
                                                  │     └── monitor: every 1.5 s, scans → sessions → tree
                                                  ├── agent plugins: claude, pi
                                                  │     └── transcript followers (~/.claude, ~/.pi)
                                                  ├── views: one task per open chat or terminal
                                                  ├── actions: connector operations, then tmux-only
                                                  │            keys, create, kill, rename, labels, …
                                                  └── store: labels, instructions, pins, settings
                                                             (one JSON file)
```

- **Backend**: Rust, one binary with the frontend's built assets embedded: static (musl) on
  Linux, linked only to the system's own libraries on macOS.
- **Frontend**: TypeScript, built by Vite into static assets. Talks to the backend over one
  secure channel per page (a Noise handshake inside a WebSocket; [RELAY.md](RELAY.md)).
- **Relay** (`relay/`, optional): a Cloudflare Worker and Durable Object the user deploys, which
  carries sealed channels it cannot read between phones and a mobimux that keeps one link to it.
  Design, threat model and costs in [RELAY.md](RELAY.md).
- **State**: derived from the source on every refresh. The tree comes from the connectors' scans
  (the tmux connector reads tmux and the process table; the asides connector keeps live ephemeral
  aside subprocesses in memory), conversations from the agents' transcripts, JSONL streams, or
  screens. Which tmux sessions mobimux created and which the user archived are kept in tmux itself
  as session options (`@mobimux-owned`, `@mobimux-archived`), so they survive mobimux restarts and
  live exactly as long as the session. Besides the store (labels and settings, which tmux cannot
  hold across reboots; see Store), mobimux writes only the passkey logins, its identity key
  (`identity.key`) and relay key (`pki/relay.pem`), the push key and subscribers, the last 10
  connections (`devices.json`), queued prompts (`queues.json`), boards (`boards.json`), uploads, the suggestion runs' empty
  folder, ephemeral aside scratch folders (`aside-scratch/`, removed when each aside closes and on
  startup), the instructions files of running sessions (`agent-instructions/`, pruned when sessions
  end), pi's rename requests (`<pid>.rename` in the receipt folder, removed by the extension),
  follow-up runs (`followups.json`, with their reviewer and remediation states and post-action
  results), recovery snapshots
  (`snapshots.json`), and pending continuation schedules (`usage-limits.json`). Per-device choices (text size, zoom,
  the label
  filter, the theme, unsent drafts (their text in local storage, their file bytes in IndexedDB),
  the list of mobimux servers) live in the browser.

## Backend

### Dependencies

Chosen for long-term cost: the common, maintained crate for real complexity, especially anything
security relevant; nothing for what a few lines do.

| Need | Crate |
|---|---|
| async runtime | `tokio` |
| HTTP + WebSocket | `axum` (with `futures-util` for the socket's sink and stream) |
| JSON | `serde`, `serde_json` |
| Usage-limit wall clocks and IANA zones | `chrono`, `chrono-tz` |
| embedding assets | `rust-embed`, `mime_guess` |
| a file's kind from its first bytes | `infer` (no default features: no `std`, no `cfb`), then `mime_guess` |
| the QR code `mobimux enroll` prints | `qrcode` (no default features: no image crates), drawn with Unicode half blocks |
| command line | `clap` |
| user id, host name, process groups and signals, clock ticks, mobimux's own CPU time | `rustix` (`process`, `system`, `param`, `time`) |
| single-file event watching for open chats and status receipts | `notify` (`macos_kqueue`, no default features: `kqueue` on macOS, `inotify` on Linux) |
| macOS: the process table, a process's arguments, environment, folder and owner, the status page's figures | `sysinfo` (`system` only; macOS builds only) |
| errors, logging | `anyhow`, `tracing`, `tracing-subscriber` |
| Web Push message encryption (RFC 8291) | `web-push-native` (no default features), pure Rust |
| the server's push key, VAPID signatures (RFC 8292) | `p256` (`ecdsa`, `pkcs8`, `pem`) |
| HTTPS to push services | `reqwest` with `rustls` on `aws-lc-rs`, `http`, `base64` |
| the secure channel (Noise `IK`, X25519, AES-GCM, SHA-256) | `snow` (no default features: those three only), `curve25519-dalek` for the identity key's public half |
| the relay link | `tokio-tungstenite` (`handshake` only), `tokio-rustls` with `rustls-platform-verifier` (the system's certificates), `p256` for the relay key |
| `--https` listeners | `tokio-rustls` (server side), certificates and keys read with `rustls`'s `pki_types` PEM reader |
| test certificates (tests only) | `rcgen` (`aws_lc_rs`, `pem`) |
| routing sealed and relayed requests through the router | `tower` (`util`, already under axum) |
| the connections' vault: AES-256-GCM, HKDF-SHA256, SHA-256 for PKCE | `aws-lc-rs` (already under rustls; `aws-lc-sys` only) |
| OAuth and MCP addresses, form bodies | `url`; `reqwest`'s `query` and `form` |
| wiping secrets from memory | `zeroize` (already under rustls) |

`web-push-native`'s own VAPID support pulls in BoringSSL through `jwt-simple`, so the short ES256
token is signed with `p256` instead. TLS uses rustls's aws-lc-rs provider, whose default key
exchange offers the post-quantum hybrid `X25519MLKEM768` first: FCM and Mozilla's push service
take it, Apple's and Microsoft's fall back to X25519 (checked with OpenSSL 3.5). `ring` would
make the binary 2 MB smaller but has no ML-KEM, and rustls deprecates it for that.
aws-lc is C that a static musl build must compile against musl's headers: `.cargo/config.toml`
names `musl-gcc` (Debian/Ubuntu `musl-tools`) unless the environment names a compiler. The push
body itself is end-to-end encrypted for the browser with P-256 (RFC 8291), which the standard
fixes, as it does VAPID's ES256.

mobimux has no unsafe code of its own (`unsafe_code = "forbid"` in `Cargo.toml`'s `[lints.rust]`):
the operating system is reached through `rustix` and, on macOS, `sysinfo`, whose own unsafe calls
are theirs to answer for.

System figures for the status page: CPU from two samples 250 ms apart (Linux `/proc/stat`; macOS
sysinfo's global CPU use between two refreshes, `platform::cpu_start` and `cpu_busy`), memory
(`/proc/meminfo` MemTotal and MemAvailable; sysinfo's total and available), uptime
(`/proc/uptime`; sysinfo), load (`/proc/loadavg`; sysinfo); mobimux's own CPU from the process
CPU-time clock (`rustix::time::clock_gettime(ProcessCPUTime)`) over the same 250 ms, memory and
threads (`/proc/self/status`; on macOS sysinfo's memory, and no thread count), `/dev/fd`, and the
sizes of its program file and the store.

**Platforms**: Linux and macOS. What differs is kept to `procs/linux.rs`, `procs/macos.rs` and the
`platform` modules of `system.rs`; everything else is shared. Processes are read: on Linux directly,
one read of `/proc/<pid>/stat` per process per scan; on macOS through sysinfo, every process with
its arguments per scan, and one process's owner, folder, arguments or environment when asked for. A
process's name (`Proc::comm`) is the one it can set as its title: Linux `comm`; on macOS the last
part of its first argument, where Node's and Bun's `process.title` land (the kernel's names keep the
program file's), else sysinfo's name. Its start (`Proc::start`), with the pid its identity, is clock
ticks since boot on Linux and seconds since the epoch on macOS; `start_label` writes it as the
agents record it: the ticks, or `ps -o lstart` in the C locale in UTC (`Thu Dec  4 23:47:02 2026`).
tmux is driven by running `tmux -u -S <socket>` commands; it is the terminal emulator, and mobimux
never re-implements one. `-u` makes tmux answer in UTF-8 whatever mobimux's locale: a service
manager (launchd, cron) sets no `LANG`, and tmux then writes every character outside printable ASCII
as `_`, including the `\x1f` between `list-panes` fields.

### Modules

| File | Role |
|---|---|
| `main.rs` | command line, refusal to listen on a network address without the explicit flag |
| `testutil.rs` | tests only: bounded polling for a condition, async or blocking; tests never wait a fixed duration as a pass/fail |
| `auth.rs` | the passkey lock: setup codes, passkeys, logins by device key, waits after failures ([AUTH.md](AUTH.md)) |
| `secure.rs` | the secure channel's crypto: mobimux's identity key, the Noise handshake's responder, sealing and opening messages |
| `channel.rs` | one channel whatever carries it: the handshake, then a page (`server.rs`) or one sealed HTTP request through the router |
| `relay.rs` | the link to the relay: proof with the relay key, reconnecting, streams to channels, plain requests to the router |
| `app.rs` | shared state: connector sessions and their tmux/outside views, the tree (a `watch` channel), plugins and connectors, allowed hosts, store, listen address and relay, identity key, start time, devices, the stuck/loop detector |
| `connectors/` | the connector contract (`mod.rs`), the tmux implementation (`tmux.rs`), and the ephemeral JSONL-backed asides connector (`aside.rs`), with [its README](src/connectors/README.md): sessions, capabilities, identity, conversation references and actions. Hosted platforms implement the same trait |
| `devices.rs` | connections open now and the last 10 that ended, for the connected devices page |
| `monitor.rs` | the refresh loop: every connector's scan, states, times and unread replies, stuck/loop alerts, `App::chat_notify` wakes on agent state/dialog/progress changes, the tree |
| `procs.rs` | process table, bounded subtree walk, start times, environment; `procs/linux.rs` (`/proc`) and `procs/macos.rs` (sysinfo); `terminate` sends SIGTERM through rustix |
| `tmux.rs` | socket discovery and every tmux command mobimux runs |
| `screen.rs` | tools for reading a screen: box-drawn tables (chat from the screen), an input box between rules; plugins pick theirs. The `Dialog` plugins read, and the inputs and keys that answer it |
| `agents/` | the plugin contract (`mod.rs`), the events every plugin reports (`events.rs`), shared helpers (`kit.rs`, `discovery.rs`), and one folder per agent: `claude/`, `pi/` ([src/agents/README.md](src/agents/README.md)) |
| `views.rs` | chat and terminal view tasks, one per open view; chat reads a session through its connector, watches its active transcript and plugin `status_file` via `fswatch.rs`, emits `chat.append` ahead of `chat.meta` after initial open, and falls back to `CHAT_INTERVAL`; a terminal reads through tmux |
| `actions.rs` | connector operations (prompt, answer, interrupt, start, close, rename, archive, labels, aside, stop task), the exactly-once prompt ledger, tmux-only terminal/subprocess actions, moving screens between sessions, and freeing nested shells |
| `store.rs` | labels, settings and seen replies, one JSON file; the private-file writer |
| `push.rs` | the push key, subscribers and what each wants, encrypting, signing and sending |
| `notify.rs` | which agent changes make a notification |
| `bell.rs` | shell terminal bells: the tmux `alert-bell[mobimux]` hook, its remembered sessions and private socket, and the note it makes |
| `printed.rs` | what a command sent from a chat prints on the agent's screen and the agent keeps nowhere |
| `boards/` | the pages agents design for their sessions: `mod.rs` (tools, words, state, file), `screens.rs` (the screens they show on), `instructions.txt` and `design.txt` (what agents are told) |
| `queue.rs` | prompts queued for when an agent finishes its turn |
| `followups.rs` | follow-up defaults, per-session choices, triggers, reviewer sessions, runs, post-actions and their notification |
| `restore.rs` | plugin-backed past-session search, canonical live matching and anti-duplicate resume |
| `recovery.rs` | debounced topology snapshots, retention, reboot offers and shell-safe multi-pane recovery |
| `usage.rs` | persistent usage-limit waits and guarded automatic continuation |
| `idle.rs` | opt-in idle re-prompt defaults, tmux-local overrides and circuit-broken trigger state |
| `git.rs` | the git and shell steps of a follow-up: snapshots, branch, add, commit, one-branch push, shell |
| `suggest.rs` | headless small-model runs: next-prompt suggestions and aside conversation summaries |
| `stuck.rs` | stuck/loop detection: transcript progress and repeated tool cycles, the alert, and the corrective prompt |
| `uploads.rs` | files from the composer: safe unique names, private files, deleting old ones |
| `files.rs` | files on disk for the phone: typed paths, kinds from content, byte ranges |
| `fswatch.rs` | event-driven single-file watching (`kqueue` on macOS, `inotify` on Linux) for active transcripts and atomically-replaced status receipts |
| `voice.rs` | optional loopback client (`--voice-url`) for the local voice concierge daemon: `/health` probe, `/speak_test` preview, `/speaker_embed` and `/speaker_verify` voiceprint calls, authenticated WebSocket audio/event bridge, soft voice-confidence prompt formatting, and capability-checked concierge actions |
| `jarvishistory.rs` | Jarvis's opt-in history: notes in `jarvis-history/notes.jsonl` and saved clips (`<ms>.mic` and `<ms>.played`, 16-bit 16 kHz; `<ms>.json`), all `0600` in a `0700` folder; bounds, expiry (hourly) and the in-memory assembly of a clip being sent |
| `voiceprint.rs` | private backend speaker-voiceprint store (`voiceprints.json`, `0600` inside `0700` state dir): derived L2-normalized embedding samples and the voice learned in use (never raw audio, never sent to browsers), model/dimension checks, corruption fail-closed tracking, mutation revisions, and non-blocking disk writes (`spawn_blocking`, serialized by a separate write lock without holding the data lock across `fsync`) |
| `render.rs` | a web page as a PNG on demand: a loopback static server and headless Chrome, the picture read into memory and its temporary folder removed at once |
| `complete.rs` | name completion for the composer and other path fields |
| `system.rs` | CPU, memory, load, uptime for the status page, per platform |
| `tls.rs` | `--https` listeners: the certificate and key, TLS handshakes side by side, connections handed to axum once secure |
| `gateway/` | the MCP gateway (below): records, grants, approvals and the log (`mod.rs`), the agents' MCP server and `mobimux mcp` (`mcp.rs`), the Connections page's requests (`page.rs`), OAuth (`oauth.rs`), remote MCP servers (`remote.rs`), Google Drive's tools (`drive.rs`), Google Calendar and Docs outbound checks (`google.rs`), the vault (`vault.rs`) |
| `server.rs` | HTTP, Host/Origin guard, CSP, embedded assets, agent icons, uploads, page pictures, the client's address, `/ws` as a channel's carrier, a page's locked and unlocked phases and its messages |

### Connectors

A connector owns where an agent runs, finds its sessions, and performs actions on them. The
contract is in `connectors/mod.rs`; `connectors/tmux.rs` (tmux panes and outside-tmux processes)
and `connectors/aside.rs` (ephemeral JSONL-backed aside subprocesses) implement it. It is shaped
by hosted agent platforms such as OpenAI's Agents API and Claude Managed Agents. They share a
common shape: a durable session, an event stream, input that starts or steers a turn, an
interrupt, and a way to start or attach. The contract uses that shape, not any one platform's
names:

| Concept | OpenAI | Claude |
|---|---|---|
| Agent configuration | Agent | Agent |
| Where it runs | Environment (hosted or self-hosted) | Environment (cloud or self-hosted) |
| Durable unit | Session | Session |
| Input | Input to a session/turn | User event |
| Output | Events/items, streamed or webhooks | Events, streamed and fetchable |
| Stop | Interrupt/steer | Interrupt |
| Waiting for a person | Needs-input state | Not mapped |
| Start or attach | Create or resume session | Create agent, environment, session |

[src/connectors/README.md](src/connectors/README.md) is the short version for someone adding one.

- **`Session`**: a connector-qualified `key`, `SessionInfo` (id, name, created, owned, archived,
  cwd, capabilities, labels key, follow-up/aside metadata), a `Location`, and an optional `Agent`.
- **`Capabilities`**: per session, not just per connector. A connector has defaults; a session can
  narrow them, as an agent outside tmux does with `Capabilities::read_only()`, or an ephemeral
  aside with `Capabilities::aside()` (chat, prompts, steering, interrupt, close, files, model
  changes and notifications; no terminal, rename, archive, labels, nested asides or follow-ups).
  `caps` records terminal, screen, prompt, steer, answer, interrupt, close, rename, archive,
  labels, files, asides, tasks, model, follow-ups and notifications. The page uses them to hide
  what a session cannot do, never a connector name.
- **`Location`**: `Tmux(TmuxLocation)` (server and pane), `Process` (a read-only local agent),
  `Managed` (a local subprocess owned by mobimux, such as an aside, with a local folder for file
  viewing and no terminal), or `Remote` (a hosted session reached by `SessionInfo::id`). tmux-only
  modules use `tmux()`.
- **`Agent`**: `plugin: Option<Arc<dyn AgentPlugin>>`, a `harness` id, `AgentIdentity` (a process
  or a connector's session/agent ids), a `ConversationRef` (`None`, `File`, or `Connector`), and
  the state the page shows. A hosted agent has no local plugin until its events are mapped.
- **`Connector`**: `id`, `title`, `capabilities`, `scan`, `start`, `prompt`, `answer`, `interrupt`,
  `close`, `rename`, `set_archived`, `set_labels`, `aside`, `stop_task`, `mark_seen`, `shutdown`,
  and `read_conversation`. `scan` returns sessions and any local process rows; `Asides` and hosted
  connectors cache their event streams and return incremental snapshots (`read_conversation(after)`
  returns only events past the cursor when `epoch` matches, and `App::chat_notify` wakes open chat
  views immediately).
- **Common layers stay common where they are.** The prompt ledger and queue are keyed by the
  session key and the agent's identity, not by a pid. Labels and pins use the session's labels key.
  Notifications observe both tmux and managed sessions; follow-ups stay tmux-only. `start` and
  `aside` are connector operations, so starting and attaching are both part of the contract.
- **A scan is stored without cloning it again.** The monitor hands its session, pane and outside
  maps to `App::set_scan`, which keeps all three. `App::set_sessions` derives the tmux views for
  tests and callers that only have one map.
- **Hosted files are not local files.** `server::folders` returns no folder for `Location::Remote`,
  so `/file`, `/render`, `Look` and completion cannot fall back to the server's home folder for a
  hosted session. tmux and outside agents keep their local folders.
- **The tree mixes connectors.** A hosted session is one `TreeSession` under a server named for
  its connector, with `connector` and `caps` on each `TreePane`. Labels, sorts, pins and archives
  therefore mix hosted sessions with tmux sessions instead of putting them in a separate list.
  `Tree.connectors` carries each connector's id, title and capabilities for the page.

The monitor asks every connector for a scan each tick, then keeps the tmux views (`panes` and
`outside`) that the tmux-specific modules use. `App.sessions` holds every connector's sessions.
Actions that are common go through the session's connector; terminal, subprocess, bell and
follow-up actions stay tmux-only and check the session's capabilities.

### tmux

- **Running it**: the `tmux` program is found once (on `PATH`, then `~/.local/bin` and `~/bin`) and
  run by its path, since a service's `PATH` often lists folders before the one holding it.
- **Discovery**: every socket in `${TMUX_TMPDIR:-/tmp}/tmux-$UID/`, listed on each refresh by
  `tmux::Sockets`, which the monitor keeps across scans. A socket whose `list-panes` failed and
  whose `connect` is refused (nothing listens) is dead: skipped until its file (inode and mtime)
  changes, and removed on a later scan once its mtime is 60 s old and it still refuses. A server
  binds its socket a moment before it listens, so the age keeps a starting server's socket safe;
  one that answers on the later check is listed again, and one whose removal fails is only
  skipped. A scan runs at most `MAX_AT_ONCE` (8) tmux commands at a time, its `list-panes` per
  server and its `capture-pane` per pane alike, since each holds two pipes while it runs.
- **Open files**: `main` raises the soft `RLIMIT_NOFILE` to the hard limit (launchd starts a
  service with 256; on a macOS that refuses an unlimited soft limit, `OPEN_MAX`, 10,240) and logs
  the result. Its children inherit it.
- **Panes**: `list-panes -a -F` with fields separated by `\x1f`: session, the `@mobimux-owned`
  option, window, pane id and pid, current command and path, size, whether the pane is dead,
  `window_activity` (when the window last had output, in seconds), the `@mobimux-archived` option
  (set by `archive`, taken away with `set-option -u`), `@mobimux-followups`,
  `@mobimux-idle-reprompt`, `window_layout` (for recovery), and `session_created` (seconds;
  `chat.meta.created`, for Context and tokens' Up, and the tree session's `created`, for the home
  page's Created sort). Option values are written with control characters replaced by spaces, so
  they read back on one line.
- **New sessions** (`new-session -d … [-e K=V]… -- <argv>`): the program and its arguments as
  separate argv entries, which tmux runs without a shell when there is more than one; session
  options are set right after.   Every tmux session, window and split mobimux creates (`new-session`,
  `new-window`, `split-window`, and the placeholder session in `free_pane`) receives `App::pane_env`
  —the environment variables declared by registered agent plugins' `pane_env()` (currently pi's
  `PI_HYPERLINKS=1`, because pi probes `client_termfeatures` once on startup and detached panes
  have no client yet). `new-session -e` sets them on the new session's environment too, so later
  windows created there inherit them (including in a freed session, while the already-running pane
  moved into it keeps its existing environment), while `new-window -e` and `split-window -e` apply
  only to the new pane and leave an existing attached session's environment untouched. An agent's arguments
  come from its plugin's `start_args(model, instructions_file)`:
  both plugins put a chosen `--model <model>` first, then the labels' instructions as a file
  (`--append-system-prompt <file>` for pi, `--append-system-prompt-file <file>` for Claude Code).
  The model must be one the plugin's `start_models` lists, so no other argument can ride along.
  The instructions are the store's `instructions_for` the labels asked for; mobimux writes them
  to `agent-instructions/<key>.txt` beside the state file (folder `0700`, file `0600`), keyed by
  tmux server and session name, and the monitor prunes files of ended sessions. The first prompt
  is never an argv entry: `create_on` starts the session and a background task pastes it through
  tmux's input buffer once the monitor sees the agent. The `created` reply names the model it
  started with, which is what the device remembers.
- **Freeing a nested shell**: `free_screen` (`actions.rs`) makes a shell pane in an agent session
  a top-level session. It needs a shell pane whose session has an agent, no aside/reviewer role,
  and no active follow-up run. `tmux::Server::free_pane` creates a short-lived placeholder session
  with a direct `sleep` argv, `break-pane -d -s <pane> -t <session id>:` moves just that pane into
  it (leaving siblings and the primary agent), and the placeholder window is removed. A failed
  break removes the placeholder only when the source pane is confirmed still in its source
  session, so an uncertain state can never kill the user's shell. The new session name derives
  from the source session/window/pane with a numeric suffix when needed, and the source session's
  labels are copied to it. `App::move_pane_viewers` moves only that pane's terminal-view count.
  Viewer counts are per window and pane key, so freeing one split pane does not disturb its
  neighbours; a `Viewing` dropped after a move finds its pane under the new window key.
- **Moving a screen between sessions**: `move_screen` (`actions.rs`) moves the whole tmux window
  holding the source pane. A shell-only source may move any window; an agent source may move any
  window except the one holding its first agent pane. The source must not be an aside or reviewer
  session, and neither source nor destination may have a follow-up run in progress
  (`Engine::active_for_session`). The target must be an ordinary session's first agent pane on
  the same server, so a nested row is not a target. It runs tmux `move-window -d -s <pane> -t
  <session id>:` through argv, which moves every pane in the window without selecting it in the
  target. The panes and processes are not restarted; tmux discards a source session when its last
  window leaves. `App::move_window_viewers` rekeys the old session/window's `Viewing` count to the
  moved   window's session/index, keeping terminal views counted until their pages leave. Both moves
  keep the per-pane viewer map's other entries intact.
- **Rename**: `rename-session -t <session id> -- <name>`, on the user's request only. Each agent
  in the session is then offered its own new name through its plugin. pi's plugin writes
  `<pid>.rename` (the session file and `<name>-<local yyyyMMddHHmmss>`) into the receipt folder
  and sends the process SIGUSR2; the extension, which advertises `rename` in its receipt, applies
  it with `pi.setSessionName` for the session file named in the request, updates pi's footer and
  session list, and removes the file. It is a direct extension call, not typed into the TUI, so it
  works while pi is busy. Receipts from an older extension are not signalled (SIGUSR2 would
  otherwise terminate the process). Other plugins do nothing.
- **Screens**: `capture-pane -p -J` (plain, joined lines) for screen reading and change detection;
  `capture-pane -p -e -N` plus the cursor position for terminal mode (`-N` keeps trailing blanks, so
  the cursor's column can be compared with the line's visible width); `capture-pane -S -<n> -E -1`
  for history when a terminal opens.
- **Sizing** (measured on tmux 3.6): sessions mobimux starts are created at tmux's size
  (`default-size`, or that of attached clients). Every window whose terminal a page shows is fitted
  (`fit` → `App::fit` → `fit_window`) to the page's screen, on every `fit`, even at the size it has,
  so it keeps it: the pane is zoomed (`resize-pane -Z`) when its window has others and none is
  zoomed, and the window resized with `resize-window`, which sets its `window-size` to `manual`.
  Before that, the window's user option `@mobimux-fit` (`FitMark`) is set, on the first fit, to
  what to give back: `zoomed` or `-`, and the window's own `window-size` before or `-`
  (`show-options -wqv`); a later zoom updates it. `App::viewing` counts the pages showing each
  window (by server, session id and window index) for as long as their terminal view runs; when
  the last one's `Viewing` drops, `release_window` restores the own `window-size` (unset or set
  again), so the window follows the server's setting again (an attached client's size at once; a
  window no client shows keeps its size), unzooms the pane if the mark says mobimux zoomed it and
  it still is, and unsets the mark. The list of panes reads `#{@mobimux-fit}` (`PaneInfo.fitted`),
  and each monitor tick gives back fitted windows no page shows (`release_unviewed`), so a window
  left fitted by a mobimux that stopped is given back by the next. One lock (`App.fitting`) keeps
  fits and releases from interleaving, as each reads the window before changing it, and a release
  checks the viewers under it.
- **Edited prompts** (`edits.ts`): the page puts the note before the text, as the first two
  lines: `[Edited message] It replaces my earlier message, which began: <quote>` and `Answer this
  version, even if you answered that one.`, then a blank line. The quote is the earlier text on one
  line, cut at 100 characters. `splitEdit` reads them back for the bubble, after `splitAttachments`
  takes the files' lines off the end. The composer's mark is kept per pane in local storage
  (`mobimux.draftEdit.<pane>`) beside the draft. A prompt taken back while on its way is marked only
  when `withdrawn` says it was typed. Nothing on the server knows about edits.
- **Input**: text goes in as one bracketed paste (`load-buffer -` then `paste-buffer -p -d`, with a
  uniquely named buffer), and Enter as a separate `send-keys Enter` 150 ms later. Keys from the key
  bar and the keyboard in terminal mode go as hex bytes (`send-keys -H`), which carries UTF-8.
  Never type a prompt as one raw burst: agents read a fast burst as a paste and swallow its Enter.
- **Submit check**: after a prompt, re-read the agent's input box (the plugin's `input_text`) at
  1.5, 3, 5, 8, 13, 20, and 30 s, and press Enter again while it still holds the start or end of
  the prompt (matching the end covers long pasted prompts that scroll the input box). Some agents
  ignore Enter for tens of seconds after their input box first draws (Claude Code, measured by
  Codeman; pi while startup finishes); this covers both. An agent whose plugin reads no input box
  gets no check.
- **Exactly-once input**: each browser keeps a client id and a sequence number, and keeps each
  prompt in local storage until the server acknowledges it. The server's ledger (`actions.rs`)
  settles each recent sequence number per client once, as typed or withdrawn (the last 200): a
  repeat is dropped, and a prompt withdrawn before it arrived is never typed. A prompt that failed
  is forgotten, so sending the same number again tries again. Per number rather than a high-water
  mark, so prompts can be retried or withdrawn in any order.
- **Dialog answers**: the answer is sent only if a fresh capture still shows a dialog with the same
  signature (question, steps answered, options and which are picked) that offers it (`Text` only to
  a `free` option, `Next`/`Back` only with `nav`, `Cancel` always). Plugins omit structurally scoped
  volatile live text from `Dialog::sig`, such as Claude Code's `⚠` auto-block countdown outside
  dashed command blocks, and expose the stable text via `Dialog::identity_question`; Jarvis
  multi-select validation uses it too. Open chat views wake on `(sig, question)` (`ChatSig`) and
  emit a lightweight `chat.dialog` frame when only `dialog.question` changes, updating `.dialog-q`
  in place without running full `chat.meta` rendering. The home page likewise skips row rebuilds
  for question-only tree updates and reuses open dialog cards, so unsubmitted typed text and focus
  survive repaints. The plugin's `dialog_keys` turns the answer into keys, sent 250 ms apart (the
  agent redraws between them; a named key may repeat, `send-keys -N`). `Cancel` is the card's ✕:
  Esc, after leaving a text option, which closes the agent's prompt. The pane's `closed_dialogs`
  entry then keeps that signature from showing: `App::open_dialog` filters what each scan reads, so
  the state is what the agent reports (Claude Code's receipt says `waiting` for a real prompt), and
  drops the entry once another dialog or none is on screen. The page (`openDialog` in `dialog.ts`)
  hides the card at once, for 5 s or until the server says so. When a fresh capture no longer
  matches or does not offer the input, `answer_tmux` triggers `App::refresh`; a refused `answer` or
  `dialog_move` carries `pane` and `sig` on its `error` frame, so the page re-enables disabled
  choices. Home-page `answered` entries are keyed by `(pane, sig)`; an empty set skips the
  active-dialog scan. Entries tolerate brief redraw gaps (`3 s`) before pruning, but clear
  immediately when the pane exits, its dialog is replaced, or an answer is refused. Offline taps say
  so without disabling the card.
- **Interrupt** (the stop button, `actions::interrupt`): Esc means more than interrupt in Claude
  Code. In vim mode (a global setting) the first Esc only leaves INSERT mode, and two Escs within
  about 0.3 s while idle open its Rewind menu; a blind Esc per tap did one or the other. So the
  server presses it, and only while the agent's state is working; a pane being interrupted is
  held in `App.interrupting` until the monitor sees the agent stop (8 s at most), and presses
  meanwhile do nothing. When the plugin's `insert_mode` sees the mode on screen: Esc, wait for
  the screen to leave it (1 s at most, else give up), Esc again at least 500 ms after the first,
  then `i` to restore the mode. Otherwise one Esc. It runs in a task of its own, so the page's
  other messages are not held up.
- **Stopping a background task** (`actions::stop_task`): only a task the plugin says is running.
  The agent's direct children whose arguments the plugin's `runs_task` matches; the newest is the
  task's. `procs::terminate` sends it SIGTERM: to its process group when it leads one (Claude Code
  starts each task as a group leader), else to it and each descendant, never to a group it only
  belongs to (that could be the agent's). Signalling the agent instead would quit it (measured:
  SIGINT ends Claude Code), and ending only the command a turn runs makes the agent retry it. The
  agent records the task as failed, so `App.stopped_tasks` remembers what mobimux stopped and the
  monitor says "stopped" for it (in memory: the transcript cannot say who stopped it).

### Process tree

- `pane_pid` from tmux, then descendants from one process-table scan per refresh, shared by all
  panes. The walk is breadth first, capped at 256 processes and depth 8, so a fork bomb in a pane
  cannot stall mobimux.
- Each descendant is offered to every plugin's `matches`; the first match makes the pane an agent
  pane.

### Agent plugins

Compiled in, one folder per agent under `src/agents/`, behind one trait. Adding an agent is a new
folder plus a line in `registry()`; nothing outside the plugins names an agent or branches on one,
the page included, so one agent's plugin changes without touching another's. Shared code a plugin
may use: `agents/kit.rs` (transcript helpers), `screen.rs` (screen layouts), `procs.rs`.

```rust
trait AgentPlugin: Send + Sync {
    fn id(&self) -> &'static str;                  // "claude", "pi"
    fn matches(&self, p: &Proc) -> bool;
    fn command(&self) -> &'static str;             // what to run in a new session
    fn start_models<'a>(&'a self, dir: &'a Path) -> Pin<Box<dyn Future<Output = Vec<String>> + Send + 'a>>;
                                                  // the models for a new session: Claude Code's aliases,
                                                  // pi's `pi --list-models` table; default: none
    fn start_args(&self, model: Option<&str>, instructions: Option<&Path>) -> Vec<String>;
                                                  // model, file of labels' instructions
    fn pane_env(&self) -> &'static [(&'static str, &'static str)];
                                                  // extra tmux -e env vars for panes mobimux creates; default: none
    fn locate(&self, ctx: &LocateCtx) -> Located;  // transcript (only if certain), title, state, subagents, tasks
    fn transcript(&self) -> Box<dyn Transcript>;   // a parser fed one line at a time
    fn icon(&self) -> &'static str;                // an SVG, served at /agent-icon/<id>.svg
    fn rename_session(&self, agent: &Agent, name: &str) -> Result<()>;
                                                  // the harness's own session name; default: nothing
    fn list_sessions(&self, since: Option<SystemTime>) -> Vec<SessionSummary>; // cached disk discovery
    fn resume_args(&self, transcript: &Path) -> Option<Vec<String>>; // plugin-owned resume argv
    fn delete_session(&self, transcript: &Path, still_allowed: &(dyn Fn() -> bool + Sync)) -> Result<()>;
                                                  // pinned-fd deletion inside plugin roots; default: unsupported
    fn usage_limit(&self, screen: &str, last_error: Option<&str>, now: SystemTime)
        -> Option<UsageLimit>; // verified temporary limits, reset/dismiss details, and any agent-managed timer
    fn aside_command(&self, start: &AsideStart<'_>) -> Option<AsideCommand>; // JSONL read-only aside argv + env
    fn aside_session(&self) -> Option<Box<dyn AsideSession>>; // plugin-owned JSONL stream adapter
    fn headless_command<'a>(&'a self, model: Option<&'a str>, pid: u32, dir: &'a Path)
        -> Pin<Box<dyn Future<Output = Option<HeadlessCommand>> + Send + 'a>>; // structured JSONL command for suggestions & summaries
    fn suggest_models(&self, usage: &Usage, process: (u32, u64)) -> (Option<String>, Option<String>); // (model, small_model)
    fn clear_command(&self) -> Option<&'static str>;  // starts the conversation over
    fn reload_command(&self) -> Option<&'static str>; // reloads the agent program, keeping it
    // How the agent's screen reads; each defaults to "draws none".
    fn dialog(&self, screen: &str) -> Option<Dialog>;     // a question to answer
    fn dialog_keys(&self, screen: &str, input: &DialogInput) -> Vec<Key>; // default: Pick's number
    fn input_text(&self, screen: &str) -> Option<String>; // its input box, for the submit check
    fn footer(&self, screen: &str) -> Vec<String>;        // what it shows below the input box
    fn screen_model(&self, screen: &str) -> Option<(String, Option<String>)>;
                                                  // (model, provider) on screen before a transcript; default: none
    fn panel(&self, screen: &str) -> Option<Vec<String>>; // what it shows in the input box's place
    fn insert_mode(&self, screen: &str) -> bool;  // a vim-style insert mode Esc would only leave
    fn runs_task(&self, task: &Task, args: &[String]) -> bool; // which child process runs a task
    fn usage_note(&self) -> &'static str;          // where its token figures come from
}

trait Transcript: Send {
    fn feed(&mut self, line: &str);
    fn events(&self) -> &[Ev];
    fn epoch(&self) -> u64;                        // changes when earlier events were replaced
    fn usage(&self) -> &Usage;                     // tokens used, kept up to date by feed
    fn title(&self) -> Option<&str>;               // the conversation's title, if the file names one
}
```

`Usage` is `{model, context, window, requests, total: {input, cache_read, cache_write, output},
cost, provider, compactions, turns, working_secs, turn, previous_turn}`. `model` and `provider` are
the shown branch's latest model change or reply's (pi applies a `model_change` at once, before the
new model replies). `context` is the latest reply's input, cache and output tokens summed (what
the next request starts from), None after a compaction until a reply says; each plugin counts
`compactions` as it reads one (pi once per entry, on any branch). `turns`, `working_secs`, `turn`
and `previous_turn` come from `Turns` (`agents/events.rs`), which each plugin feeds every record's
time (its top-level `timestamp`, read
by `utc_millis`, a dependency-free RFC 3339 UTC parser, or None) and the events it added, with the
usage after it (after the record's reply has set the context); pi and Claude Code feed each record
once, whatever branch it is on. A new `User` event (a prompt; not an `Answer`, the user's answers
to the agent's questions, `[{question, answer, note?}]`, which stays within its turn on the page
too) finishes the turn under way, adding its time to
the finished turns' and keeping it as `previous_turn`, and starts one from the time, token total,
request count, context and cost then; any other event moves the turn's end (or, with no time on its
prompt, its start); records that add nothing do not. So `TurnUsage {requests, tokens, context_from,
context_to, secs, cost}` (null before a prompt) is what a turn's requests added (on every branch),
its context from the one it began with (null before the first reply or just after a compaction) to
the latest reply's, and its time from its prompt to its last event. The view sends it as
`chat.usage` whenever it changes. Every chat stream message (`chat.meta`, `chat.dialog`,
`chat.reset`, `chat.append`, `chat.older`, `chat.screen`, `chat.usage`, `chat.suggest`,
`chat.export`) carries its `pane` and `sub`, and the page ignores one for another view, so a
message already on its way
when the user opens another conversation cannot replace it. `Conn.start` remembers the view it put
in the handshake; if `this.view` changed before the handshake completes, `entered` sends the current
view (or `unview` on the home page) instead of leaving the stale view open.

The scan never reads a process's cwd through `proc_pidinfo`: on macOS that can block on a TCC
prompt for Downloads/Documents/Desktop and stall the whole monitor. A tmux agent's `LocateCtx.cwd`
is tmux's `pane_current_path`; an outside agent gets none and is found by its receipt (pi's
`from_folder` fallback needs a cwd, so an outside pi without the extension shows its screen only).
`procs::cwd` is test-only.

`locate` returns no transcript rather than its best guess when it cannot be certain (SPEC principle
4). A transcript it is certain of may not exist yet (a Claude Code before its first prompt): the
view follows it all the same (a missing file reads as no events), sending an empty `chat.reset`, and
chat shows `.chat-empty` until events arrive (`showEmpty`: after the first reset, outside screen
mode, while there are none). Agents outside tmux are listed only once their file exists. Every
plugin produces the same events, so the UI never branches on the agent: `user`, `assistant`
(Markdown), `thinking`, `tool` (id, name, one-line summary, input, diff), `result` (call id, text,
error), `status` (a note in the flow), `note` (what one of the agent's extensions showed, under its
name `from`), and `error` (a failed request, shown in red). The bubble events (`user`, `answer`,
`assistant`) also carry `at`, the transcript record's time in milliseconds, which each parser
stamps as it reads the record. Long inputs, results, and diffs are truncated at a few thousand
characters.

Each agent's own details (where its files are, how they read, its screen, the version checked)
are in its folder: [Claude Code](src/agents/claude/README.md), [pi](src/agents/pi/README.md).
[src/agents/README.md](src/agents/README.md) says how to add one.

### Screen reader (fallback chat)

- Reads `capture-pane` output, not the raw stream (agents repaint in place).
- Box-drawing tables (`┌─┬─┐`, `│`, `├─┼─┤`, `└─┴─┘`, and the ASCII `+---+` form) become table
  blocks with their cells (multi-line cells joined); the rest stays text blocks.
- Dialogs come from the plugin's `dialog` (Claude Code's in `agents/claude/dialog.rs`, with its
  form layouts in that plugin's README; none while its input box shows, as the user's own numbered
  list there or in the conversation looks the same). A `Dialog` is `{question, options: [{n, label,
  description, picked, check, free}], sig, steps: [{title, done}], nav}`: the whole text above
  the options, each option's explanation, ticks and checkboxes, the option taking typed text, and
  a form's questions with Back/Next. Inputs are `DialogInput::{Pick(n), Text(n, text), Next,
  Back, Cancel}`. The dialog's signature is checked again before an answer is sent.
- **tmux history is not enough** (measured on tmux 3.6): pi runs on the alternate screen, so tmux
  keeps no history for it (`history_size=0`). Claude Code runs on the normal screen, limited by
  `history-limit` (2000 lines by default), and in-place repaints can leave duplicate rows. Chat from
  the screen therefore shows the current screen only; see Later.

### Monitor

Every 1.5 s, or at once when an action asks: list sockets and panes concurrently, scan the process table,
find each pane's agent, count agents per (plugin, folder), locate all agents in one blocking task,
capture each agent's screen and hash it. A screen is captured again only when its window's
`window_activity` is at or after the second its last capture started (activity counts whole
seconds); otherwise the last capture still stands, so idle agents cost one `list-panes` per
server and no `capture-pane`. Each agent with a transcript gets a preview line: the
last 64 KiB of the transcript run through a fresh parser, re-read only when the file's length
changed (one cached entry per live transcript), and the full text of the last reply found there
(up to 4000 characters), for notifications, and whether the transcript ends in a failed turn: its
last event other than thinking and notes is an error or an interruption (`Agent.failed`). The
  same parse keeps `Agent.thinking`: the newest non-empty `Ev::Thinking` in the current turn (its
  first line, stopping at `Ev::User` or `Ev::Answer` so earlier turns never leak across),
  serialized to the page as `thinking` for the chat's typing bubble; `TreeAgent` carries it, so a
change publishes a new tree. Each agent also carries its process as `(pid, start time)`. State: a
dialog
on screen or a reported asking state is
**asking**; otherwise the reported state; otherwise **working** if the screen changed in the last
3 s, else **idle**. The tree is published on a `watch` channel, so every page gets the latest and
nothing queues.

**Context, times and unread** (for the home page): the preview's tail parse also gives the
latest reply's context tokens over the current model's window (`Transcript::usage`), as a whole percent
(`Agent.context`; none when the tail holds no reply, or after a compaction). The same tail
carries the model and provider (`Agent.model`, `Agent.provider`), so a model change reaches
the tree before the next reply. When a new transcript has no model yet, `Agent` falls back to
the plugin's `screen_model` (pi reads `(provider) model • thinking` from its footer).
`Clock` keeps, per
agent key, the state and when it began (`since`) and a hash of the preview line and when it last
changed (`active_since`), whole seconds since the epoch, in memory only: tmux and the transcripts
do not record state changes. An agent met for the first time takes its transcript's modification
time for both (for `since` only when not working: then the first sight). Back to working within
`PAUSE_SECS` (4 s) of stopping resumes the earlier `since`, so a pause between tool calls does not
restart it. `mark_unread` sets `unread` for an idle agent (not an aside) whose `reply_mark` differs
from the store's seen mark for its transcript; `Store::keep_seen` first gives each transcript it
has no mark for its current one (empty when the conversation has no reply yet), so only later
replies count, and writes only when it added one. The page counts times by the server's clock:
`hello` carries `now`.

**Terminal footer** (the plugin's `footer`; for both agents `screen::below_ruled_input`: the
non-empty lines below the last of the two rules that frame the input box, at most 6 of 300
characters), read from the screen the monitor already has and kept as `Agent.footer`; `chat.meta` carries it as
`footer` (empty for subagents). The page shows it under the composer unless the chat is read
from the screen, or when the chat's view hides it (`chatview.ts`).

**Panels** (the plugin's `panel`): what the agent shows in its input box's place that is not a
`dialog`, as screen lines (`screen::panel_lines`: blank lines around them and the left margin they share dropped, at most 200 of
300 characters). Claude Code's are what lies under its last line of `▔` with no input box below;
pi's are a picker between its input box's rules, told by its key hints (see the plugins' READMEs).
Kept as `Agent.panel` (`Panel {lines, light}`); `chat.meta` carries it as `panel` (null for
subagents). For an agent with a `light_screen`, a changed screen with a panel is read once more with
its colours, and `screen::panel_colours` finds the panel's lines in it: `light`, the lines with only
their SGR sequences (null if the screen changed in between). `ansi.ts` draws those as text in
styled spans on the terminal view's light background, with the same contrast rule. The page shows
it as `.panel-card` once it has been there 1.5 s, and Esc sends `keys` with `\x1b`. A panel is no
input box: both plugins' `input_text` and Claude Code's `footer` give none while one shows.

**Printouts** (`printed.rs`): before `actions::prompt` types text starting with `/` to an agent
whose conversation file mobimux reads, it keeps the pane's last 2000 lines (`recent_text`:
`capture-pane -p -J -S -2000`) and the file's length. After typing, a task reads the pane every
0.5 s until it has not changed for 1.5 s (10 s at most), logging what it decides. It gives up
when the pane's agent has another conversation file open by then (pi's `/new`), when the screen
shows a `dialog` or `panel`, or the input box still holds the command, or when the
file, read whole with a fresh `Transcript` (`unrecorded`), has
more events, or another epoch, past the line the old length fell in. Otherwise
`screen::printed_since` compares what lies above the input box (`above_ruled_input`) before and
after: what was there before lines up with the start of what is there now once as few of its
first lines as can be are dropped (those that scrolled out of reach; allowing for up to 4 changed
last lines, such as a notice), so a printout the same as the last one still counts, and what
follows it is the printout, cut to size by `panel_lines`. When that finds nothing (pi redraws its
screen and clears the history, so a printout the same as the last one leaves the screen as it
was) or does not line up, the printout is the visible screen above the input box, marked
`screen`; with nothing there, there is none. `App::add_printed` keeps the last
5 per pane (`Printed`: id, the conversation file, command, lines, `screen`, `after` = the
conversation's event count) until the pane is gone or mobimux restarts; `chat.meta` carries those
of the conversation it shows as `printed` (empty for subagents). The
page (`renderPrinted`) puts each card at the end of the turn holding event `after - 1` (the last
turn, or the list, when it is the latest), once that is loaded, and drops a delivered prompt that
is the command.

For each session with an agent and a configured project folder (reviewer and remediation sessions
excepted), that folder is checked for uncommitted changes with one `git status --porcelain` per
distinct folder, in the background so the tree never waits for it: at most every 3 s while an agent
of the session works and every 30 s while all are idle (or the folder is not a work tree), plus a
check when work stops. A session with no project folder is not checked. `TreeSession.git_dirty`
carries the last result, and `tree.ts` shows it as the status mark before the follow-up marks.

### Stuck and loop detection

`stuck.rs` holds a `Detector` in `App`, run by the monitor after each scan with the current
`Settings.auto_fix`. Each agent's `Tail` carries a `progress` fingerprint (the transcript length,
its preview, reply, failure, title, context and loop signature) and `looped`: `detect_loop` pairs
the last 60 completed tool calls with their results and looks for a cycle of one to four calls
repeated three times, hashing the calls and results so a changing result is progress. A `Track`
per pane key keeps the last progress fingerprint and when it changed, the current loop signature
and when it appeared, the alert, its dismissal and whether it was answered. A working agent with a
transcript is **stuck** after 10 minutes without a progress change, and **looping** after the same
loop signature has been the latest for 30 s; loop wins when both hold. Leaving the working state
resets the track, and an alert's signature (the progress fingerprint or loop signature) is what
Dismiss and one auto-fix apply to. The alert is an `Alert {kind, since, detail}` on `Agent`
and the tree's `TreeAgent.alert`; the signature stays server-side. Agents read from their screen
are not judged, and an agent outside tmux gets the alert without a fix.

Auto mode returns a `Fix` from `Detector::observe`; the monitor sends its text through
`actions::prompt` with the `mobimux-auto-fix` ledger client and a sequence from
`App.auto_fix_seq`, and an error puts the alert back (`Detector::undo`). Prompt mode leaves the
alert for the page; `notify::Watch` sees the alert and sends it as a `Kind::Asking` note (the
user's needs-you setting), while `fix` sends the same corrective text and `dismiss_alert` hides
it. `actions::fix_alert` refuses agents outside tmux. The Settings pulldown is `auto_fix` in
`store::Settings` (`off`, `prompt`, `auto`; `prompt` when absent), sent as `auto_fix {mode}`.

### Store

`${XDG_STATE_HOME:-~/.local/state}/mobimux/state.json` (folder `0700`, file `0600`), written whole
through a temporary file and a rename on every change, and rolled back in memory if writing fails.
It holds the sorted list of labels, labels per session keyed by `<server>/<session name>` (kept
after the session ends, so a session started again under the same name gets them back), each label's
instructions (`instructions`; empty ones, and those of labels gone, are dropped on every change),
each label's project folder (`label_projects`; empty ones, and those of labels gone, are dropped),
the labels whose sessions Jarvis attaches to on opening (`label_jarvis`) and the sessions' own
choices about it by session key (`jarvis_open`, true or false; absent follows the labels; moved by a
rename), the pinned session keys (`pinned`, moved by a rename like labels), the settings: the saved prompts,
suggested prompts (`suggest.on`, `suggest.count` 1–10, default 3), auto-fix for stuck/loop
warnings (`auto_fix`: `off`, `prompt`, `auto`), the start templates (`{name, agent, dir, session,
labels, prompt, model}`, at most 20, replaced by name; their labels follow label renames and
deletions, and saving one creates its labels), and the follow-up defaults (`followup_defaults`:
reviewer prompts and action options), and `seen`: the mark of the latest
reply the user saw, by transcript path (at most 200; past that, those of conversations not open are
dropped). A change that leaves the data as it was writes nothing. Renaming a session from mobimux
moves its key. The tree carries all of it, so a change is a store write plus a monitor refresh, and
every page sees it.

```json
{ "labels": ["later", "work"],
  "sessions": { "default/api": ["work"] },
  "instructions": { "work": "use pnpm, never push to main" },
  "pinned": ["default/api"],
  "settings": { "prompts": ["continue", "run the tests"],
                "suggest": { "on": true, "count": 3 },
                "auto_fix": "prompt",
                "templates": [{ "name": "Reviewer", "agent": "claude", "dir": "/home/me/api",
                                "session": "", "labels": ["work"], "prompt": "review the diff",
                                "model": "" }] },
  "seen": { "/home/me/.pi/agent/sessions/…/x.jsonl": "3f2a9c0d5e7b1a46" } }
```

### Notifications

- **Key**: `<state folder>/pki/vapid.pem`, a P-256 private key (PKCS#8 PEM), made on first start
  (`pki/` `0700`, file `0600`, a file found readable by others is made private with a warning).
  Its public half goes to pages in `hello.push_key`; browsers subscribe against it, so a new key
  ends every subscription (pages notice the key changed and treat notifications as off).
- **Subscribers**: `<state folder>/push.json` (`0600`), each `{endpoint, p256dh, auth, prefs,
  sessions}` with `prefs {asking, replies, stopped, bell, followups}` the defaults (every event on
  except `replies: false`; an old subscription with no `bell` or `followups` field gets them on, an
  explicit off is kept) and `sessions` the sessions with
  their own, by session key (`store::session_key`, `<server>/<session>`, as labels), at most 200
  (keys up to 300 bytes); at most 20 subscribers. On a newly unlocked device with no existing
  subscription and no local opt-out/dismissal (`mobimux.notifyAuto`), `watchDefaultNotifications`
  subscribes immediately if browser permission is already granted, or requests permission once on
  the first user tap (preserving browser user activation) with `DEFAULT_PREFS`. Explicit `disable`
  records `"off"` so reloads stay off; dismissing or denying records `"dismissed"`; explicit
  `enable` clears the marker. `onSubscriptionChange` keeps the home bell, Settings, and session
  sheets in sync immediately. A note is sent to each subscriber that is not
  `paused` (the home page's bell; settings kept) and whose settings for its session
  (`notify::session_of`, from the pane: its own, else the defaults) want it (`Subscriber::wants`);
  subscribing again clears `paused`. Subscribing again keeps `sessions`; a rename moves them
  (`Push::rename_session`, beside the labels). `chat.meta` carries the session's key as
  `session_key` (a subagent's is its session's; null for agents outside tmux), for its menu to find
  its settings in `push_state` (not for subagents). Endpoints must be `https` on a known push service (`fcm.googleapis.com`,
  `push.services.mozilla.com`, `push.apple.com`, `notify.windows.com`, and their subdomains), so a
  page cannot make mobimux send requests elsewhere. A `404` or `410` from the push service drops the
  subscriber.
- **Sending**: the payload is JSON `{kind, pane, title, body, agent, at, answers, sig, url}`
  (`answers`, `sig`, and `url` are null when absent; `answers` and `sig` carry a permission
  prompt's notification buttons and signature, and `url` names a non-chat target such as a
  follow-up run; body cut to 300
  characters, Markdown marks dropped, table rows as cells joined by " · "), encrypted with
  `aes128gcm` for the browser, posted with `TTL` 12 h, `Urgency` high for every note (so a dozing
  phone is asked to deliver it at once), a `Topic` per pane (a newer push replaces one still
  waiting), and `Authorization: vapid t=<ES256 JWT>, k=<key>`
  (`aud` the endpoint's origin, `exp` 12 h, `sub` the project's address). Sends run in their own
  task.
- **What notifies** (`notify.rs`, after each monitor scan): a pane's first sighting only sets the
  baseline. Then: asking after not asking; a new last-reply hash (a reply); working, then idle for
  4 s (a stop), with the reply if it changed since the work began, otherwise the preview line;
  `repeats_reply` marks a stop whose reply was already sent, which subscribers to replies skip.
  A stuck/loop alert, while auto-fix is Prompt, is sent as a `Kind::Asking` note (the needs-you
  setting) with no dialog; a change of alert signature is a new note, and clearing it resets.
  A follow-up run's completion is a `Kind::Followup` note (`followups` preference, on by default),
  with the run page as its `url`.
- **Shell bells** (`bell.rs`): tmux's session-local `alert-bell[mobimux]` hook runs
  `<mobimux> bell` with the tmux socket, session id and active pane; `mobimux bell` leaves the
  event on `<state folder>/bell.sock` (a Unix datagram socket, `0600`), which the server reads and
  turns into a `Kind::Bell` note for that session. `Push::wants_bell` decides whether any browser
  wants it, so a hook exists only for a terminal session with no supported agent that a browser
  wants bells from, unless notifications are paused; the monitor reconciles hooks after each scan
  and after push setting changes. Hooks are remembered in `<state folder>/bell-hooks.json`
  (`0600`, removed when empty) so they can be updated or removed after a restart. The hook is in
  its own tmux array slot, leaving the user's other `alert-bell` hooks alone. Bell notes carry
  `agent: "shell"`, so the worker opens the terminal rather than a chat, and `pane`, so a device
  already showing that terminal skips it.
- **Service worker**: `push` shows the notification with `tag` = pane and `renotify`, an avatar
  drawn on an `OffscreenCanvas` (the title's first letter on a colour from its hash, as a data
  URL), `badge-96.png` (white bubble on clear, for the status bar), and skips it when a visible
  window shows that pane's chat, a subagent's, or its terminal. A tap goes to `#/chat/<pane>`, or
  to `#/term/<pane>` for a shell bell (`agent: "shell"`). It asks each visible window its
  route (`{t: "route"}` with a `MessageChannel` port; the page answers `location.hash`), since
  Chrome keeps a client's `url` at the page's first URL through hash changes; no answer in 500 ms
  falls back to that url. `notificationclick` focuses an open window and posts it `{t: "open",
  url}`, or opens one. Opening a chat closes its notifications.
- **Badge**: `syncBadge` (in `sw.ts`, and the page's in `notifications.ts`) sets the app badge
  (`navigator.setAppBadge`, `clearAppBadge` at 0) to the count of open notifications excluding
  `mobimux-jarvis-release`, where the API exists (not Chrome on Android). The worker runs it after
  showing a notification, on `notificationclick` (after closing it) and `notificationclose`; the
  page after closing a chat's notifications (closing from script fires no `notificationclose`), at
  start, and on becoming visible.
- **Page** (`notifications.ts`): `PushManager.subscribe({userVisibleOnly, applicationServerKey})`
  after `Notification.requestPermission()`, then `push_subscribe`; settings asks `push_get` for this
  browser's endpoint to show its switches. The home page's bell (`notifyBell`) asks the same, and
  sends `push_pause` or, with no subscription, subscribes with the default settings. While
  notifications are on, the bell is filled green; paused or off it is the struck-through icon,
  dimmed. `Conn.start()` processes `hello` (which sets `pushKey`) before announcing `online`, and
  the bell also refreshes on `hello`; until the server answers, its state is unknown and hidden
  rather than off. A reconnect keeps the last confirmed on/paused/off state until the new
  `push_state` arrives, so the bell does not need Settings opened to recover.

### Suggested prompts

`suggest.rs`. After each poll of a pane's transcript (not a subagent's, not an agent outside
tmux), `views::chat`, when suggestions are on and the agent is idle with a turn that ended in a
reply (`last_turn`), asks `for_turn` with the turn's key (a hash of count, prompt, and reply). The
first ask for a turn starts a job and answers nothing; later asks answer what came back, and
finishing wakes `App::chat_notify` so the chat shows them immediately. `Cache` (in `App`, by
transcript, at most 64, finished ones dropped first) holds each conversation's latest turn, a
bounded pool of warm headless RPC workers (`MAX_WORKERS = 4`, automatically reaped after 10 minutes
idle via a single event-driven timer and stopped in `suggest::shutdown` on exit), and a bounded
cache of unavailable small models (`bad_small_models`, up to 64); at most 2 jobs run at once.

Each job asks the plugin for `suggest_models` (Claude Code: the reply's model and `haiku`; pi:
`provider/model` and the receipt's `smallModel`, else the same model) and `headless_command(model,
pid, dir)`, running in `<state folder>/suggest` (0700, made so if it is not) for up to 60 s using
`aside_session()` as its JSONL wire adapter (ignoring non-JSON stdout noise and
auto-cancelling/denying unexpected interactive prompts). When `HeadlessCommand::reusable` is true
(`pi --mode rpc --no-session`, with provider extension `-e` added when needed), `WorkerPool` reuses
one warm subprocess across turns and models via `encode_reset` (`new_session`) +
`encode_headless_setup` (`set_model` + `set_thinking_level: "off"`). Plugins without in-place
session reset (`claude -p --input-format stream-json --output-format stream-json`) run one-shot
structured JSONL so unrelated chats never share context. If the small model fails with an
unavailable/404 error while the conversation's model differs, `completion` caches that small model
as bad and retries once with the conversation's model (reusing the same warm worker). `parse`
keeps up to `settings.suggest.count` (default 3, 1–10) lines without list marks or quotes, none
repeated or saved. Failures are logged and give none. `chat.suggest {items}` goes to the page when
they change (empty while working). The same `completion` runner serves explicit aside summaries.

### Queue

`queue.rs`, run after each monitor scan: per pane, the prompts, the agent process they were queued
for (pid and start time, which name one process across mobimux restarts), and whether held and
why. Each change is written whole (`write_private`) to `queues.json` beside the state file,
only when what it holds changed: the items, process, title, agent, hold, whether the agent worked
since the last send, when that send was (ms since the epoch, so the 15 s wait carries over), and
whether the head was being sent. The step that starts a send writes before it is typed. Read back
at start, a queue goes on as it was; a head that was being sent is dropped as sent and handed to
`actions::finish_prompt` (the submit check: Enter again while it sits in the input box). An
unreadable file starts empty. A scan sends the head once the agent has
been idle for 4 s, and, after a send, only once the agent worked and stopped again or 15 s passed
without it working. Before sending after a turn it checks `failed`: set, the queue is held. A
different process in the pane holds it too; a pane missing for 10 s drops it. A usage-limit wait
pauses the queue in place and its four-second idle settle starts when that wait clears. Each hold makes a
`Kind::Held` note (sent to "Needs you" subscribers). Sends go through `actions::prompt` under the
ledger name `queue` with the item's id as sequence number, so the usual submit check applies and
none is typed twice; a failed send holds the queue. Messages: `queue_add {pane, text}` (a failure
answers `queue.failed {pane, text, error}`, and the page puts the text back in the composer),
`queue_take {pane, id}` → `queue.taken {pane, id, text}` (refused while that item is being
typed), `queue_send {pane, id}` (types it now; refused if the agent changed; a failure returns
the text in `queue.failed`), `queue_resume {pane}` (refused if the agent changed). `chat.meta`
carries `queue: {items: [{id, text}], held} | null`.

### Boards

`boards/` holds one `Board` per pane, with the `AgentIdentity` that made it: `{id, title, views:
[{name, type: canvas | checklist | steps, items: [{text, detail?, done?}], at, canvas?: {html, rev,
on, values}}], layout, view, steps, focus, opened}`, checked and bounded on the way in
(`ViewIn::check`; a canvas takes 64 KiB).

- **Prompting** is `instructions.txt` (the server's instructions, before the connections) and
  `design.txt` (`board_show`'s description). Claude Code cuts each at 4,096 characters; pi shows its
  model only the instructions' first line, so that line stands alone. A test holds them to it. Claude
  Code otherwise loads MCP tools only once searched for: `AgentPlugin::mcp_always_loaded` gives the
  board tools the `_meta` that keeps them at hand.
- **Canvases** (`web/src/boardcanvas.ts`) are the one place agent HTML is drawn as its own design. A
  DOMPurify instance of its own drops scripts, links, image maps, fields, media, popovers and every
  address but `#…` and `data:image/`. `boardstyle.ts` then parses its styles with CSSOM and takes out
  what names any other address, escapes included: mobimux's own `/file` would load as the user, which
  the CSP allows. The result goes into a shadow
  root inside `.board-view.canvas`, whose `contain: strict` holds even `position: fixed` and
  `:host` rules in, and is the size container for `cqw`/`cqh`. `data-` attributes are the interface: the
  page listens on the shadow root and sets `data-now`, `data-past` and `data-on`. A `data-ask`
  button's text goes as `board_ask {pane, text}` after its two seconds in the panel; `actions::board_ask`
  reads the screen and refuses while a question is open, since the prompt's Enter would answer it, and
  leaves the voice gate closed. State lives beside
  the HTML, so a tap or `set` redraws nothing, and a page is sent the HTML of a `rev` once
  (`Board::for_page`).
- **Checks** (`web/src/boardcheck.ts`): with each report the page measures its canvases in sight (at
  most 600 elements): text size, cut-off text, WCAG contrast where the background is a plain colour,
  and button size and name. The agent gets them as `to_fix`.
- **Screens** (`boards/screens.rs`): the page sends `screen {pane, device, width, height, touch, theme,
  text, showing, canvases}` when its chat opens and 150 ms after its size, theme, sight or board
  changes. Each connection holds a `Seat`, given up when it closes, hides or shows another chat. The
  prompt handlers and Jarvis's prompts, by the `Seat` they came through, record the login a session was last
  prompted from, which outlives a connection. Every board answer carries `Screens::told`; one that
  puts up a new canvas waits up to 1.5 s for the screen in use to report it (`Screens::drawn`).

- **Agents** reach it through the gateway's socket: `mcp::session` answers `board_*` itself
  (`board_call`), before the connections, their grants and the log. The caller's pane comes from the
  kernel's peer pid, looked up again if the agent was not known yet when it connected, and must
  still hold that agent. The tools and `boards::INSTRUCTIONS` go to every agent.
- **Pages** send `board {pane, id, op}` with `op` `open`, `close`, `view {view}`, `step {view, step}`,
  `check {view, item, on}` or `toggle {view, key, on}`: absolute targets, so a repeat changes nothing, and for a board `id`, so an
  old page cannot move a new board. The chat view task sends `chat.board {pane, sub, board | null}`
  first and on each change; it looks only when `Boards::changed` (a `watch` count) moved. The page
  (`web/src/board.ts`) applies a tap at once and takes the server's board again 800 ms after the
  last one. `opened` counts moves by the agent and by words; a page that put the board aside remembers the count
  and shows it again when it grows.
- **Jarvis** gets `set_board {phrases}`: every phrase the attached board answers to, sent when they
  change and after each `set_session`, which clears them. The daemon matches a whole utterance
  (`match_board_phrase`) and sends `board {id, pane, phrase}`; mobimux moves the board
  (`Boards::said`) and answers `action_result {id, status, text}` with what to read aloud. The
  request runs as a generation, so hearing goes on. In Standby the daemon normally drops what it
  hears over Jarvis; `_board_reading` lets it through while a board is read, and phrases that are
  his own echo (`is_tts_echo`) neither move the board nor wake him. No words but a match leave the
  daemon.
- **Saved** whole to `boards.json` (`write_private`) 300 ms after a change by a thread that exists only while
  there is something to write, so neither a tap nor the mic waits for the disk. `observe`, after each
  monitor scan, drops a board whose pane holds another agent, or none for 10 s.

### Follow-ups

`followups.rs` holds an `Engine` in `App`: the saved runs (`followups.json`, only runs still going
or awaiting their completion notification; finished runs are dropped the next time a run starts)
and a per-pane trigger track. `Store` holds one
`followup_defaults: FollowupConfig`: the reviewer list (id, name, agent, model, prompt; at most
four, starting with Code, Performance and Document reviewers) and the action options
(`FollowupActions`, each absent until configured). `FollowupActions` has a `branch`, an `ai`
(`AiAction`: name, agent, model, prompt), `add`, `commit`, `push` and `shell`; `any()` includes
them all. A session's choices are a `SessionFollowups` in its `@mobimux-followups` tmux option:
per-reviewer `{enabled, agent, model, prompt}` overrides, per action `{enabled, options}`
overrides, and `files_changed`. `SessionFollowups::effective` fills in the defaults: a reviewer is
on only when its override says so, and an action is on only when its toggle says so; an action's
options are its override, else the default, else the built-in default.

**Trigger.** `Engine::observe` runs after each scan with `settings.followup_defaults`. For each
pane not marked as a follow-up agent it computes the session's effective reviewers/actions. A session with any on is
active; a baseline is needed when its files-changed condition is on or an enabled `git add` is not
`-A`. The stop is the same as `notify::Watch`'s: after the agent worked, once it has been Idle for
`notify::STOP_QUIET` (4 s). Working sets worked, Asking clears it, and an agent first seen Idle is
not news; a stop after a failure or interruption still counts. A transition into Working asks the
monitor for a baseline (`Event::Baseline`; `followups::capture_baseline` runs `git::snapshot`);
switching a baseline-needing choice on mid-work takes one then (`Engine::note_session`). At the
stop, an active session with its files condition met (or off) produces a `Trigger`. `start_run`
checks no run is active for the session, snapshots the folder again for the run's baseline, and
creates the enabled reviewers with `actions::create_on` on the parent's tmux server, with no
labels, the chosen agent/model/prompt, a prompt containing the parent, baseline and changed files,
and the `@mobimux-followup` option (`FollowupInfo`: run, reviewer id/name, parent session id and
pane, project folder). The run stores the effective `post_actions`, so later default or session
changes do not alter it. `SessionFollowups.project_dir` is the required per-session project
folder (empty blocks runs); `project_dir` resolves it and is used for baselines, `Run.cwd`,
reviewer/remediation working folders, and the `parent_guard` busy check. `create_on` sets it from
the creation directory, then applies any project folders of the labels the session starts with
(last non-empty wins). Labels keep their folder in `Data.label_projects`; `set_labels` applies a
newly added label's folder once, and `LabelApply` pushes it to every live session with the label.
`save_session` refuses to enable reviewers/actions with an empty or missing folder, `Engine::observe`
does not trigger one, and `start_run` refuses it. A run is one per session at a time; a trigger
while one is active is skipped.

**Run state.** `followups::update` runs after the tree's panes are set: it matches each reviewer's
pane to the scan (starting, working, asking, idle after working, ended, failed) and saves changes.
A reply is evidence of work too, so a turn that works and goes idle between two scans still
completes. When every reviewer is idle, `update_states` returns `RunStep::StartAi` once; `start_ai`
saves `Run.ai` (another `RunReviewer`) before creating the session, so overlapping scans cannot
start another. The same scan-driven transitions then track it; only its idle state releases
`RunStep::Finalize` to the git and shell actions. Ended and failed remediation stop those actions.
AI starts and final actions run in background tasks, serialized per run by `finalizing`. A saved AI
phase still active when `Engine::open` runs is marked failed: its tmux session may have continued
while mobimux was down, so it is neither resumed nor repeated. `Run.actions_started` is saved
before the git and shell actions, and a run reopened with it set reports the interruption instead
of running those actions again.

**Post-actions** (`git.rs`): `git::snapshot` records HEAD, `git status --porcelain -z`, a content
hash per changed path (the diff's per-file sections, and untracked files' sizes and mtimes), and a
fingerprint of them; `Baseline::changed_files` compares two snapshots, so a turn's files are told
from files already dirty before this run. `git::branch` validates and runs `switch -c`; `git::add`
stages the run's changed paths or `-A`; `git::commit` is a no-op when nothing is staged and
otherwise runs `commit -m`; `git::push` always names one refspec: the current branch to its upstream, or, with a
branch action, the new branch to `origin` with `-u`; force is `--force-with-lease`. `git::shell`
runs `$SHELL -c` in the folder with no TTY, a timeout and 64 KiB of output. Before AI,
`parent_guard` requires an idle parent and no working agent in the folder; for a run with git
actions, the snapshot must also match the run's baseline. An enabled `ai` action starts when at
least one live reviewer session associated with the parent and its project folder has a
transcript. `live_reviewers` scans the scan's pane map for `FollowupInfo.parent ==
run.parent_session_id` on the run's server, excludes `reviewer == "ai"` and reviewers whose
`FollowupInfo.cwd` (or, for older sessions, their pane path) differs from `Run.cwd`, and reads
`Agent.transcript()`, the same plugin-resolved path chat uses. It includes reviewers from any run and needs no tmux command or run-history
fallback. `ai_prompt` lists each reviewer's name, agent, state, session, pane and transcript
path; it does not embed reviewer replies or a parent transcript. With no associated reviewers,
or none with a transcript, `update_states` records a skipped `RunReviewer` (idle, no pane) and no
session is created. It starts its own session through `spawn_followup_session` and
`actions::create_on`, with the same plugin model validation as a reviewer and `FollowupInfo` so it
never triggers follow-ups. `ai_prompt` carries the configured prompt, run and folder, baseline
commit, changed files, and instructions to read the transcripts and edit without committing,
pushing or ending the session. Like every new session's first prompt, it is pasted through tmux's
input buffer once the agent is ready, never passed in argv, so a long command line cannot get the
process killed at exec. `Run.ai_baseline`
holds the pre-remediation snapshot; its difference from the final one joins the run's changed files
for a selective `git add`. `run_actions` repeats the parent guard, then executes git branch, add,
commit, push and shell in that order. AI and action results are saved on the run, and the
completion note (`Kind::Followup`, `followups` preference, `url` `#/followups/<id>`) names the
session and opens the run page.

**Subprocesses.** `scan` keeps the scan's `ProcTable` and, for each pane, `subprocess_rows` walks
`pane_pid` with `subtree_with_depth`: a depth-first, parent-before-child list bounded by
`MAX_WALK_NODES` (256) and `MAX_WALK_DEPTH` (8), with a truncation flag. Both process walks order
each parent's children with `children_by_age`, by `(start, pid)`, so platform hash-map iteration
cannot reshuffle sibling rows between scans; a new process sorts after its older siblings and a
pid breaks equal start times. A zombie has exited and
is not a live process, so the platform scans leave it out (Linux `/proc` state `Z`/`X`, macOS
sysinfo's zombie status). The pane process and its
own agent are left out, as is every ancestor between the agent and the pane (`ancestor_pids`): a
wrapper that launched the agent is not its subprocess, while the agent's own descendants and
sibling work under the pane stay. mobimux's own `mobimux mcp` (`procs::is_own_helper`) is left out
too: every connected agent has one, so counting it would offer
End subs in place of End on every row. Each row carries pid, parent pid, depth, `comm`, and a kind: a plugin match is the
pane's `agent` or a `subagent`; a direct child of the agent is a `tool`, or a `subagent` when its
arguments name a pi runner, or a `task` when the plugin's `runs_task` matches one of the agent's
background tasks. Only direct children have their arguments read (`procs::args`), at most
`MAX_INSPECT_CHILDREN` (64) per pane per scan; full command lines are not part of the tree. The
rows ride on `TreePane.subprocesses` with `subprocesses_truncated`; `tree.ts` renders the
collapsed per-pane entry at the bottom of the agent's group, below its subagents and background
tasks, and remembers its open state in `mobimux.openGroups`.
A tap on a process row sends `process_info {pane, pid}`; `actions::process_info` revalidates the
pid with `check_subprocess`, scans the process table and reads that one process's arguments, then
returns its identity, parent name, start time, bounded descendant count and full arguments as
`process_info`. Linux reads `/proc/<pid>/cmdline`, whose NUL-separated argument boundaries are
exact. On macOS, sysinfo's `KERN_PROCARGS2` reader skips empty arguments and can shift environment
entries into `cmd`; the server compares its argv with `/bin/ps -ww -o args=` and, when they
differ, marks the argument list unavailable instead of sending false boundaries or environment
values. The page keeps answers in a map pruned to the subprocesses in the current tree on every
render, so an open row is not evicted and a departed process cannot grow it; it renders each exact
argument as its own text node and omits the argument section entirely when the boundaries are not
trustworthy. The process's working directory is never read, and environment values are never shown. The
details put each identity fact on its own `Key: value` line above the arguments. No timer polls
for details; each expansion fetches once, and an error stays with the row. Each process row swipes left to **End**: the
first tap arms the button (its label becomes **Confirm**) and the second sends
`end_process`; the server checks that the pid is a live descendant of the pane, not the pane or
its agent, before `procs::terminate` signals it. No confirmation sheet opens. Every End action
on the home page uses the same two-tap idiom: the session End and End subs swipe actions, the row
and gear menus' End items, the selection bar's End, and an aside's End/Delete aside. The selection
bar's armed button disarms after a few seconds or on another selection action; closing a swipe
tray or menu disarms its buttons. The armed Confirm label is highlighted by a CSS glow animation
that fades over two seconds (disabled for reduced motion).
`tmux_close_scope` (`actions.rs`) mirrors `endsWholeSession` (`web/src/sessionpanes.ts`):
ending a primary agent row or a sole pane targets the whole session (all its panes, their
subprocesses, reviewer/remediation sessions, asides, then `kill_session`), whereas ending a nested
pane or one pane of a multi-pane shell session targets only that pane (its own subprocesses, any
asides forked from its transcript, any reviewers whose `parent_pane` matches it, then `kill_pane`),
so sibling panes and the parent agent session keep running. `end_process_tree` walks the target
panes' direct children (and agent children), signalling each subtree while sparing the pane and its
agent. **End subs** (`end_subprocesses`) runs that scoped tree without closing asides, ending
`mobimux mcp` (the agent would lose its connections and boards) or killing the pane/session. Asides are found by matching their `AsideInfo.of` transcript against the target
panes' transcripts on any tmux server. A session that is itself an aside or a reviewer has no such
children, so ending it leaves its parent and siblings alone.

**Tree and page.** A reviewer or remediation session's `FollowupInfo` gives its parent session id
and pane; `build_tree` resolves the parent key and marks the session `parent`, `parent_pane`,
`reviewer`, so
the page nests it under the parent agent's row (or at the top level, marked, when the parent is
gone). `Tree.followups` carries the newest runs as `RunView`; `followups.ts` renders the run
page (including `RunView.ai` for remediation's live state and result), the Settings defaults popup
(reviewer names and action names with a ⚙ each, no on/off switches), and the swipe-left
per-session sheet (every reviewer and action with a switch and a ⚙, plus the files-changed switch
and Run enabled reviewers & actions now). `followupMarks` builds the home-page row's icons from
the same `normalizeFollowups` and `effectiveReviewers` the sheet uses, so a reviewer counts only while it
is on and still in the defaults, as in `SessionFollowups::effective`; `tree.ts` puts them at the end
of an agent row's `row-bottom` (not for reviewer sessions), with `running` while a
`Tree.followups` run for the session is active; `statusMarks` puts the git status mark before
them in the same group. Option sheets have no Save or reset buttons:
changes are saved as they are made, and a reviewer/action whose effective values differ from the
defaults gets the same "≠ default" mark as notification switches, as a button that restores the
defaults. Reviewer and AI remediation model pickers use the same `models` request and the same
`modelselect.ts` control as the start sheet. The control is a button showing the current choice;
it opens an `openSheet` popup with a search field and the already-delivered models.
`modelsearch.ts` filters them by every whitespace-separated term, case-insensitively, with no
request while typing.
**Default** is a row when the search is empty or matches it; a selected model stays visible when
the filter excludes it. The list
renders at most 200 matches at a time with a count, so a narrower search reaches the rest. **Set**
commits the choice and closes; with no row chosen it shows "Select a model first." and stays
open; **Cancel** changes nothing. `modelsearch.test.ts` covers the filter.
`modelaction.ts` is the running session's variant (sharing the pure `modelLabel` helper in
`modelsearch.ts`): `changeAgentModel` asks `models {agent, req, pane}` (the server
resolves the list in that pane's folder, so its agent's extensions count), opens the same popup
with `allowDefault` off and loading updates, and sends `/model <model>` through the ordinary
prompt path. `modelselect.ts` can open itself, update an open list in place, and show a loading
line. **Context and tokens** (`usage.ts`) uses `changeAgentModel` for the current-model button
directly under **Compact** (keeping the sheet open and updating live from `chat.usage` and
`chat.meta`). The chat title's session sheet (`chat.ts`) edits only the session name and the project
folder; `sessionstate.ts` keeps one `SessionFollowups` object per session key for all three
surfaces (Follow-ups, the chat title's session sheet, and the session settings pane). Edits
mutate that object, notify every open surface, and save through `followup_session_save`; the
server's tree and `chat.meta` updates refresh the same object in place, and a rename moves it to
the new key. `projectfolder.ts` builds the shared input, explanation and clearing behaviour.
`followup_defaults_save`, `followup_session_save` and `followup_run` are the page's messages.

### Stored sessions and recovery

Each plugin owns its transcript roots, record summary parsing, resume arguments and verified
transcript deletion. Its `Discovery` cache checks file mtime before canonicalizing during cutoff
scans, rejects symlinked groups or files resolving outside the canonical roots, tracks filesystem
identity, modification time and size, and verifies an anchored prefix before reading new complete
JSONL records from its byte offset (assuming append-only or atomic-replacement writers). An
identity, truncation, or prefix change rebuilds the summary, including for equal-size or larger
atomic replacements; incomplete lines longer than 1 MiB are discarded and resynchronized at the
next newline so partial buffers stay bounded. At most 2048 sessions per plugin are cached, keeping
only lightweight metadata (last prompt, cwd, title, time and session id) with no in-memory message
body cache. `restore.rs` runs listing, live-path deduplication, and remembered tmux-name lookup inside a single
blocking task serialized by an app-wide scan permit (snapshotting live transcripts and
`Journal::last_sessions` once for O(past + live) work), and `server.rs` tracks all unlocked
background request tasks under `UnlockedTasks` (coalescing `past_sessions` through one watch worker
per connection with backpressure rechecking and bounding concurrent background tasks) so locking or
disconnecting cancels pending tasks, skips unstarted side effects, and suppresses late replies.
Home page search filters live sessions client-side and, only when **Past sessions** is expanded
and loaded, also filters the loaded past-session cards client-side within the currently loaded
scope (`30d` or `all`) without sending requests to the server; past rows precompute display and
search text once, memoize DOM renders across live tree updates, and paginate long rendered lists.
Resume validates that the requested path is still in the owning plugin's directory, then rechecks
live agents inside an in-flight lock before starting through `create_resumed_on`. An outside match
answers its read-only key; an in-flight match never spawns another agent. Monitor scans forget
completed entries and expire abandoned ones after two minutes. The most recent journal naming that
transcript supplies the session name when it is free (falling back to the transcript's own title
when free). Deletion reserves the canonical path in `app.resuming` under the lock (refusing live,
resuming, or already deleting transcripts), opens the verified parent group directory with
`O_DIRECTORY | O_NOFOLLOW` inside the canonical root, verifies the regular-file basename with
`statat(..., SYMLINK_NOFOLLOW)`, re-checks the unlocked phase guard, and unlinks via `unlinkat` on
the pinned directory descriptor before evicting the entry from the cache.

`recovery.rs` keeps `snapshots.json` through `Journal` in `App`. Per server and tmux session it
records owned/archived state, labels, pins, Jarvis choices, follow-up choices, aside/reviewer roles, and every
window's index, name and exact tmux layout, then each nested pane's index, folder and either a
plain-shell marker or verified plugin id, canonical transcript and model. Topology—not the
snapshot time or dynamic agent state—is compared. A changed topology is recorded at most once an
hour after five quiet seconds; an unchanged topology writes nothing, an empty scan never replaces
the last non-empty snapshot, and shutdown flushes a pending one. Only the 20 most recent snapshots
are retained. Home offers recovery when zero panes coexist with a non-empty snapshot; dismissal is
in memory. `recovery_list` supplies the saved snapshots; `recovery_backup` invokes
`Journal::backup_now` on a blocking thread (bypassing the hourly/debounce gate, keeping unchanged
and empty invariants, and returning `recovery_backed_up {saved, snapshots, error?}`); `recover {at,
choices}` uses the chosen
snapshot and named session selections/new names, never browser-supplied paths or commands. Asides
are refused server-side, live transcripts return their current pane, and other selected panes
rebuild through `new-session`, `new-window`, `split-window`, `rename-window` and `select-layout`
with separate argv and `App::pane_env` (`-e`).
Follow-up/reviewer defaults are only a frontend default; any explicitly selected reviewer can be
recreated. Saved non-agent panes receive only `$SHELL` in their saved cwd. `recover` reports each
session's pane or error, including whether the first pane opens a chat or terminal, and reapplies
saved labels, pins, Jarvis choices, archive and follow-up metadata. One recovery guard removes every transcript
registered by a failed recovery; successful starts remain until reconciliation.

### Usage limits and idle re-prompting

The connector gives each local `Agent` its plugin's verified `UsageLimit` (including any
plugin-reported `AgentTimer` with its target time and cancel keys) and latest-turn tool count.
Transcript errors keep their raw structured value separately from display text, so nested reset
fields survive formatting. For screen-only agents, the screen hash is the same-turn progress
fingerprint; otherwise the transcript tail's progress is used. `usage.rs` persists
`usage-limits.json` only when the schedule changes. A pending record holds the pane, matched text,
agent identity, canonical transcript, user-turn fingerprint, turn progress, automatic-turn stage,
due wall-clock milliseconds, originally detected default due time, whether the user set a custom
time, an optional short settle window after cancelling an agent-managed timer, retry count and
whether its sequence is finished. Timed limits use reset plus two minutes; generic ones use 120s,
300s and 3600s before stopping after three attempts. The expected prompt and response from
mobimux's own continue advance the same pending sequence's baseline and preserve its retry count;
a different or later user turn clears it. Unchanged exhausted/finished screens cannot re-arm.
Before any send, reschedule, or timer cancellation, process identity, transcript, user turn,
progress and non-working state must match; a screen-only user's terminal activity changes progress
and cancels too. Fresh plugin dismiss keys run first, then `continue` uses the exact-once prompt
ledger. Direct user prompts and queue-send-now cancel. `usage::View` enriches the pending record
with live `agent_timer` details from the latest scan and supplies the home/chat clock time,
countdown, and Cancel / Retry at… (`usage_reschedule`) / Resume now actions. When the user
cancels an agent-managed timer (via `usage_reschedule` or `usage_cancel` with
`cancel_agent_timer`), the plugin's `cancel_keys` run against the tmux pane and a brief idle
settle window absorbs the resulting footer/status update on the same user turn without losing the
chosen schedule or cancellation. Queues and follow-up triggers receive a wait set and retain,
rather than drop, held work.

`idle.rs` adds `Settings.idle_defaults` (off, 60s, `continue`, three attempts, stop-without-tools
on) and optional `SessionConfig` overrides in `@mobimux-idle-reprompt`. The global defaults are
validated in the store; session saves validate effective values, write tmux and disarm an idle
session. `Engine` tracks worked-then-idle sessions only: startup/idle toggles start no delay,
questions/errors/usage waits/queues/follow-up runs/asides/reviewers do not fire. Follow-up delay
is bounded below its four-second trigger settling plus one second, and active runs are checked on
every scan. Firing records progress and increments the consecutive count before sending. Every
fire takes a fresh application sequence for the prompt ledger, independent of user resets. A reply
advancing progress with no tools stops when configured; reaching the configured maximum stops
too. Browser user prompts reset the count and stopped state. `TreeAgent.idle` carries a stable
absolute due time and count, which does not republish the tree each second; `TreeAgent.usage_limit`
carries the pending wait to both home and chat. Frontend timers change only the countdown text.

### Agents outside tmux (view only)

`monitor::outside_agents`: the user's agent processes (`procs::owner`) that have run 30 s, with
no tmux pane process or tmux server among their ancestors (`ProcTable::has_ancestor`, up to 64
levels; deeper counts as inside), oldest first, at most 20. They are most likely run by another
application, so mobimux treats them with the lightest touch, as a reader only:

- **Never**: typing, keys, signals, resizing, opening its terminal, answering its prompts,
  asides (a fork writes a new session file into the agent's own session directory, where the
  application that runs it would find it), or any write in the agent's folders or its session
  directories. No offer to move it into tmux.
- **Reads**: only what the scan already reads (the process table), the agent's own records (Claude
  Code's `~/.claude/sessions/<pid>.json`, the pi extension's receipt) through `locate` with
  `records_only` (no folder guessing for pi: without a receipt it is not listed), the end of its
  conversation when its length changes (the preview), and the whole conversation while its chat is
  open. Its state is what its records report, else working while the conversation grew in the last 3
  s (the file's modified time).
- **Kept apart**: `App::outside`, keyed `proc:<pid>-<start time>`, never in the panes map. Every
  action, the queue, notifications and Needs you read the panes map, so none can reach one;
  `views::chat` reads it as `Target::Outside` (no screen, queue, footer or commands; `outside:
  true` in `chat.meta`), and `server::folders` uses its folder for file links.
- **Shown**: `Tree.outside`, a collapsed group at the end of the home page; `asking` shows as
  "waiting". Its chat is read only like a subagent's (`readOnly` in `chat.ts`), with a note in
  place of the composer, and no terminal link.

### Asides

`aside {pane, at, mode, question}` asks `actions::prepare_aside` to read the conversation through
its connector. `selected_turn` validates that `at` names an assistant event, finds its surrounding
user prompts, and keeps all user/assistant text without a character limit; `render_events` reduces
tool calls and results to one summary line each. Summary mode first runs the plugin's small
headless model over the entire rendered conversation (goal, decisions, files and state), reporting
`aside_progress` stages `summarizing` and `starting`; preparation failures create no session. For
`fork` mode, `prepare_aside` also passes the parent's parsed events so the aside view opens with
the forked history immediately. The server, not browser-supplied quotes, supplies this context.

The `Tmux` connector delegates `aside()` to `Asides` (`src/connectors/aside.rs`), which asks the
parent's plugin for `aside_command` and `aside_session` and spawns the agent directly with piped
stdin/stdout/stderr (never a tmux session or terminal): `pi --mode rpc` (`--no-session` for turn
and summary, `--fork <transcript> --session-dir <scratch>` for fork, `--tools read,grep,find,ls`)
and `claude -p --input-format stream-json --output-format stream-json --verbose
--include-partial-messages --no-session-persistence --permission-mode plan --permission-prompts
none` (`--resume <id> --fork-session` for fork, inheriting `CLAUDE_CONFIG_DIR`). Every protocol
detail lives in the plugin's `aside.rs`, including encoding prompts, steering, interrupts, and
`/model` switches, parsing thinking deltas and completed assistant/tool events into `Ev`, and
immediately cancelling/denying any unexpected interactive dialog or permission prompt. The first
prompt (quoting the selected turn and optional summary, asking not to change files) goes directly
over stdin as one JSON line — no tmux paste, no startup race, no argv length limit, and no
persisted file in the agent's own history. Temporary fork scratch folders under
`aside-scratch/` are deleted on close and swept on startup; `Asides::shutdown` kills all live
aside subprocesses when mobimux exits.

Chat views read managed asides through `read_conversation(after)` woken by `App::chat_notify`,
appending only new events (`chat.append`) in O(1) without rewriting the DOM, while live thinking
excerpts update the typing bubble. `chat.meta` lists asides (pane, at, question, state, unread);
chat shows each under the reply at `at`, or under the first later reply in view in that turn. The
tree nests them under the parent pane while that conversation remains open. **Unread**: each aside
keeps `seen_hash` in memory, updated via `Connector::mark_seen` when the user views it idle; an
idle aside whose preview is an answer (not the user's prompt) with another hash is unread.

### MCP gateway

The design and its reasons, threats and sources: [MCP.md](MCP.md). Here, how it is built
([src/gateway/](src/gateway/)).

- **Two halves of one MCP server.** `mobimux mcp --agent <plugin id> [--state <folder>]`
  (`mcp::stdio`, handled in `main` before logging starts, since standard output is the protocol)
  is what the agents run; `--state` is given only when mobimux's state folder is not
  `~/.local/state/mobimux`, since the agent's environment is its own. It connects to
  `<state folder>/gateway.sock` (0600; `mcp::serve` serves only a peer the kernel names as the
  same uid, by `SO_PEERCRED`), sends `{"mobimux":1,"agent":…}`, then carries newline-delimited
  JSON-RPC both ways, at most 32 MiB a message. Without mobimux it answers `initialize`
  (instructions saying mobimux is not running), `ping`, `tools/list` (`[]`) and fails
  `tools/call`; it tries the socket again 2 s after losing it, doubling to 60 s while mobimux
  stays away, and at once whenever the agent sends something. Connected again, it replays the
  agent's `initialize` (id `mobimux-replay`, its answer dropped) and `notifications/initialized`,
  and sends the agent `notifications/tools/list_changed`. Requests mobimux had not answered when
  it went fail with -32603; a request the agent cancelled is not waited for.
- **The socket's side** (`mcp::session`): one task per connection. The caller's session comes from
  the peer pid's ancestors (`procs::ancestors`, one process read at a time, in `spawn_blocking`
  once per connection) against the sessions' and outside agents' process identities. It answers
  `initialize` (`tools.listChanged`; the client's protocol revision when known, else the newest,
  `2025-11-25`; the instructions from `Gateway::instructions_for`), `ping`, `tools/list`, and runs
  each `tools/call` in its own task, at most 8 at once per session (more wait), aborted by
  `notifications/cancelled`, sending `notifications/progress` with the call's `progressToken`
  while it waits. A result over 32 MiB is replaced by an error, which `mobimux mcp` could not read.
  `Gateway::tools_changed` (a broadcast) becomes `notifications/tools/list_changed` once the
  session is initialized.
- **Records** (`gateway.json`, 0600, nothing secret): accounts (`{id, kind: google | oauth, server
  {issuer?, names_itself, authorization_endpoint, token_endpoint, revocation_endpoint?,
  registration_endpoint?}, scope,
  resource, client_id, registered_for, email, sub, signed_in, problem}`), connections (`{name,
  description, account, upstream: {kind: remote, url} | {kind: google_drive}, tools, tools_error,
  classes {tool: class}, grants {read|write|outbound: allowed|ask|denied}, offered {agent: bool}}`),
  and each agent's own MCP servers (`routes {agent: {checked, servers [{name, reaches?}],
  error}}`: `reaches`, the server's address as scheme, host, port and path, nothing else of its
  command line or query, which can hold a key). A connection's tools are its server's last
  `tools/list`. `saved` serializes under the gateway's lock and
  writes after letting it go, in order (a save never lands over a newer one), so calls and pages
  go on while it syncs.
- **Vault** (`vault.json`, 0600): a random 256-bit data key, sealed once per passkey (`wraps
  {passkey id: …}`) with AES-256-GCM under HKDF-SHA256 (salt `mobimux vault v1`, info
  `wrap:<passkey id>`) of that passkey's PRF output, whose input is `PRF_SALT` (`mobimux vault v1`,
  sent as `auth_options.prf`); and `records {id: …}` sealed under the data key with AAD
  `record:<id>`. Each seal is `{nonce, data}`: a fresh 96-bit nonce and the ciphertext with its
  tag, base64url. An account's record `account:<id>` holds `{client_secret, refresh_token}`. The
  data key lives only in memory, from an unlock's PRF until mobimux stops.   `offer` opens the vault (`Opened`), wraps the key for another passkey while open (`Added`), or,
  when asked (`create`, triggered automatically when adding a first connection that signs in), makes it
  (`Created`); an unlock alone never makes one (`NoVault`). A
  file that does not read is left alone: the vault then refuses every unlock and change, saying
  so. `auth_remove` is refused for the last passkey that wraps a vault holding records
  (`Gateway::check_passkey_removal`). `Secrets`, `oauth::Tokens` and `oauth::Client` wipe their
  secrets when dropped; access tokens are `Zeroizing`.
- **OAuth** (`oauth.rs`): authorization code with PKCE S256 and `state` (24 random bytes), the
  redirect `<page origin>/oauth/callback`. Google: Google's endpoints, the owner's client,
  `access_type=offline`, `prompt=consent`, `include_granted_scopes`, `login_hint` after the first
  sign-in, scopes computed per chosen Google service (`openid email` plus `gmail.modify`, `drive`,
  `calendar`, and/or `documents`, adding `drive.metadata.readonly` for Docs-only accounts so shared
  documents are detected); `Account.granted_scopes` records the scopes actually granted on the last
  completed sign-in, and an in-memory monotonic `auth_rev` rejects older overlapping sign-in flows
  before and after token exchange; the ID token's `sub` and `email` are read
  from the token endpoint's answer (TLS to Google is its proof), and a later sign-in with another
  `sub` is refused. MCP servers: protected resource metadata (RFC 9728; from the 401's
  `resource_metadata`, else the well-known paths), which must name this server as its `resource`
  (§3.3); the authorization server's metadata (RFC 8414, then OpenID), whose `issuer` must be the
  one named (§3.3); S256 required; dynamic client registration (RFC 7591, a public client) unless
  the owner gives a client; and `resource` (RFC 8707) on every request. Only `https`, or `http` to
  loopback, is fetched, and an address the metadata names may be on loopback only when the MCP
  server is. The HTTP client follows a redirect only within the same scheme, host and port, at
  most 5. A sign-in (`Flow`: account, device, verifier, redirect, and a client registered for
  that redirect) lasts 15 minutes, at most 8 at once, finishes once and only for the device that
  started it, and only when its answer's `iss` (RFC 9207, passed on by the page) is the account's
  issuer, or absent from a server that does not say it always sends one; the account takes a
  newly registered client only when its exchange works. The
  page's `signed_in` is answered once the tokens are kept; the connections' tools are listed
  after, in the background. Access tokens live in memory and are refreshed 60 s before they
  expire, one refresh at a time; what a refresh got is kept only if the account still holds the
  refresh token it used. `invalid_grant`, or a fresh token refused again, marks the account signed
  out with the problem and notifies, once; a signed-out account's calls then fail at once, with
  nothing sent.
- **Remote MCP** (`remote.rs`): streamable HTTP, answers as JSON, a batch, or server-sent events,
  read until the request's answer (each byte searched once for an event's end). `Remote::connect`
  asks `server/discover` whether the server speaks the stateless protocol, `2026-07-28` (10 s to
  answer); any answer but a yes, a 401 or no connection falls back to `initialize` with
  `2025-06-18`. The outcome is a `Session`, cached per connection, kept only while the connection is
  there with the same address.
  - Stateless: every request carries `Mcp-Method`, `Mcp-Name` and, in `params._meta`, the revision,
    mobimux's name, and that it can show a form (`elicitation.form`). Arguments the tool's schema
    marks `x-mcp-header` go into `Mcp-Param-…` headers too (`header_args`); a tool that marks them
    wrongly is left out of the list. Closing the request cancels a call.
  - With a session: `notifications/initialized`, then `Mcp-Session-Id` and `MCP-Protocol-Version`
    on later requests. A `tools/call` dropped before its answer (the agent cancelled) sends
    `notifications/cancelled`, since a closed request is no cancel there.
  - A 401 is `Unauthorized` (with the challenge); a 404 on a session, or a stateless server that
    does not speak the revision any more, is `Gone`; a call retries once after a fresh token or a new
    session. Errors leave the server's address out.
- **A server's own question** (form elicitation): a stateless `tools/call` answered with
  `resultType: "input_required"` gives `Called::Asks(Question)`: its message, title and choices
  (`enum` with `enumNames`, `oneOf`, a boolean, or an empty form's **Allow**), less those that
  start with `DENY`. `call_inner` puts it to the owner through the same `ask` as a class set to Ask
  (`PendingInfo.question`), then goes round its loop, so the connection, its grants and the vault are
  looked up again, and sends the call once more with `inputResponses` and the server's
  `requestState` as it came, only to the address that asked. A no sends nothing: the server has run
  nothing yet. At most 5 questions a call; a message shows its first 4,000 characters, a form has at
  most 12 choices.
  A server's address (`remote::open_url`) is https, or plain HTTP to this machine or the local
  network: `localhost`, a `.local` name, or a loopback, private (RFC 1918), link-local or unique
  local address, judged by the address's own host, not what it resolves to. It never holds a user
  name or password, which reqwest would send as Basic auth on every request, and which would sit
  outside the vault. A request with a token goes only where `oauth::secure_url` allows (https, or
  http to `localhost`, `127.0.0.1` or `[::1]`), so a server on plain HTTP elsewhere is only ever
  reached without one. `add_remote` probes the server first, with no vault: a server that answers
  is saved at once, with no account, and the probe's session lists its tools and is kept for the
  first call; one that answers 401 must pass `remote::may_sign_in` (the same rule as
  `secure_url`), then needs the vault open (else `Locked`), and only then is discovered and
  registered with. A plain-HTTP server that later answers 401 fails the call, since its
  connection has no account to sign in with. The static Linux build resolves names through musl,
  which skips nsswitch's mDNS: there a `.local` name resolves only if the system's DNS resolver
  answers mDNS, or it is the machine's own name, which systemd-resolved answers; an address always
  works.
- **Drive** (`drive.rs`): `Upstream::GoogleDrive` is Google's stateless server (`DRIVE_MCP`; the
  `drive_mcp` field lets tests put a stand-in there), called without a `server/discover` first.
  `drive::tools` swaps its `download_file_content` for mobimux's `download` and `upload` when the
  tools are listed. `drive::request` turns a call of those two into the one Google gets, made once
  per call, so a call that goes again after Google's question carries the same arguments even if
  the file changed; `Request::finish` writes a download's content (structured, JSON text, or a
  resource blob). Paths on this machine are absolute and, after following links, outside any hidden
  file or folder and mobimux's state folder (`keep_out`). A download becomes a new file, `0600`,
  opened with `O_CREAT|O_EXCL|O_NOFOLLOW`; an upload reads at most 7 MB in `spawn_blocking`.
  `Gateway::drive_shared` asks `get_file_permissions` about `drive::lands_in`'s file or folder, and
  counts anything but the owner's permission alone, an error included, as shared.
- **Tool lists** are read again whenever the vault opens (`refresh_tools`), on sign-in and on
  request; a list that did not change is not saved, nor told to the agents.
- **Calls** (`Gateway::call`): `<connection>_<tool>` is split at the first `_`; the connection must
  be offered to the caller's agent (`offered`: the owner's choice, else off when the agent's own
  servers include one that reaches the same upstream). The tool's class is the owner's, else
  `auto_class` (Gmail's sending tools, Calendar's `respond_to_event`, Drive's `drive::OUTBOUND`,
  else a sending verb at the start of the name, else `readOnlyHint`). Calls that reach others are
  upgraded to outbound: Drive writes into a shared folder/file (`drive_shared`), Calendar writes
  with other attendees (never trusting caller-supplied `self`) or on another calendar than the main
  one (`google::calendar_args_reach_others`), or on an event that Google's `get_event` does not say
  is the owner's alone (`event_has_others`), and Docs `update_doc` calls with person
  mentions/comments or on a shared document (checked with `drive_shared` when `granted_scopes` allow
  it, else counted as shared). Both local argument checks and dynamic checks resolve before
  `Grant::Ask` so shared writes prompt at most once. `Gateway` also maintains per-agent voice gates
  keyed by stable `AgentIdentity`. Active turn gates persist privately in `voice-gates.json` across
  restarts, and that file is removed once empty. Short-lived pending-pane and starting-session gates
  cover a voice-started session while it comes up. `Gateway::observe_agents` runs immediately after
  `App::set_scan` on each monitor scan, migrating pending gates and clearing turn gates on
  completion; typed, queued, or above-threshold voice prompts also clear them. `mcp::session`
  resolves display name, `AgentIdentity`, and `Caller.pane` from the peer pid's ancestor walk
  (retrying on `tools/call` when a gate is active and identity was not yet known), letting calls
  match a pending-pane gate before its first scan migration. Under an active voice gate (or for an
  unattributed caller while any voice gate is active, failing closed), `Grant::Allowed` escalates to
  `Grant::Ask` for that turn with `PendingInfo.voice_gate_reason` and `allow_always = false`, while
  `Grant::Denied` remains denied and `Answer::Allow` on a base-`Ask` class persists the base grant
  without lifting the current turn's voice gate. Denied fails immediately. Ask adds a `PendingInfo`
  (removed however the wait ends; at most 16 at once, more are refused), with its arguments as
  `{name, value, cut}` (extracted Calendar attendees and Docs mentions/assignees first as `reaches`,
  then `to`, `cc`, `bcc`, `attendees`, `assigneeEmailAddress`, `email`, `role`…; each cut at 300
  characters, at most 32), sends a push (one a minute while others wait), and waits for `answer` as
  long as `Data.unanswered` says (`{then: deny | once, secs}`, 30 to 600; the page's `unanswered`
  op). `PendingInfo` carries `then` (always `deny` for a server's question or under a voice gate)
  and `left_ms`, counted as it is sent, so the page's countdown needs no shared clock. At the end
  the wait takes the call's sender under the lock, so an answer either came first and holds, or is
  refused as too late; a call that then runs is logged with `unanswered`. An account's connection
  then waits up to 10 minutes for the vault. After every wait the connection, its offer and its
  grants are looked up again, so a change the owner made meanwhile holds for the call. Every call,
  cancelled ones too (`cancelled`), appends an `Entry` to `gateway-log.jsonl` (0600; the last 1000
  in memory; the file is rewritten from memory once it holds 2000 lines), written after the lock is
  let go (lines queue in `log_out`; whoever writes takes them all, in order), and counts in
  `Gateway::changed`'s `calls`.
- **Jarvis** calls the gateway in process, as the caller `Jarvis` (`JARVIS`):
  `Gateway::call_for_jarvis` takes only the tools in `JARVIS_TOOLS`, each with only the arguments
  listed there, and goes through `Gateway::call`, so grants, approvals and the log hold.
  Its `Caller.voice_doubt`, from `voice_gate_reason` in `voice.rs`, turns Allowed into Ask for that
  one call, in place of the per-agent voice gates. Neither kind of gate holds up `ANY_VOICE_TOOLS`
  (timers, the status and silencing) of the connection Jarvis uses. `mcp::session` drops the name `Jarvis` from any
  program that gives it.
  `offered` is the other way round for it: false unless the connection's `offered` holds
  `Jarvis: true` and `fits_jarvis` finds every one of those tools. The page's `offer` op sets it,
  and `state` gives each connection's `jarvis {fits, on}`.
- **Agents' settings** (plugin methods): `mcp_add`/`mcp_remove` give the agent's own command line,
  `mcp_servers` lists its servers (Claude Code: `claude mcp list`; pi: its `mcp.json`). Lists are
  refreshed by `Gateway::refresh_routes`, in a task of its own (a page that goes leaves it to
  finish), one listing at a time, each up to 2 minutes: on `open` when the last is over
  10 minutes old and none is running; on `routes` and after registering, after any listing under
  way; never when `mobimux mcp` starts. The agents hear `tools/list_changed` only when an agent's
  servers changed.
- **Page protocol** (`page.rs`): `gateway {id, req: {op, …}}`, answered with the same `id`, run as a
  background reply. Ops: `open`, `state`, `log {limit}` → `gateway_log {entries, total}`,
  `vault_start` → `gateway_vault_options {step, options, prf}`, `vault_finish {step, credential,
  prf}`, `add_google {client_id, client_secret, gmail?, drive?, calendar?, docs?}`,
  `add_google_services {account, gmail?, drive?, calendar?, docs?}`, `add_remote {name, description,
  url, client_id?, client_secret?}` → `gateway_sign_in {url}` when the server asks for a sign-in, or
  `gateway_unlock_first` when it does while the vault is not open (the page opens it with the
  passkey and sends the same request again), `sign_in {account}` → `gateway_sign_in {url}`,
  `signed_in {state, code, iss?}`, `sign_in_failed {state, error}`, `grant {connection, class,
  grant}`, `class {connection, tool, class | null}`, `offer {connection, agent, on | null}`,
  `describe`, `reload`, `remove {connection}` (refused while the vault is locked when it would leave
  a sign-in unrevoked), `answer {id, answer: allow | once | deny | {choice: n}}`, `register
  {agent}`, `unregister {agent}`, `routes`. Others answer `gateway` (the whole state) or
  `gateway_error {text}`. Every unlocked page also gets `gateway_brief {generation, calls, vault,
  connections, pending, waiting_unlock, problems}` on every change, from a task per page watching
  `Gateway::changed` (`Changes {generation, calls}`: the page redraws when `generation` moves, and
  reads the log again, if it shows it, when `calls` does).
- **The page** ([web/src/connections.ts](web/src/connections.ts) on every page,
  [web/src/connectionsPage.ts](web/src/connectionsPage.ts) loaded when `#/connections` opens):
  the approval sheet (`approval-sheet`, a card in the middle), one at a time, and the bar on every
  page (`gateway-bar`, whose height `--gateway-h` ends `#app` and the layers over it above it), for
  calls waiting for an answer or for the vault; it takes
  `/oauth/callback?code&state` from the address before routing (replacing it with
  `/#/connections`) and hands it over once the page is in. The service worker leaves
  `/oauth/callback` to the network, so the code is never cached. A new passkey must be
  discoverable (`residentKey: required`; Android otherwise makes one without PRF). Passkey prompts
  ask for `prf` at creation (a security key gives PRF output only for a passkey made with it) and evaluate it on
  every unlock; the output goes beside the credential, never in it.

### Server and protocol

- Binds `127.0.0.1:7820` by default. Another address requires `--allow-plain-http` (for an HTTPS
  proxy on another machine).
- **HTTPS listeners** ([src/tls.rs](src/tls.rs)): each `--https` address gets a `tls::Listener`
  serving the same router, beside the plain one; `main` runs every server in a `JoinSet` and stops
  when any of them fails. `tls::acceptor` reads `--tls-cert` (the chain, PEM) and `--tls-key`
  (PEM) once at start; rustls (aws-lc-rs, safe default versions) refuses a key that is not the
  certificate's. ALPN offers `http/1.1` only, since `/ws` is an HTTP/1.1 upgrade. A task accepts
  TCP connections and runs each handshake in its own task, at most 64 at once (a connection past
  that is closed) and 10 s each, handing finished streams to the listener over a channel, so a
  silent client holds up no one. axum gives `ConnectInfo<SocketAddr>` for its own `TcpListener`
  and for tapped listeners, so the TLS listener is served through a no-op `tap_io`. The client is
  the TCP peer: on a non-loopback address `peer_of` trusts no forwarding header. The status
  message's `listen` lists every address as a URL.
- **Secure channel** ([src/secure.rs](src/secure.rs), [src/channel.rs](src/channel.rs),
  [web/src/noise.ts](web/src/noise.ts), [web/src/channel.ts](web/src/channel.ts); protocol,
  kinds and reasoning in [RELAY.md](RELAY.md)): `/ws` (or a relay stream) first sends the text
  frame `{"t":"carrier","online":true}`; the page answers with Noise `IK` message 1 (its device
  key, sealed to mobimux's `identity.key`, and a replayable first payload: `{kind: "page", msgs}`
  with view requests, or `{kind: "http", method, path, headers}`), mobimux with message 2, then
  every frame is binary and sealed (`J` JSON or `B` bytes, in Noise messages of at most 64 KiB). A
  handshake for another key is closed unanswered; the page then compares `GET /key` with its pin.
  `channel::Device` carries the device key into the router for sealed requests.
- **Passkey lock** ([src/auth.rs](src/auth.rs), [web/src/passkey.ts](web/src/passkey.ts); design
  and threats in [AUTH.md](AUTH.md)): webauthn-rs passkeys and logins by device key in
  `<state>/auth.json` (0600). `Auth::open` zeroes every login's `verified`, so a start locks every
  device. A page's channel answers the handshake with `hello {…, locked}`;
  locked, it serves only `auth_register_start {code}` → `auth_options {id, options}`,
  `auth_register_finish {id, name, credential}`, `auth_login_start` → `auth_options`,
  `auth_login_finish {id, credential, prf?}` (a finish only for a step this channel started; `prf`,
  the passkey's PRF output, opens the connections' vault), answering
  `auth_error {text, wait}` or `unlocked`, and `locked` to anything else; unlocked, it re-checks
  every 20 s and on `visible {on: true}`, and on locking sends `locked` and is back to the steps.
  Unlocked, `auth_confirm_start {action}` → `auth_options`, then `auth_confirm_finish {id,
  credential}` → `auth_confirmed`, lets that page send the action's own message once within 60 s
  (`Guarded` and `Confirmations` in `auth.rs`, kept in the page's `UnlockedTasks`, so a lock or a
  dropped connection ends them): `auth_code`, `auth_remove`, `voice_speaker_enroll`,
  `voice_speaker_delete` and `voice_speaker_clear` are refused otherwise. The page asks through
  `confirmPasskey` / `sendConfirmed` in `passkey.ts`.
  The relying party is the page's `Origin` host. `/upload`, `/file` and `/answer` answer 401
  without an unlocked `Device`. Every ceremony step is a try by its source (tailnet login, else
  client address); failures set Fibonacci waits (`wait: true`), unfinished ceremonies are capped
  per source, and through the relay 10 wrong codes end all codes. `mobimux enroll [--url]` asks
  the running server over `<state>/control.sock`, which answers a setup code, the identity key and
  the addresses (`https://` plus each `--allow-host`, the relay first under `--no-listen`), one per
  line; it prints the code and a QR code of `<address>/#/setup/<code>/<key>`. Logins' last-seen
  times are saved every minute and at stop, not on every page change.
- **Relay link** ([src/relay.rs](src/relay.rs), [relay/src/index.ts](relay/src/index.ts)):
  `--relay <url>` adds the relay's host to the allowed hosts and keeps a WebSocket to
  `<url>/_relay/host`, answering the Durable Object's `challenge {nonce}` with `proof {sig}`
  (ECDSA P-256 over `mobimux-relay-v1:<nonce>`, `pki/relay.pem`), then carrying frames
  `[u8 type][u32 stream][payload]`: `OPEN_WS` becomes a channel with the same Host and Origin
  checks as `/ws`, `OPEN_HTTP` (GET and HEAD only) goes through the router, answered `HTTP_HEAD`,
  `HTTP_BODY`, `HTTP_END`. It pings every 20 s (answered by the relay's runtime), takes the link
  for dead 10 s after an unanswered ping, and reconnects after 1, 2, 4… up to 30 s.
  `--no-listen` (requires `--relay`) binds no port. `--relay-access-stdin` reads the Access service
  token as two lines on stdin (client id, secret), so neither the environment nor the process list
  holds it; `MOBIMUX_RELAY_ACCESS_CLIENT_ID` and `_SECRET` are also accepted (both or neither),
  for service managers that can keep an environment private. With a token (read once at start;
  `relay::Access` has no `Debug`), the upgrade request carries `CF-Access-Client-Id` and
  `CF-Access-Client-Secret` for a relay behind Cloudflare Access; a 302, 401 or 403 answer to the
  upgrade is logged as Access turning the link away.
- **Funnel** (`from_funnel`, first in `guard`): Tailscale Serve sets `Tailscale-Funnel-Request:
  ?1` on requests from Funnel and deletes any client copy, along with the identity headers
  ([serve headers](https://tailscale.com/s/serve-headers); `addTailscaleIdentityHeaders` in
  tailscale's `ipn/ipnlocal/serve.go`). mobimux listens on loopback, so only Serve can add it; on
  another address, a client that adds it only gets itself refused. Without `--allow-funnel` such
  requests get 403; with it, a page from Funnel (`Peer::funnel`) is refused
  `auth_register_start`. Serve also sets (replaces, never appends) `X-Forwarded-For` to the client
  address, Funnel's included, which is why `peer_of` takes its first entry.
- **Body limits**: `DefaultBodyLimit` of 64 KiB for every route. `/upload` takes the body as a
  stream, checks the lock, then reads at most 25 MiB (`uploads::MAX_BYTES`), so a locked request
  never makes the server buffer a file.
- **Log** (`tracing` to stdout, colours only on a terminal; `RUST_LOG` overrides
  `mobimux=info`): starts and stops, passkeys set up or removed, failed passkey tries with their
  source, refused hosts and origins, uploads saved (their paths), notifications sent, and errors.
  Never device keys, setup codes, passkeys, push endpoints (reqwest errors are logged without
  their URL) or prompts. Notifications no phone wants, and requests refused from Funnel, only at
  debug.
- **Stopping**: Ctrl-C or SIGTERM saves what is only in memory and exits at once; it does not wait
  for connections to close, since open pages hold their WebSockets indefinitely.
- Every request is checked by `Host` against an allow list (`localhost`, `127.0.0.1`, `::1`, and
  each `--allow-host`), and the WebSocket upgrade and every request that is not GET or HEAD also by
  `Origin` (which must be present), which closes off DNS rebinding, cross-site WebSocket use and
  cross-site uploads. Responses carry a strict Content-Security-Policy (no inline script, no
  `eval`; images from the page, `data:` and `blob:` for upload previews), `nosniff`, and
  `no-referrer`.
- `POST /upload?name=<file name>` with the file as the body (at most 25 MB; 413 past it)
  saves it as `<state>/uploads/<secs>-<n>-<safe name>` (0600, folder 0700) and answers
  `{"path": …}`; each upload first deletes uploads older than 14 days. Sealed in a channel of its
  own (`sealedFetch`), sent in 64 KiB pieces as the socket drains, so a large file does not hold
  up the page's channel. The composer uploads each file when the prompt is sent, and names it in
  trailing `Attached: <path>` lines, which the
  chat splits back out to show chips and to edit a prompt again.
- **`POST /answer {pane, n, sig}`**: answers a prompt for a notification's button, sealed by the
  service worker, as the `answer` message does: 204, 401 when locked, 409 when that
  prompt is no longer on screen. A push for `Kind::Asking` carries `answers` (the prompt's first
  and last options, `{n, title}`, titles cut at the first comma or bracket and at 24 characters)
  and `sig`; the service worker shows them as notification actions `answer:<n>`.
- **`GET /file?pane=&path=[&download=true]`** ([src/files.rs](src/files.rs)): a file from disk,
  for a sealed request from an unlocked device only (401 otherwise); the service worker seals the
  page's (images, video ranges, a file opened in its own tab), keeping the response's headers. The path is resolved like completion's (the agent's
  cwd, else the pane's, else home; `~/`; absolute). Only regular files (links followed): folders,
  devices and pipes are 404. The kind comes from the first 8 KiB: a signature (`infer`), else UTF-8
  text without NULs (with the extension's text kind, or `text/plain`), else the extension, else
  `application/octet-stream`. One `Range` (`bytes=a-b`, `a-`, `-n`) answers 206, outside the file
  416; several ranges get the whole file. The body streams in 64 KiB reads. `Content-Disposition`
  is `inline` (or `attachment`) with the UTF-8 name; `Cache-Control: private, no-cache`. Its own
  CSP, `sandbox; default-src 'none'; img-src 'self' data:; media-src 'self'; style-src
  'unsafe-inline'`, replaces the page's: the file is a document of an opaque origin with no
  script, so HTML or SVG an agent wrote cannot run as mobimux's page (and reach its device key).
  Another site's link or image reaches no file: it carries no seal.
- **`GET /render?pane=&path=&w=&h=`** ([src/render.rs](src/render.rs)): a picture of a web page,
  for a sealed request from an unlocked device only (401 otherwise). The path resolves like
  `/file`'s and must be HTML. `Renderer` (one at a time) starts a loopback static server for the
  page's folder on an ephemeral port (the page's root, so `/assets/…` works), then headless
  Chrome or Chromium in a temporary profile, with `TMPDIR` and `--user-data-dir` in a fresh 0700
  folder, a 30 s limit and the requested window size. Chrome is `MOBIMUX_CHROME`, the usual macOS
  application, or `google-chrome`/`chromium` on `PATH`. It writes the PNG into that folder; the
  bytes are read into memory, the folder is removed, and the server and browser are stopped before
  the response (`image/png`, `private, no-store`, a `sandbox; default-src 'none'` policy), so no
  picture is left. The loopback server serves only regular files whose canonical path stays
  inside the page's folder (folders get their `index.html`, a folder without its trailing slash
  redirects), at most 64 MB each. The page's scripts run in that browser, not in mobimux's page,
  and its network requests come from the server. Only the page's own
  code asks for it, sealed: the service worker does not seal it, so no image or style in something the
  page shows can start a browser.
- Assets come from the embedded set only; paths without an extension get `index.html`. Hashed
  assets are cached as immutable, everything else `no-cache`. The build writes a Brotli (`.br`)
  and a gzip (`.gz`) copy of each script and style sheet (`precompress` in `vite.config.ts`, with
  Node's `zlib`); `asset` sends one the request's `Accept-Encoding` takes (not `q=0`), Brotli
  first, with `Content-Encoding` and `Vary: accept-encoding`. `/agent-icon/<id>.svg` serves a
  plugin's icon.
- **The client's address**: the peer address, or, when the peer is loopback (Tailscale Serve on
  the same machine), the first `X-Forwarded-For` entry and the `Tailscale-User-Login` header.
  Headers from any other peer are ignored.
- One channel per page carries JSON, at most 1 MiB per message. A page has at most one open view.
  Client → server (`t`): `chat {pane, sub}`, `older {before}`, `term {pane}`, `unview`, `fit {pane,
  cols, rows}`, `keys {pane, data}`, `interrupt {pane}`, `task_stop {pane, task}`, `prompt {pane,
  client, seq, text}`, `withdraw {client, seq}`, `answer {pane, n, sig, text?}` (with `text`, the
  option that takes typed text), `dialog_move {pane, sig, back}` (a form's next or previous
  question),   `dialog_close {pane, sig}` (Esc for the dialog), `create {agent, dir, name, labels, prompt, model, in_pane?, make_dir?}` (empty name, prompt and model for
  none; with `in_pane` and `agent == "shell"`, `actions::create_shell_window` adds a detached tmux
  window in that pane's non-auxiliary session via `Server::new_window`; a folder with nothing
  there is `actions::NoFolder`, answered by `no_folder {dir, create}` with the request, which the
  page sends again with `make_dir` once the owner agrees, and `actions::make_start_dir` then
  creates it with the folders above it; follow-ups' own starts only report it), `models {agent, req, pane?, dir?, model?}` (coalesced per connection via a watch worker, cancelling
  superseded listings, and answered by `models {agent, req, models}`; resolves the folder from
  valid destination `dir`, then matching `pane` folder, then `$HOME` or `/`, and appends any
  requested `model` or matching live pane model that `AgentPlugin::accepts_start_model` accepts), `pin
  {pane, on}`, `jarvis_open {pane, on: true | false | null}` (null follows the labels), `archive {pane, on}`, `kill {pane}`, `rename {pane, name}`, `labels {pane, labels}`,
  `label_save {from | null, name, instructions?, project_dir?, jarvis_open?, add?, remove?}` (one
  store change: creates the label, or renames `from` (merging onto an existing one), sets what is
  given of its instructions, project folder and Jarvis switch, leaving the rest as `from` has it,
  and gives it to the sessions of the panes in `add` and takes it from those in `remove`; a new
  label may not take an existing name), `label_apply {name, project_dir}` (sets
  the label's folder and pushes it to every live session with the label), `past_sessions {all,
  req}` → `past_sessions {req, sessions}`, `resume_session {agent, transcript}` →
  `resumed {pane, read_only}`, `delete_session {agent, transcript}` → `session_deleted
  {transcript, requested}`, `recovery_list` → `recovery_list {snapshots}`, `recovery_backup` →
  `recovery_backed_up {saved, snapshots, error?}`, `recovery_dismiss`,
  `recover {at, choices}` → `recovered {outcomes}`,
  `usage_cancel {pane}`, `usage_resume {pane}`, `idle_defaults_save {config}`, and
  `idle_session_save {pane, config}`. `label_delete {name}`, `template_save {template}`,
  `template_delete {name}`,
  `suggest {on, count?}`, `status`, `aside {pane, at, mode,
  question}`, `seen {pane}` (the open chat showed the agent's latest reply: an aside's mark is
  stored in memory by its connector, any other's in the store by transcript), `export`, `ping`,
  `push_subscribe {endpoint, p256dh, auth, prefs}`, `push_prefs {endpoint, prefs}`, `push_session
  {endpoint, session, prefs | null}` (null: follow the defaults), `push_unsubscribe {endpoint}`,
  `push_pause {endpoint, paused}`, `push_get {endpoint}`, `push_test {endpoint}`, `page_error
  {text}`, `prompts {prompts}`, `complete {pane | null, text, folders}`, `look {pane, paths}` (at
  most 64 checked), `visible {on}`, `auth_keys`, `auth_remove {id}`, `auth_rule {rule}`,
  `auth_code`, `auth_lock`, `devices`, `gateway {id, req}` (see MCP gateway). Server → client:
  `hello {build, script, version, push_key, now, locked}` (the handshake's answer; `version` is the
  crate's, for Settings' About), `unlocked`, `auth_options {id, options, prf?}` (`prf`: the PRF
  input an unlock evaluates), `auth_error {text, wait}`, `gateway_brief` and the answers to
  `gateway`, `tree` (with each session's key, labels,
  settings including the saved prompts and follow-up defaults, and each agent's `dialog` and
  `reload` command), `followup_defaults_save`, `followup_session_save`, `followup_run`,
  `chat.meta` (including the session's follow-up config, so its session sheet has the project
  folder), `chat.dialog {pane, sub, sig, question}`, `chat.reset`,
  `chat.append`, `chat.older`, `chat.screen`, `chat.export` (Markdown), `chat.usage {usage}`,
  `chat.suggest {items}`, `aside_progress {pane, stage}`, `term.meta`, `term.frame`, `gone`, `ack`, `withdrawn`, `created`, `no_folder`, `error`,
  `status`, `pong`, `push_state {endpoint, prefs | null, sessions | null, paused}`, `push_tested`,
  `locked`, `auth_state {keys, rule}`, `auth_code {code}`, `completions {pane, text, items}`, `found
  {pane, files: {path: {mime, size} | null}}`, `devices {this, live, past, keys}` (connections:
  `{id, device, key, ip, user, user_agent, since, until}`).
- `status` samples CPU for 250 ms in its own task, so the connection keeps serving meanwhile.
- **Devices** (`devices.rs`): every unlocked connection is registered when it opens (`opened`: the
  passkey's id and name for its login, `Auth::key_of`; the address and tailnet login as `Peer` reads
  them; the `User-Agent`, cut at 300 characters) and moves to the history when it ends (`closed`),
  which `remember` merges into the newest entry when it is the same device, address and user agent
  back within 5 minutes, and caps at 10. The history is written whole to `devices.json`
  (`write_private`) on each end; open connections live only in memory. Every new connection, locked
  or not, logs an `info` line `new connection` with `ip`, `device`, `key` (`auth::short_key`, the
  first 8 characters, as the pages show it), `user` and `user_agent` (the subscriber's timestamp is
  UTC). `devices` asks for both lists, the asking connection's id, and the ids of the passkeys there
  are (`keys`, so the page offers removal only for those; it removes with `auth_remove`, and the 20
  s lock check locks that passkey's other connections); the page (`devices.ts`) asks every 3 s, and
  names browsers from the user agent itself.
- **Updates**: `hello {build, script}` names the server's build (a hash of the program file's size
  and modification time and the page's main script) and the main script's path in the embedded
  `index.html`, whose file name carries a content hash. A page is out of date when that script is
  not the one it runs (`import.meta.url`), or when the build differs from the first one it saw;
  `watchForUpdate` (`update.ts`, started once by `main.ts`) reloads at once while opening (10 s from
  the page's start or a `visibilitychange` to visible, ended early by a `pointerdown` or `keydown`),
  and on a `visibilitychange` to visible when already out of date. A reload made by itself is
  recorded in `sessionStorage` (`mobimux.reloadedFor`, the `build` and `script` that made the page
  out of date), and the same update does not do it twice; from then on `reloading()` is true, and
  the lock screen starts no passkey prompt. Otherwise it appends a fixed bar to `body`
  (`.update-banner`, above sheets and full-screen boxes, under the lock screen) and sets
  `body.has-update` and `--update-h` (its height, again on `resize`), which moves `#app`, the
  session page and full-screen boxes down; a tap asks the service worker to update and reloads.
- **Waking up**: a phone's socket can look open long after it died. On `visibilitychange` to
  visible, `online`, and a `pageshow` from the back-forward cache, the page sends `ping` and starts
  a new socket if nothing arrives within 3 s. A new socket re-sends the open view and the outbox.
  `ConversationRef::id()` returns `f:<hex>`, hashing a transcript path, or `c:<hex>`, hashing a
  connector conversation. This id is carried as `conversation` on `chat.meta` and on the `ack` for
  a freshly typed prompt; it is captured before `actions::prompt` runs, so a command such as
  `/clear` carries the conversation it was typed into. A resend answered from the prompt ledger
  sends `"conversation": null`, so the browser retains the original conversation.

  A prompt the server confirms leaves the outbox for `mobimux.delivered`, kept in acknowledgement
  order and at most 30 minutes old, and is drawn at the end of its chat as an opaque
  `.msg.user.delivered` bubble. A prompt sent from a chat carries `after`, the conversation's next
  event index then, and `conversation`; the chat keeps its user messages by index (`said`).
  `delivered.ts` (`settledDelivered`) reconciles the delivered prompts on `chat.meta`, `chat.reset`,
  `chat.append`, outbox changes, and a timer (`deliveredTimer`, cleared on unmount). Direct matches
  in `said` are dropped, as is any earlier delivered prompt for the same pane superseded by a
  verified (`after`-anchored) later match. An item is also dropped when `source` is `screen`, when
  `conversation` changed, when a final loaded conversation has shrunk past `after`, or once the
  agent is idle and `conn.serverNow()` is at least `DELIVERED_IDLE_MS` (15 s) past both its
  confirmation and `agent.since`. If an offline prompt flushes after the conversation switched,
  `conn.acked()` updates its `conversation` to the server's and clears `after` (so it matches only
  the latest user message, not an earlier identical message in the new conversation). `conn`
  tracks incoming message sequence numbers (`metaSeq`/`resetSeq` versus `ackSeq`), so a fresh `ack`
  for a newly switched conversation is never dropped against an older `chat.meta`/`chat.reset`;
  `chat.ts` pre-normalizes `said` and skips transcript scans on metadata-only ticks and appends
  without user messages or answers.

  A direct match is a user message, or the user's answers to a question (text typed while the
  agent asks one becomes its answer), that contains its text, whitespace collapsed (an agent may
  join prompts that came in together). A message that came before the confirmation counts too (a
  socket that died after the server typed the prompt: on reconnect the view, sent first, answers
  before the outbox's resend), as does one with others after it. One sent from elsewhere (the home
  page) is looked for in the latest user message. Types are written by hand on both sides
  (`agents/mod.rs`, `web/src/types.ts`).

```json
→ {"t":"chat","pane":"default:3","sub":null}
← {"t":"chat.meta","pane":"default:3","agent":"claude","state":"working","source":"transcript",…}
← {"t":"chat.reset","start":312,"events":[…150 events…]}
← {"t":"chat.append","events":[{"k":"tool","id":"toolu_01","name":"Bash","summary":"cargo test"}]}
→ {"t":"prompt","pane":"default:3","client":"c-7f2","seq":42,"text":"run the tests again"}
← {"t":"ack","client":"c-7f2","seq":42,"ok":true}
```

- **Chat view** (every 400 ms): follows the transcript from a byte offset in a blocking task,
  reading to the end 1 MiB at a time (partial lines kept for the next piece, truncation restarts
  it), sends the last 150 events, then appends; earlier events in pages on request. Without a
  transcript it sends the screen's blocks when they change.
- **Terminal view** (every 100 ms): sends 2000 lines of history once, then the screen with colours.
  After the first frame only changed rows are sent. For a shell, the page also compares tmux's
  cursor column with the visible width of the cursor's row (colour sequences removed; tabs, combining
  marks and wide characters counted). When the cursor is past the text (bash/readline miscounts a
  coloured prompt that wraps more than twice), it raises a minimum tty width and refits, by the
  amount of the gap plus one column, up to 500, until the cursor is back on the text. A manually
  applied size is left alone, as is a tmux mode (copy, choose, clock): `#{pane_in_mode}` rides on
  every frame as `mode`. A tty wider than the screen is shown at the cursor, like any window
  larger than the screen, so pinch and panning still work. The minimum is per page and starts at
  zero when the terminal opens.

### Performance

In order: how soon the phone shows something, then CPU, memory and disk on the server.

- **What the phone downloads**: the terminal emulator (xterm.js, most of the code) is its own
  chunk, imported when a terminal view first opens, and so are the Connections page (about 4 KB
  compressed) and the LaTeX math renderer (`temml` plus `math.css`, about 51 KB Brotli together,
  imported on the first message containing math); scripts and styles go compressed. Opening a chat
  without math fetches about 176 KB Brotli (index script and stylesheet; 540 KB and 90 KB
  uncompressed); the terminal adds about 72 KB once. The service worker keeps them (matching both
  `assets/…` and relative `./<chunk>.js`/`.css` dynamic imports during cache pruning), so later
  opens fetch nothing but the page.
- **Opening a chat**: the transcript is parsed whole before the first page of 150 events goes out.
  A 54 MB Claude Code transcript (3,769 events) parses in about 0.2 s in a release build; the
  page gets about 130 KB.
- **Idle cost**: each 1.5 s scan runs one `list-panes` per live tmux server and a `capture-pane` only
  for an agent whose window had output since its last capture (see Monitor), and reads each
  process's `stat` once. Transcripts are followed from an offset, never re-parsed on change. Git
  status is one `git status --porcelain` per distinct project folder, in the background, at most
  every 3 s while an agent works there and 30 s otherwise, so it never holds up a scan.
- No per-client queue grows without bound: views send into a bounded channel, and the tree is a
  latest-value channel, sent only when it changed.
- **Disk**: nothing is written while nothing changes: the store, logins (last-seen at most once a
  minute), the push files and uploads are written only when they change. The gateway appends a
  line to its log per call, and saves `gateway.json` when a connection, grant, sign-in or an
  agent's list changes.
- **The gateway** costs nothing without connections: no task runs, and `mobimux mcp` holds one
  idle socket (or tries it at most once a minute while mobimux is away). A call costs its upstream
  request and one log line; nothing is copied of a connection's tool list. Listing the agents' own
  MCP servers (`claude mcp list` starts each of them) runs when Connections opens at most every
  10 minutes, or when asked.
- Measured on Linux (one tmux server with three agents, one of them working; about 400
  processes; one phone connected): about 0.4% of one core over a minute, 78 tmux runs a minute
  (one `list-panes` per scan, and captures of the working agent only), about 7 MB resident just
  after start, and no disk writes in two minutes.

## Frontend

- **TypeScript** (strict), plain DOM with a small `h()` helper, no UI framework. Built with Vite.
- **Layout**: `#app` is `position: fixed; inset: 0` (the visible window), not `100dvh`: in an
  installed app on Android, Chrome sometimes resolves `100dvh` to the whole screen while the window
  is shorter, which put the composer under the gesture bar (seen on a Pixel 7 Pro: dvh 882 px,
  window 826 px). The viewport's `interactive-widget=resizes-content` shrinks the window for the
  keyboard.
- **Themes** (`theme.ts`, `holiday.ts`): `data-theme` on the root element picks a set of colour
  variables on `:root[data-theme=…]`, chosen per device and kept in local storage
  (`mobimux.theme`); "system" resolves to dark or light from `prefers-color-scheme` and follows its
  changes, and the browser's theme colour follows. Every theme defines `--on-accent`, `--on-bad`
  and `--on-ok` for text and icons on those fills; controls use them rather than a fixed white, so
  dark themes get dark content on light fills and the contrast theme has explicit values. LCARS
  adds its own `theme-lcars.css`: black panels with orange, lilac, blue and peach accents,
  condensed uppercase headings, rounded panels and pill controls, with ordinary system type for
  reading. 8 bit also reshapes things (square
  corners, outlines, shadows, bevels, the periwinkle header and pastel rainbow, blinking blocks) in
  its own `theme-8bit.css`, every rule scoped to its `data-theme`. A local-calendar check adds
  `data-holiday` from 1 through 25 December and throughout October (1–31 October), or a per-device
  override in `mobimux.holiday` (`christmas`, `halloween`, or `none`) cycled by `onLongPress` on the
  **8 bit** option in `settings.ts` via `cycleHoliday()` (clearing the override when cycling back to
  the calendar's own look), which swaps the 8 bit variables
  and shows the CSS snow (two background depths behind `#app`, plus a sparser, slightly faster
  `pointer-events: none` foreground `.snow-front` layer over the page below the lock screen) with
  the local transparent-PNG reindeer, pixel-art Santa sleigh, crescent moon and snowflake button,
  or the Halloween moon, cat, witch and jack-o'-lantern button; a midnight timer and the page's next
  return to the foreground keep it current. Scene decorations sit below translucent app surfaces
  (and `.snow-front` above them), taking no pointer input. The reindeer and witch are local PNGs
  with their backgrounds removed; the other decorations are CSS and inline SVG, so no external font
  or image is fetched.
- **Name completion** (`pathcomplete.ts`, [src/complete.rs](src/complete.rs)): each field names its
  `Scope`: `{pane}` (the composer, a new aside's question, an answer's box in `dialog.ts`, View
  file), `{rooted}` (Send a prompt to several agents, a label's instructions, the start sheet's
  first prompt and reviewer/AI prompt editors: no one folder, and only
  words starting `~` or `/x/`) or `{folder}` (the start sheet and every project-folder field).
  120 ms after typing pauses, the word at the cursor goes as
  `complete {pane, text, folders}`; the server reads the folder it points into (relative to the
  agent's working folder, else the pane's, else, with no pane, `$HOME`; `~/` from `$HOME`) in a
  blocking task, at most 5000 entries, and answers `completions {pane, text, items: [{text, dir}]}`
  (at most 40, sorted ignoring case; folders only with `folders`). An answer for a word no longer at
  the cursor is dropped. Folder mode (the start sheet's folder: `pane` null, `folders` true) takes
  the whole field as the word, shows the tree's `folders` that match it at once (as `~/…` when the
  field starts with `~`), and merges the server's answer into them in one alphabetical list. The
  project-folder fields use folder mode with no known list, so the server supplies folders from
  the home folder; the label editor's project folder completes the same way.
  `create` resolves its folder the same way (`files::resolve` from `$HOME`), so a completed `~/…`
  starts there. The list stops listening once its field has left the page, as when the sheet closes
  with the back gesture.
- **Flashes** (`chat.ts`): `flash(el)` restarts a CSS animation (`.flash`: strong at once, fading
  out over 1 s). `flashForState` compares each `chat.meta` state with the last shown (none before
  the first, so opening a chat never flashes): to `asking` with no answer box, or to `idle`, the
  latest agent bubble, 800 ms later, as the reply ending a turn can follow the
  state by one chat poll. `renderDialog` flashes a new question. A question with the same
  signature back within `REDRAW_MS` (3 s) of leaving is a redraw (an agent clearing its screen
  between scans): not re-rendered, so not flashed and its tapped buttons stay disabled; later, it
  is a new question.
- **Typing dots** (`chat.ts`, `activity.ts`): the dots are a button in the working bubble. A tap
  toggles `typingOpen` and swaps the dots for the current turn's activity in the same bubble;
  another tap restores the dots. A registered `--typing-border-angle` custom property drives two
  opposing conic-gradient highlights around the bubble in both states; the animation is 8 s linear,
  and `prefers-reduced-motion` stops it. `ActivityState` keeps the current turn's newest non-empty
  `thinking` cached client-side across later steps whose thinking block is empty or absent, falling
  back to the turn's newest `tool` or `assistant` event only while the current turn has neither
  current nor cached thinking (and `prepend` across a chunk boundary upgrades a fallback tool call
  or one-line server excerpt to the turn's full thinking without clobbering newer live thinking;
  `prepend` calls `renderTyping` to refresh an open bubble). It clears on `user`, `answer`, and
  `idle → working` (unless the new prompt came first), so a new turn never shows an earlier one's.
  `chat.meta`'s `agent.thinking` shows at once when it is ahead of its event (a streaming aside, or
  an earlier page of a long turn on `reset`); while working after load, a streaming aside clearing
  `agent.thinking` to `null` mid-step keeps the cached live excerpt until finalized thinking or a
  new turn arrives, and an excerpt matching thinking already received is ignored so full multi-line
  text is not downgraded. Subagents use only their own loaded events. `typingBubbleMode` switches the bubble to `"offline"`
  whenever `!conn.online` (driven by `conn.onStatus`), stopping the border animation, hiding the
  stop button, showing a red dot with "Not connected · Connection status ›", and routing taps to
  `#/status` (where `main.ts` passes the previous hash to `statusView` so Back returns to the
  chat). `renderTyping` updates the text as events arrive and when the
  state or connection changes; leaving working collapses it again.
- **Holding ➤** (`chat.ts`): a `menuSheet` of Send now, Send when it finishes (while the agent is
  not idle) and Add to saved prompts (with text). Adding sends the whole list with the text added
  as `prompts {prompts}`, as Settings does. Buttons are not selectable and show no callout, since
  on Android either cancels a held press.
- **Home page** (`tree.ts`, `sessionpanes.ts`): each session's panes are flattened in the tree's
  tmux window/pane order. The first with an agent is the primary, using the bare session name at
  the top level; every other pane nests beneath it, agents and other programs alike, with its
  qualified name.   `agentRow` renders the same hierarchy in ordinary, archived and reviewer rows, placing the bare
  model name (`.row-model`, using `direction: rtl; text-align: left; text-overflow: ellipsis` over
  an LTR-isolated `span` so long names clip from the start without reordering punctuation) beside
  the creation time; a shell-only session has no primary and stays in other panes. Ending the primary promotes the
  next agent on the next tree. The nesting wrapper contains the pane's whole `agent-group`, so
  its subagents, tasks, asides and `subprocessSection(pane)` remain below that pane rather than
  escaping to the primary or a sibling. The backend keys subprocess rows by the same pane key.
  `mobimux.sort` in localStorage picks the order (no key: `name`).
  `status`: a session goes into the first group any of its agent panes matches, ordered by the
  panes' latest `since`, newest first. Each pane keeps its own state display and dialog.
  `label`: a section per label of `tree.labels` holding the agents with it (a row per label, so a
  session with several shows under each; the copies share a `data-key`, so selection marks them
  all), then "No label", each by name. Otherwise one list: by name (`Intl.Collator`, numeric), by
  any pane's latest `since` (`recent`), or by the tree session's `created`, newest first
  (`created`). Pinned sessions
  (`session.pinned`) come first in a list or group. `listed` gives the primary sessions in that order, leaving
  out archived sessions (`session.archived`), whose rows go under the `archived` fold (kept open in
  `mobimux.openGroups`, like the others). Agents in state `asking` show their `dialog` under their
  row (asides asking get a row of their own too); a tap sends `answer`. Signatures answered are kept
  until that prompt leaves the tree, so a repaint does not offer it again. `sessionpanes.test.ts`
  covers choosing the first agent, nesting all panes around it and leaving shell-only sessions
  unnested. Times are elements with
  `data-kind` and `data-since`, re-texted every second from `conn.serverNow()`. A tree that arrives
  while a finger is on a row waits until it lifts (`rowBusy`, `onRowSettled`), since redrawing would
  take the row from under the gesture. The label chips (`.label-bar`) sit between the header and the
  scrolling list. The welcome's recent starts are `mobimux.recentStarts` in localStorage, the rows
  tip's dismissal `mobimux.tipRows`, the program and folder started last (what the start sheet fills
  in first) `mobimux.lastStart` (`{agent, dir}`). The model last chosen for each agent is
  `mobimux.models` (`{agent: model}`; empty for the agent's own), written from the `created`
  reply to a session this device started, so a failed start changes nothing. + opens the start sheet
  (`openNew()`). The start sheet asks `models` for the chosen agent's list in the destination
  folder (falling back to the source pane's folder or the home folder, and refreshing when the
  folder changes; Claude Code's aliases plus full `claude-…` model names accepted via
  `AgentPlugin::accepts_start_model`, and pi's `pi --list-models` cached per folder for 10
  minutes, up to 64 folders), sends `create` with the ticked labels, the
  prompt and the model (validated via `accepts_start_model` before writing any instruction file), shows
  `instructionsOf` the labels
  (`labels.ts`, from the tree's `instructions`), and saves templates with `template_save`.
  `attachCommand` builds the `tmux attach` line from the tree (`-L` for a
  server other than `default`, the pane label as target, quoted for the shell when needed);
  `continueOnComputer` copies it. A persistent search/sort row sits above the scrolling list:
  `clearable` gives the field its ✕, and typing re-renders only the rows, never the field itself.
  A non-empty query adds the `searching` class, for a red outline and bold red text that stay while
the filter is active, including after the field loses focus. `textsearch.ts`
  matches every whitespace-separated term, ignoring case, over every pane's qualified name,
  `createdText(session.created, conn.serverNow())` and its `agent.preview`; a match on any pane
  shows the whole primary/nested hierarchy. The same filter applies to archived sessions, other
  panes and agents outside tmux (name and preview). Group counts follow the filter, and a
  no-match line replaces the list. Nothing is sent.
- **Settings and popup search** (`settings.ts`, `settingsrow.ts`, `settingssearch.ts`): Theme,
  Text size and Notifications remain inline. `mountPopup` adds live-summary rows under Chat &
  prompts, Automation, and System & security; each opens its detached settings card with
  `openSheet`. The session page uses the same row control for its own sheets, including an unread
  badge on Asides. Inline controls carry `data-settings-search` text (`switchRow` gets its label
  and hint automatically; `searchItem` adds values and prompts). `indexSettingsPopup` collects
  those annotations plus labels, other text and live form values from each detached popup, including
  reviewer/action prompts and suggestion count. `searchPopup` keeps each row's entries
  in a `WeakMap`. Filtering is client-side; a matching inline control or popup row stays, with the
  card title added to its own match. `popupMatchSummary` puts at most two matching inner labels
  and a count of the rest in an **Inside: …** hint. Optional `searchGroup` wrappers hide a heading
  with no matching control; cards and groups with nothing left hide, and a no-matches line shows.
  Every dynamic render refreshes the row summary/index and reapplies the current query. Clearing
  it restores every control. No message is sent. `settingssearch.test.ts` covers inner prompt
  matching and concise parent hints.
- **Drawer** (`labels.ts`, `statusdot.ts`): the Create/edit labels badge counts `tree.labels`;
  the Connected devices badge uses the `devices` message's `live.length`, requested on open and
  every 3 s while it is open, the same number as the page's Connected now count. Both use a neutral
  accent pill, not the error colour. The Connection status item uses the header's shared
  `connectionDot()`, which subscribes to `conn.onStatus`; its subscription and the drawer's
  devices listener/timer end on `close.done`.
- **Row gestures** (`rowgestures.ts`): pointer events, with window listeners for the rest of a
  press. A press past 10 px sideways (1.2 × more than down, not within 24 px of the screen's side)
  is a swipe, otherwise past 10 px a scroll left to the browser (rows are `touch-action: pan-y`);
  450 ms still is a hold. Once swiped, held or dragged, a non-passive `touchmove` cancels the
  page's scrolling. The row is a link, which the browser would otherwise drag itself (Chrome does
  after a hold on large Android screens, to drop links into other apps, and with a mouse), firing
  `pointercancel` and ending the row's drag: the row is `draggable = false` with `dragstart`
  cancelled, and `.row *` has `-webkit-user-drag: none`. Released: a swipe left or right past
  half its tray's width stays open (its key and side kept across redraws); a hold selects; a drag
  drops on the element under
  the finger with either `data-drop-label` or, for a movable screen, `data-drop-pane`
  (`elementFromPoint`, the ghost being `pointer-events: none`). `movableScreen` marks shell-only
  windows and secondary windows that do not hold the primary agent; only a target session's
  primary agent gets `data-drop-pane`. Label chips and agent rows highlight for their respective
  drags, and the list or chips auto-scroll near their own edges. `tree.ts` opens the move
  confirmation only for a pane target, stating how many panes move and whether the source session
  remains; a label target keeps the existing label path. Hover state is cleared at each drag start so a chip cannot stay a
  target while the finger is over an agent. The click after any of these is
  swallowed. A tap on either open tray counts as inside the row: the document's outside-tap test
  uses `.swipe-actions`, so a revealed action is not closed on pointerdown before its
  click. A swipe left shows **Follow-up** (for non-auxiliary agent sessions) and either **End
  subs** (when the row's close scope has nested agents or child processes) or **End**; shells and
  reviewer sessions show only **End subs** or **End**.
  End subs ends only the scoped reviewer/remediation sessions and child processes, leaving the pane
  and its agent running; End closes the whole session for a primary/sole pane or only that pane for
  a nested/multi-pane shell pane. End
  and End subs in the swipe tray and the row/gear menus arm on the first tap, showing Confirm,
  and act on the second. A swipe right reveals **Rename** (or **Free** for a shell nested in an
  agent session) and **New** (for non-auxiliary rows, opening `openNew` pre-populated from
  `startReqFromPane` with the row's agent/shell, model, project folder or cwd, and labels; when
  `nestShellTarget` finds an agent session and **shell** is selected, it sends `in_pane` so the new
  shell opens as a nested tmux window in that session, hiding session name, labels and Save as
  template); reviewer sessions have none. Free confirms, then `free_screen` makes the shell
  top-level and its labels follow. On a
  hover/fine-pointer screen, a gear at the row's bottom right opens the same actions in a small
  fixed `actionPopover` (right actions, then left ones): it flips above the gear near the bottom,
  closes on an outside tap, Escape, scroll or hash change, and clones the icons so the swipe tray
  keeps its own. `hold: false` rows (subprocesses) do not select or drag. Follow-ups is also in the
  row menu; pin/unpin stay in the row
  menu and selection bar. While the page is selecting
  (`selecting()`), a tap selects instead and a sideways press scrolls.
- **Selection mode** (`tree.ts`): the selected rows' pane keys, null when not selecting; each row
  wrapper carries its key (`data-key`), so selecting re-styles the rows in place, without a
  redraw (one in the middle of a gesture would wait). Entering pushes a history entry
  (`{select: true}`), so the back gesture leaves; leaving otherwise takes it back, and resolves on
  its `popstate`, so a sheet opened next is not closed by it. Session actions (label, pin,
  archive in ⋯, end) resolve the keys against the latest tree to sessions, each once; agent
  actions (`selectedAgents`) to the selected panes that run an agent. The Follow-up button opens
  `openFollowupsFor` for the selected agent sessions (reviewer sessions left out): every reviewer
  and action switch and ⚙ applies to all of them, saved per session as `followup_session_save`;
  a ⚙ replaces their individual overrides with one set. Send a
  prompt sends `queue_add` or `conn.prompt` per agent; Reload harness sends `queue_add` with each
  tree agent's `reload` (its plugin's `reload_command`). The home page toasts `queue.failed`,
  naming the pane's session. Keys whose panes are gone drop out at each redraw.
- **Saved prompts** (`chat.ts`, `settings.ts`): `settings.prompts` from the tree, as chips above
  the composer while it is empty; a tap fills the composer to review or edit before sending (same
  as suggested prompts). The store's list is the user's own prompts first, without repeats,
  then `DEFAULT_PROMPTS` ("continue", "yes", "no", "run the tests", "commit this", "/compact", "/model",
  "/thinking", "/mcp", "/restart", "/reload", "/usage", "/session"), so a new default reaches
  every device. Each default has an on/off switch in Settings (`prompt_default {name, on}`), kept
  in `settings.prompts_off` (empty, and all defaults on, until one is switched off); a default
  added later starts on. Settings sends the user's own list as `prompts {prompts}`; the store
  trims, drops empties, repeats and the defaults (they are merged on read), and holds at most 12
  of the user's own, each at most 500 characters. The tree also carries `default_prompts`, so the
  page can show every default's switch and how many of the user's own are left.
- **Read aloud** (`speak.ts`): `speechSynthesis` with `pronounce` cleaning identifiers, paths,
  opaque ids, symbols and numbers, and rendered code blocks, tables and images named instead. Pieces
  of about 220 characters go one at a time with a 20 ms pause; the selected per-device rate
  applies on every utterance using the device's text-to-speech voice. One reader runs at a time and
  only a visible tab speaks. `speechQueue` shares the same single-reader slot (capped at 200 queued
  pieces). `stopSpeaking()` cancels only when speech is actually active or pending so idle calls
  never arm the 250 ms cancel cooldown (`AFTER_CANCEL_MS`, kept only after real cancellations),
  resumes a paused engine, and retries speech with neither a start event nor `speaking` within 3 s
  once. Settings' **Jarvis** popup changes `mobimux.voiceRate` and offers Test voice (using the
  local voice service when healthy, or browser speech otherwise). Starting Read aloud interrupts
  active Jarvis speech, and Jarvis audio stops any active Read aloud. Read aloud shows a problem
  as a toast. `speech.ts` runs continuous Web Speech recognition strictly for composer dictation,
  handing live segments to `dictation.ts`.
- **Swipes** (`chat.ts`): touch listeners on the scroller start a swipe for one finger not within
  24 px of the screen's side, not on a `.zbox` that overflows or is zoomed (its own pan handles
  it), and with no text selected. Past 12 px it is sideways when 1.5 × more across than down; then
  a non-passive `touchmove` cancels scrolling and `.chat-wrap` follows at half the finger's travel,
  fading; released 80 px or more right, `location.hash = "#/"`, left, the session page opens;
  either way the wrap's transition springs it back.
- **Session page** (`sessionpage.ts`): built once per chat from what the chat hands it (its meta,
  a new-aside starter for the latest reply, fill, `typeCommand`, `endSession`,
  `shareConversation`, `openFind`, `viewFile`, `quickControls`, `viewControls`, and the chat's
  notification box and live view/notification summaries),
  and appended to `body` as a
  fixed overlay (`.session-page`, `z-index` under sheets), so the chat underneath keeps its scroll
  and connection. Opening pushes a history entry (`{sessionPage: true}`); a `popstate` to an entry
  without it, or a `hashchange`, closes it, so sheets opened over it close first. While open it
  re-renders on chat meta and tree messages when what it shows changed (one key of meta, the
  session and the labels' instructions). Project folder (the shared `projectfolder.ts` input,
  hidden for asides and read-only chats), Quick controls, and Actions (`.menu-item.with-icon`,
  `justify-content: flex-start`) remain inline. One settings card holds live-summary rows in this
  order: Asides (with count/unread badge), What to show, Notifications, Follow-ups, Idle
  re-prompting, and Labels & instructions. Their contents remain detached cards or use the
  existing Follow-ups/Idle sheets until opened, and changes to the chat's view or notification
  boxes dispatch `mobimux:session-settings` so the summaries stay current. Its own swipe right
  (same rules, no `.zbox` exception) goes back. **Reload harness** sends `queue_add {pane, text}` with
  `chat.meta.commands.reload`, so it goes out through the queue like a held ➤.
- **Context and tokens** (`usage.ts`): `showUsage(usage, meta, actions?)`, from the chat header's
  meter, returns `update(usage, meta)` for the open sheet. `actions` carries `compact` (the chat's
  `typeCommand` callback for `/compact`) and `changeModel` (`changeAgentModel`), both omitted for
  subagents and read-only chats. In `.usage-title`, `.usage-actions` stacks **Compact** above a
  current-model button (`.usage-model`, hidden when `caps.model === false`) that opens the running
  session's model picker over the sheet and updates its label immediately on **Set**. **Compact**
  closes the sheet and sends `/compact` through the ordinary prompt path. The chat calls `update` on
  every `chat.usage` and when the agent's state, model, or model capability changes, so a model
  change, reply or turn boundary appears without reopening; it re-renders `.usage-body`, clears and
  restarts the Up interval cleanly, keeps **What these mean** open, and returns false once the sheet
  has closed. Up is `chat.meta.created` by `conn.serverNow`, re-texted every second until the sheet
  leaves the DOM. `row(label, value, sub)` puts the sub-line under the
  value. The finished turn is `Usage.turn` when the chat is idle, else `previous_turn`, and while
  the agent works `turn` shows
  as This turn, so far; `turnRows` gives a turn's time, requests, context change (`context_to -
  context_from`, or `context_to` alone when there was none before), `output` written, sent (`input
  + cache_read + cache_write`, `sentSub` giving each part's share) and cost. `room` divides the
  window left by the finished turn's context growth. Averages a turn divide by `Usage.turns`.
  `compact` keeps three significant figures up to 10M; `duration` leaves out minutes under one.
  The explanations are a `<details>`.
- **Jumps** (`chat.ts`): `showJumps`, on every scroll and page change, shows ⇈ unless the first page
  is loaded and the view is at its top, ↑ while earlier pages exist or the first prompt bubble on
  the page is above the view (one element checked, not every prompt), ↓ unless at the bottom, and
  • while scrolled up and `bubbleAtTop` finds a bubble's wrapper (its timestamp included) or
  printout: the
  message the top is in, the one at the landing line (`LAND_GAP + 4`, so it stays after a jump),
  or, when the view is above a message, the one below the top (probed at mid-height, then the
  first message). It probes at the left, for replies, and right of centre, clear of the up jumps,
  for prompts: a few `elementFromPoint` lookups, however long the conversation. `jumpToBubble`
  calls `wakeJumps` and `scheduleJumps` before it lands, so a press at the same start still snaps
  the button to .6 and restarts its fade. While a scroll is under way, `showJumps`
  leaves the hidden states alone and only updates ↓'s new-content class; a 150 ms timer after the
  last scroll applies them, so the up stack does not blink as ⇈ and ↑ cross their different
  thresholds near the top.
  ⇈ and ↑ are stacked at the top right (`.jumps.up`), • and ↓ at the bottom right, over the
  scroller's content (`z-index` above zoom boxes' buttons). `.jump`'s shadow takes
  `--jump-shadow`: dark (`#0005`) in Light, light (`#fff5`) in the dark, contrast and LCARS
  themes so it shows on their backgrounds; 8 bit's own hard-edged `.jump` shadow wins there.
  Every scroll adds `.hold`, which forces .6 with no transition, and removes `.idle`, so repeated scroll
  events never restart a
  fade part way. A 150 ms timer after the last scroll removes `.hold` and
  adds `.idle`, whose `.jumps.idle .jump` takes opacity from `--jump-faded` (.1 in every theme)
  with a 3 s transition. The same timer applies the visibility states. The pulse keyframes take
  their ends from `--jump-busy-low`, `--jump-idle-busy-high`,
  `--jump-idle-busy-low`, `--jump-new-high` and `--jump-new-low`, raised in those themes so no
  button fades to near-invisible. `hasNew` is set when `append` (or new screen blocks) arrives
  while `following()` is false, and cleared by reaching the bottom or using ↓; `showJumps` toggles
  `.new` on `toBottom`, which fills it with the accent and its arrow with the contrasting
  on-accent colour, and whose `new-pulse` animation runs once a second between .5 and .1 (or .6
  and .8 there) until then. `land` puts a message
  `LAND_GAP` (8 px) under the view's top, whatever jumps show: ↑ lands the last `.msg.user` or
  `.printed` (`PROMPTS`) above the view, • the bubble's wrapper (its timestamp included) or
  printout found. Jumps go through `glideTo`: a `requestAnimationFrame` ease-out
  (cubic) over 220 ms plus 1 ms per 15 px, at most 420 ms; instant under `prefers-reduced-motion`; a
  touch or wheel on the scroller cancels it, a new jump first finishes it (`finishGlide`), and
  `prepend` shifts its ends by the height added. Following new messages stays instant
  (`scrollToBottom`), except a long last reply: `showEnd` (from `reset`, from `append` while
  `following()`, and as the typing dots hide while following) lands `lastPrinted` (a printout card
  placed after every event, cleared by the next batch), else `lastReply` (set when a batch ends on
  an assistant event), at the top as `land` does, gliding (at once from `reset`), when the
  typing dots are hidden and that top is above the bottom-most scroll; it then holds it as `parked`,
  which `following()` counts as at the bottom, so the next append or the dots showing again go to
  the bottom. A touch or wheel on the scroller, or any scroll to the bottom, lets it go. Each scroll
  outside a glide records `pinned` (`atBottom()`); a `ResizeObserver` on the scroller and its
  children (`sizes`) then puts a `pinned` view back at the bottom, or a `parked` reply back at the
  top, and refreshes `showJumps` whenever something changes size, unless a glide or a `seek` is
  under way. With no prompt
  above, it sets `seek` and asks for the page before, and `prepend` carries on the jump once it
  arrives; ⇈ asks for pages until the first, then scrolls to 0. A new `reset` drops the jump.
- **Reopening a chat** (`chat.ts`): a module-level `chatSpots` map, keyed by pane and subagent,
  remembers what each chat showed when it was last opened (its event count and a hash of its last
  event) and where it was left (the turn at the top of the view and that turn's offset below the
  view's top). A fresh view's `chat.reset` compares the count and tail: different means new, so
  `showEnd(false)` shows the latest (or a long last reply's start, as above); the same means
  `restorePosition` puts the saved turn back at its offset, asking for older pages until that turn
  is loaded. A reset while the same view is open (a reconnect or a branch change) keeps the current
  anchor unless the view was following the end. The map is per page load, not saved to disk, and
  only the browser changes: the server already sends the hosted conversation's `next` marker, so
  the last page can be told from the ones before it.
- **Composer dictation & local voice service** (`dictation.ts`, `speech.ts`, `voiceaudio.ts`,
  `voicestatus.ts`, `src/voice.rs`, `voice/mobimux_voice/`): the composer's tap-to-dictate mic
  weaves live `SpeechRecognition` segments with inline composer edits via `dictation.ts`—committing
  finalized segments once, shifting the live interim span on edits outside it, freezing edited
  interim speech so only newly spoken words append, preserving the user's caret, and deferring DOM
  writes while an IME composition is active. Short single-line tmux prompts use a 40 ms
  paste-to-Enter pause (`actions::prompt_tmux`, keeping 150 ms for longer or multi-line pastes).
  When mobimux is started with `--voice-url` (a strictly optional loopback HTTP URL, off by default
  so servers without local ML hardware run zero extra tasks or allocations, with optional
  `--voice-token-file` bearer authentication and redirects disabled), `voice.rs` probes `/health`
  (periodically and on demand via rate-limited `voice_probe`) and publishes `tree.voice` (including
  its `kind`: `"local"` or `"hosted"`); `settings.ts`, `settingsrow.ts`, `jarvissettings.ts`, and
  `voicestatus.ts` show a live green/red status indicator on the unified **Jarvis** row and inside
  its popup when a local or hosted voice service is configured (omitting it entirely when neither is
  configured), along with the global voice selector (stored in `Settings.voice`, defaulting to
  `eponine`, and resolved against the daemon's `voices`, falling back to its `default_voice`) and
  daemon-backed preview (`voice_test`); per-reply **Read aloud** in `chat.ts` streams the same local
  voice over `voice_read` / `voice_read_stop` → `POST /speak` (raw 24 kHz int16 PCM chunks framed
  into bounded base64 `voice.read_audio` messages with TCP backpressure and instant cancellation on
  stop/lock/disconnect, played through the continuous real-time audio-thread `mobimux-pcm-playback`
  `AudioWorklet` in `voice-worklet.js` with `latencyHint: "playback"`, sample-accurate continuous
  resampling across chunks, a 120 ms initial jitter buffer, and automatic browser fallback). The
  companion daemon lives under `voice/` (`voice/mobimux_voice/`, self-contained under
  `~/.local/share/mobimux-voice/`): one Jarvis server and concierge over two engine backends picked
  by platform (the `VoiceEngines` protocol and `load_engines` in `engines.py`).
  On Apple silicon (`mlx_engines.py`, `redimnet.py`, `voice/install-macos.sh`, a LaunchAgent) it
  runs Silero VAD, Nemotron 0.6B streaming STT, Cohere Transcribe 2.0 Nano 8-bit for second-hearing
  utterances (with duration-scaled token caps so a stuck decode cannot stall VAD), Qwen3.6-35B-A3B
  4-bit (3B active MoE), Kyutai Pocket-TTS, and lazy-loaded ReDimNet2-B6 speaker verification
  (`1rvyn/ReDimNet2-B6-Vox2-LM-MLX`, variable-length pure MLX, with SpeechBrain ECAPA still
  loadable by env override) on MLX, serializing all MLX operations one frame/token/chunk at a time
  on one dedicated GPU worker thread so Metal streams never cross threads while VAD interleaves
  mid-generation. Default Hugging Face models are pinned to audited commit hashes in `config.py`,
  resolved offline-first from the local cache, and reflected in `speaker_model` so pinned weight
  upgrades invalidate stored voiceprints automatically; `install-macos.sh` writes the LaunchAgent
  via `plistlib`. Chat templates tokenize with `sanitize_control_tokens=True` (and strip registered
  special tokens on fallback tokenizers) so untrusted agent text cannot forge role-control tokens.
  `_PromptKvCache` keeps a bounded two-tier prompt cache on that thread: a pinned tier pre-warmed
  at startup for all three system prompts (`EVENT_SYSTEM_PROMPT`, `CLOCK_SYSTEM_PROMPT`,
  `USER_SYSTEM_PROMPT`) via 256-token chunked prefill plus a throwaway 1-token decode warmup, and a
  dynamic LRU tier (`max_dynamic_entries=3`, total `max_bytes=640 MiB`) for conversational turns
  that handles both plain trimmable `KVCache` models (compacting buffers to exact token length and
  reusing longest common prefixes) and hybrid recurrent/rotating caches (`ArraysCache` + `KVCache`
  in Qwen3.6, or `RotatingKVCache` with isolated array handles on checkout), snapshotting exact
  reusable boundaries (before `<speaker_verification>`/`<user_speech>` and before the assistant
  generation header) without evicting the pre-speech snapshot during speculative drafts, skipping
  dynamic churn on one-shot event/clock calls, and falling back safely on unsupported custom
  caches. On Linux with an NVIDIA GPU
  (`cuda_engines.py`, `voice/install-linux.sh`, Docker compose project `mobimux-voice`, images
  pinned by digest, venv built from `uv.lock` with precompiled bytecode by uv copied out of its
  pinned image, logs size-capped by Docker's `local` driver) it runs Silero VAD v5 on ONNX
  Runtime and sherpa-onnx's streaming NeMo FastConformer 80 ms transducer on the CPU,
  a second sherpa-onnx model (Parakeet unified 0.6B int8, offline, also on the CPU) for finished
  utterances, Qwen3-4B-Instruct-2507 Q4_K_M in the official llama.cpp CUDA server container, and Kokoro-82M
  on ONNX Runtime CUDA, each container with its own CUDA kernel cache.   Both installers clean up unused or superseded models, partial downloads, and stale caches
  (`uv-cache`, older `hf/` directories, old Hugging Face revisions, top-level `cuda-cache/`
  entries outside `llm`/`voice`, and old venv/backup directories) on every run. Per-host model overrides work on both platforms
  without custom inference engines: `install-macos.sh` reads `MOBIMUX_VOICE_{VAD,STT,STT_FINAL,LLM,TTS,SPEAKER}_MODEL`,
  and `install-linux.sh` reads `MOBIMUX_VOICE_LLM_MODEL` (local GGUF or paired with
  `MOBIMUX_VOICE_LLM_URL` + `MOBIMUX_VOICE_LLM_SHA256`), `MOBIMUX_VOICE_LLM_CTX_SIZE`, and
  `MOBIMUX_VOICE_{VAD,STT,STT_FINAL,TTS,SPEAKER}_MODEL`. Both `mlx_engines.py` and `cuda_engines.py` disable thinking
  mode (`enable_thinking=False`) and wrap streamed output in shared `strip_think_stream`
  (`engines.py`) so thinking and non-thinking models work interchangeably on either host.
  To keep multi-turn KV prefixes stable on both backends, `AgentSnapshot` anchors an unchanged
  `<untrusted_agent_context>` block on the earlier history turn that first carried it and stores
  per-turn `<user_speech>` / `<speaker_verification>` tags canonically so follow-up turns append
  only the new user speech without re-evaluating prior turns or repeating an unchanged reply;
  any change to agent state moves fresh `<untrusted_agent_context>` to the latest turn and drops
  the older copy. llama.cpp has a 2,048-token
  context, bounds its host-RAM prompt cache (`--cache-ram 512`), warms all three system prompts at
  startup (`EVENT`, `CLOCK`, then `USER` last so `USER` stays in VRAM while `EVENT` and `CLOCK`
  stay warm in RAM), and reuses cached prompt chunks of 256 tokens or more (`--cache-reuse`), so dropping the
  oldest turn does not make it re-read the rest of the conversation (measured: 79 new tokens and
  0.6 s instead of 692 and 4.5 s). It runs flash attention with a `q8_0` KV cache: without flash
  attention its CUDA pool grows by ~50 MiB on a near-full prompt, and with ~400 MiB left beside
  Kokoro one such growth failed and aborted the server; with it, its memory is fixed at load
  (2,660 MiB against 2,830 at idle plus 50, prompt 144 t/s against 132, replies 35 t/s against
  28 on the GTX 1650). It publishes no port, but the
  host and other containers can reach its bridge address, so it answers only requests carrying
  the API key the installer gives the daemon, with its chat page (`--no-ui`) and slot list (`--no-slots`) off. The daemon
  waits for it without a deadline (its first start compiles GPU kernels for about a minute) and
  reports the model it serves (`/props`' `model_path`) in `/health`'s `engine`. Kokoro's working
  memory grows with run length, so the daemon synthesizes runs of at most 150 phonemes (split at
  sentence, clause and word boundaries; Kokoro's v1.1 model pauses after each mark itself, run
  ends included) in a 720 MiB CUDA arena, figures measured on a 4 GiB GTX 1650 shared with the
  LLM. GPU runs take turns under one lock, which the startup check of the longest run also holds;
  a run the GPU fails is spoken on a CPU copy of the model outside the lock (`tts_device` and
  `tts_gpu_failures` in `engine`). Text is phonemized on one long-lived thread, because
  phonemizer builds an espeak backend per thread (about 13 ms each). ONNX Runtime's default
  logger is set to errors only, since it otherwise logs every convolution of every run.
  llama.cpp rejects a prompt longer than its context with HTTP 400, so before each request the
  daemon counts the prompt with the server's own template and tokenizer (`/apply-template`,
  `/tokenize`) and drops the oldest history (moving an anchored `<untrusted_agent_context>` onto
  the newest message if its host turn is dropped), then leaves out the middle of the newest message's
  agent context and then of its user speech, inside their tags so the boundary survives, until
  the reply fits the context the server reports (`/props`); if even that is not enough it asks
  for a shorter reply, and it sends the prompt unchanged if the server cannot be asked. Each reply
  streams over its own connection, whose socket (taken from httpx's `trace` extension) is shut
  down the moment the reply is cancelled: llama.cpp sends nothing while it reads a prompt, and
  stops a request only when its connection closes, so a stop or barge-in takes effect within
  50 ms instead of after the prompt. `/health` reports `ready` only while the engines can serve
  (on Linux, while llama.cpp answers its own `/health`). The daemon enforces loopback `Host` (it binds
  `0.0.0.0` only inside a container, with a token and `MOBIMUX_VOICE_ALLOW_CONTAINER_BIND=1`, and
  Docker publishes it on host loopback only), rejects browser `Origin` headers, validates bearer
  auth, separates untrusted agent context from system instructions (defusing any section tag in
  agent text, so it can neither close its section nor fake the user's speech), sends structured
  dialog option metadata (`n`, `label`, `description`, `picked`, `check`, `free`) over the voice
  WebSocket,
  fast-paths deterministic dialog answers/navigation/multi-select checkbox toggles without LLM
  round-trips or false confirmations (preserving exact dialog-signature verification and avoiding
  extra `Next` keypresses on single-choice form steps), deterministically grounds every
  concierge action against the user's spoken words, narrates a finished reply from one copy of it
  (leaving the context's reply excerpt out), and disables HTTP access logs so idle health
  polls write nothing to disk.
- **Jarvis's early replies** (`voice/mobimux_voice/draft.py`, `_update_draft` and
  `_read_context_ahead` in `server.py`). Most of the wait for a reply is the LLM's, so it starts
  before the utterance ends:
  - After `DRAFT_SILENCE_MS` (160 ms) of quiet the concierge's reply to the words so far is
    generated into a `ReplyDraft`, which has no effect of its own. New words drop it. When the
    utterance ends, the turn takes the draft only if its key (the whole prompt, with the speaker's
    band in place of the exact confidence) is equal, and otherwise asks again. Every gate uses the
    finished utterance's own speaker verdict. Words that code answers (stop, sleep, dialogs,
    switching, the clock) are not drafted, nor is anything heard while Jarvis speaks.
  - Both engines reuse prompts they have read (`reuses_prompts = True`: llama.cpp and MLX
    `_PromptKvCache`), so the context before the user's words is read once on attaching to a session
    (in Standby too), then, while Engaged, on waking, after each turn, and when speech starts, if it
    has changed. When a new agent reply arrives (or before the first turn), pre-reading warms the
    cache before the user finishes speaking; on follow-up turns with unchanged agent state,
    anchoring `<untrusted_agent_context>` in the history turn that first carried it avoids
    re-evaluating it at all. Apart from the read on attaching, Standby uses no GPU.
  - An utterance ends after 650 ms of quiet, or 1,100 ms when `sounds_unfinished` finds its last word
    needs more after it. The draft is under way meanwhile, so the longer wait costs little.
  - Measured on the GTX 1650, from the end of speech to the first audio (650 ms of it the wait for the
    end): 2.1 s to 1.2 s for short questions, 5.0 s to 1.5 s with an agent's reply in context.
- **Jarvis's alarms and timers** (`voice/mobimux_voice/clock.py`). A 4B model picks the right
  operation but invents ids and results when it calls tools itself (measured: 0 of 15 requests that
  needed an id looked up), and the tools' schemas alone take 1,340 of its 2,048 tokens. So the model
  only writes command lines (`cancel_timer 3`) over a numbered list of what exists, and code does
  the rest. Alarm Sync has no ids: a call names its entry by name, or with none an
  alarm by its time and a timer by its length (`{"name": "pasta"}`, `{"time": "09:30"}`,
  `{"length": "1h30m"}`), as `parse_status` reads them from the status, and a new one is given its
  name with `name`. Changing a running timer (`_plan_change`) is a `start_timer` under its name,
  which Alarm Sync restarts; one without a name is a new timer, with the old one's `cancel_timer`
  as `ClockCall.then`, sent only once the new one runs:
  - `mentions_clock` (or `may_follow_up`, within 60 s of the last such exchange) picks the
    utterances worth it; every other one costs nothing. `mend_clock_words` comes first: the speech
    model often writes "timer" as "time" or "time of", and a whole-utterance pattern around a length
    puts it back. If the words turn out to be about something else, the agent gets them as heard. The daemon then asks for `status`, reads
    it (`parse_status`, Alarm Sync's text format), and runs the short prompt at temperature 0.
    llama.cpp keeps both prompts cached, so going back and forth costs no re-read (about 0.25 s a
    request on the GTX 1650).
  - `plan_clock` takes lengths, times, days and names from the user's words, checks that a target
    fits them, and gives calls, a question, or "not about these", which hands the words on to the
    ordinary concierge turn. `spoken_result` builds the reply from the tool's answer; nothing the
    model writes is spoken. Labels are cut to letters, digits and spaces (with `'`, `&` and `-`)
    as they are read. Each operation on an entry also needs its verb in the user's words
    (`_ASKED_RE`), so a label that sways the model still changes nothing.
  - Over the voice WebSocket: `clock {id, tool, args, speaker}` from the daemon, `speaker`
    being the utterance's verdict when verification is on, answered by
    `action_result {id, status: ok | error | timeout | unavailable, text, now}`, `now` being the
    local time, since the daemon's container runs in UTC. `start` and `set_config` carry `clock`,
    whether a connection is on for Jarvis, kept current from `Gateway::changed`. In Rust
    (`run_clock_call`) a call takes at most 45 s and one of the session's four clock
    permits, apart from the agents' actions, and a change outlives a stopped Jarvis; a `status` is
    given up when a newer one is asked for. The daemon runs at most three at once.
  - When `status` takes over 2.5 s, the prompt first runs without it, so words about something else
    do not wait. A plan that changes an alarm (`KNOWN_VOICE_TOOLS`) for a voice in doubt is
    announced before its calls; the gateway is what asks the owner (`ANY_VOICE_TOOLS`). During a clock turn an agent's
    reply or dialog is held (`_held_event`) and narrated after it.
- **Persistent floating Jarvis overlay** (`jarvisoverlay.ts` main-bundle host + lazy-loaded
  `jarvis.ts`, backed by `jarvischime.ts`, `jarvisaudio.ts`, `jarvissettings.ts`, `jarvisstate.ts`, `wakelock.ts`,
  `audiofocus.ts`, `voiceaudio.ts`,
  `src/voice.rs`, `src/store.rs`, and `voice/mobimux_voice/{concierge,server}.py`): mounts directly
  on `document.body` so it floats above every route without unmounting across hash navigation,
  reusing the encrypted WebSocket, `voiceaudio.ts` AudioWorklet pipeline (16 kHz mic PCM16 with
  WebSocket buffer high-water shedding, gapless 24 kHz PCM16 playback within a bounded look-ahead
  window, and instant `voice.interrupt_audio` cutoff), the shared Start-session sheet
  (`openStartSessionSheet` in `tree.ts`), and the local voice daemon `/session` endpoint.
  - Chat headers replace the Terminal button (moved into the Session page's **Actions**) with a
    **Jarvis** microphone button (hidden when `--voice-url` is absent) calling
    `openJarvisFromChat(pane)` (which lazy-loads `jarvis.ts` and delegates to
    `controller.activateForPane(pane, preCtx)`): if inactive, it attaches to `pane` and
    sends `jarvis_start { pane, engaged: false }` so the daemon starts in `Standby`
    (`initial_mode: "standby"`, waiting for the wake phrase); if active on a different pane, it
    sets `pendingSwitch` and expands the hoverover sheet with a warning confirmation button
    (`.jv-banner-switch`, `"Switch to <name>?"`) in place of `.jv-banner`—retargeting via
    `jarvis_attach` only when tapped (and clearing `pendingSwitch` on minimize, route change, or
    attach); if already attached to `pane`, it expands the hoverover sheet directly. (`engaged: true` /
    `initial_mode: "engaged"` is reserved for seamless audio-route restarts while already Engaged.) Navigating to other routes notifies `notifyJarvisRouteChanged()` so the sheet shows or
    hides its mirrored interactive dialog without changing the attached pane.
  - The microphone beside names: `labelName` and `sessionName` (`labels.ts`) draw every label and
    session name that can carry it, from the current tree (`jarvisMarked` for sessions).
  - Attaching on open: the tree carries `label_jarvis` and each session's `jarvis_open`;
    `jarvisOnOpen` (`jarvisstate.ts`) decides. Each chat view tries once (`attachOnOpen` in
    `chat.ts`), as soon as its pane's live agent is in the tree and the page is visible and
    unlocked, and is armed again by a lock. It calls `attachJarvisOnOpen(pane)`, which lazy-loads
    `jarvis.ts` only when the answer is yes: `controller.attachOnOpen` starts him, or sends
    `jarvis_attach` without `pendingSwitch`.
  - The floating orb (`button.jv-orb`) starts horizontally centered just above `.composer` (clamped
    inside the viewport by `defaultOrbPos` / `clampOrbPos`), uses GPU-composited CSS double-heartbeat
    keyframes (`jv-ring-standby`, `jv-ring-engaged`, `jv-icon-standby`, `jv-icon-engaged`), drags
    freely via pointer capture and `requestAnimationFrame`-coalesced `translate3d` transforms with
    client-only persistence in `sessionStorage` (`mobimux.jarvis.pos`, cleared on **End**
    and on full page reload), and opens the hoverover sheet strictly on explicit user tap (never
    auto-expanding/collapsing on speech or replies). The sheet header includes a top-left
    **Minimize** button, live status banner, session selector pill, and **⚙**; its body renders
    only Jarvis's heard/spoken text (never duplicating agent chat replies) plus the attached
    session's open dialog when viewing another route; its action bar provides dynamic
    `<ActivationWord> / Stand by` (`formatWakeButtonLabel`), tap-only **Mute / Unmute / Resume**,
    **Stop**, **Audio** output picker (`AudioContext.setSinkId` + Android normal sound
    half-duplex / call sound full-duplex live switching; `isAndroidDevice` goes by the user agent or
    `navigator.contacts`, as a tablet's Chrome calls itself desktop Linux), **Chat**, and **End**.
  - A session can end while a thread still decodes its last sound. `_SherpaSttStream` therefore
    decodes the stream it was handed, never `self._stream`: sherpa-onnx dereferences a `None`
    stream and takes the whole daemon down.
  - In `Standby`, the daemon runs only VAD + rolling CPU/streaming STT (0 additional GPU VRAM and,
    after one read of the session's context on attaching, 0 GPU compute on Linux CUDA; models
    remain resident), uses sensitive Silero VAD thresholds
    (`VAD_START_PROB = 0.15`, `VAD_END_PROB = 0.10` when silent; raised to
    `PLAYBACK_VAD_START_PROB = 0.35`, `PLAYBACK_VAD_END_PROB = 0.20` only while speaker playback is
    active so low-level AEC residual does not hold STT open) with a 400 ms PCM16 pre-roll ring buffer
    (12,800 bytes) so soft starts and initial consonants of wake words are never clipped, rotates
    STT after 10 s without a wake match (`STANDBY_STT_MAX_SECS`), matches wake phrases anywhere
    in the partials on word boundaries (`match_wake_phrase(anywhere=True)`; the words before it are
    cut from that utterance; emitting `wake` immediately for a zero-gating local Web Audio
    chime straight to `ctx.destination`), and suppresses TTS on unsolicited agent replies. On the
    browser capture path (`voiceaudio.ts`), full-duplex mode disables browser `noiseSuppression`
    and OS-level `voiceIsolation` (keeping `echoCancellation` and `autoGainControl` active so
    full-duplex stop/barge-in stays instant while OS/WebRTC close-talk gates do not drop
    arm's-length speech), and `MicAutoGain` applies noise-floor-aware adaptive software gain
    (+8 to +20 dB full-duplex; +12 to +24 dB on Android normal sound, where OS AGC is disabled,
    targeting −16 dBFS) with per-chunk linear gain ramping, attack-chunk `peakCap` clamping, unity
    `1.0×` hold during playback (plus a 250 ms `PLAYBACK_AGC_HOLD_S` tail so software
    AGC never re-amplifies WebRTC AEC speaker residual), a C1-smooth soft limiter, and a
    throttled `[0..1]` post-AGC meter level driving a 3 px GPU-composited bar along the bottom of
    the expanded Jarvis sheet banner (zeroed and skipped while collapsed, muted, or paused). When
    Jarvis transitions into `thinking` with non-empty heard speech, `HeardPip` waits
    `HEARD_PIP_DELAY_MS` (750 ms) and then `playHeardPip` emits a zero-gating 45 ms 740 Hz local pip
    (gated by `wakeSoundPreset() !== "off" && sleepSoundEnabled()`), unless `voice.audio` or another
    phase comes first: the voice usually follows 0.3–0.7 s after `thinking` and says as much itself.
    The wake chime also plays on a `voice.interrupt_audio` with `by_voice`, which the daemon sets on
    the first one of an utterance whose words cut speech off; on `jarvis.acknowledge`, relayed from
    the daemon's `acknowledge`, for a wake phrase heard while `Engaged`; and on the first
    `jarvis.state` of a session started `Engaged` (`chirpWhenReady`), when the daemon can hear. The
    daemon's `_acknowledged` allows one chime for an utterance, whichever of these it comes from.
    `speaking` does not cancel it, since it is sent before the first sound is synthesized.
    The floating orb speeds up its GPU-composited pulse (`data-jarvis-phase="thinking"`) at once.
  - In `Engaged`, `USER_SYSTEM_PROMPT` routes quick timeless Q&A locally (`ACTION: none`,
    emitting `local_reply` for Jarvis's spoken card), filters room
    chatter (`ACTION: ignore`, never appended to `snapshot.history` so llama.cpp's `--cache-reuse`
    prefix cache stays warm), handles standalone and trailing one-shot sleep phrases (`awaiting_sleep`
    draining in-flight agent turns, dialogs, live user speech, and client audio playback before
    emitting `sleep`), enforces one quiet check-in
    (`checkin_secs`) plus a hard `chatter_cap_secs` ceiling, and deterministically validates
    `switch_session` / `start_session` against `<user_speech>` so untrusted agent text can never
    switch or spawn sessions. While an Engaged LLM turn is in flight (`_thinking_active` /
    running `_gen_task`), `_watchdog` never preempts it for check-in or timeout, single-word
    noise/filler artifacts do not cancel it (Stop, Sleep, Dialog fast-paths, and multi-word
    follow-ups still preempt immediately), `is_tts_echo` gates strictly on live TTS playback (`_is_tts_playing`) rather than
    `thinking`, empty-`SAY:` `send_prompt`/`steer` replies speak a brief `"Sent to the agent."`
    confirmation, downgraded empty `none` turns are omitted from history, wake-prefixed utterances
    set `addressed_directly="true"` so `validate_action` never allows `ignore` or `check_in`
    (routing multi-word requests to the attached agent or asking to repeat), `parse_action_line`
    normalizes spacing/hyphen action variants (`send prompt` / `send-prompt`, etc.),
    `promises_agent_delegation` upgrades slipped `ACTION: none` turns whose own `SAY:` text
    explicitly promises delegation to the attached agent, `dialog_answer_as_prompt` does the same
    for a dialog action when no dialog was open as the turn began, and each wake, empty
    Engaged utterance, and turn logs privacy-safe metadata (`words`, `wake_prefixed`, `raw_op`,
    `safe_op`, `llm_ms`, `cancelled`, `rms_db`, `peak_vad`) at `INFO`.
  - Because local TTS synthesizes much faster than real time, `server.py` tracks the estimated
    client playback end time (`_playback_until`) from sent PCM sample durations plus the
    AudioWorklet jitter cushion (`_is_audio_active()`), plus a 1.2 s post-playback stop/barge
    grace window (`POST_PLAYBACK_GRACE_S`, separate from `is_tts_echo` so dialog answers right
    after a question are never dropped) covering network, relay, and Bluetooth output latency.
    During active playback or that grace tail, Jarvis avoids false room-noise/echo cutoffs by
    running streaming partial stop-word and wake-prefix detection (`match_barge_stop` /
    `match_fast_stop` / `match_explicit_agent_stop` / `match_tail_wake_barge`, and once the words are
    final `match_stop_after_wake`, with `match_short_stop` at both, in `concierge.py`,
    tolerating ordered or fuzzy AEC-fragmented echo prefixes, leaked echo negations outside the
    immediate 2-word stop window, tail wake phrases after leaked echo, and single-word STT onset
    artifacts while preserving user negation, compound-noun, grammatical-connector, and
    contiguous/gap-fragmented `last_spoken` echo guards, plus Engaged wake-prefix stripping and
    `_pending_agent_turn` coverage, logging privacy-safe `Jarvis barge-in:` telemetry at `INFO`). `cancel_speech` marks
    the generation cancelled and cancels its task, then emits `interrupt_audio` immediately before
    optionally awaiting worker teardown (passing `wait=False` on live barge-in so `_audio_worker`
    never stalls); unambiguous multi-word agent-stop phrases (`stop working`, `stop the agent`,
    `cancel that`) dispatch `interrupt` on partial STT immediately, and standalone stop commands
    (cached per changed partial so unchanged PCM chunks do O(1) work) finalize at
    `STOP_END_SILENCE_MS` (260 ms) rather than `VAD_END_SILENCE_MS` (650 ms). On Apple Silicon
    (`mlx_engines.py`), `_PriorityGpuExecutor` schedules VAD and STT ahead of queued LLM/TTS work
    on the single Metal thread. `VoiceAudioTransport.onPlayingChange` keeps the on-screen **Stop**
    button visible for the full worklet playback duration (and Android half-duplex uses a 200 ms
    post-playback mic tail).
  - With the Android mode `auto`, `wantedAudioMode` (`jarvisstate.ts`) says which mode is due and
    `followAudioMode` (`jarvis.ts`) reopens the microphone in it with a new `VoiceAudioTransport`, in
    the same daemon session. It goes to the call at the first `thinking` or `speaking`, and back once
    in `Standby` with nothing playing. Voice that arrives meanwhile is held (`held`), and the audio
    focus is kept until 0.8 s after the microphone is open again, as Android moves other apps' sound
    with the mode: on a tablet, 0.5 s into the call and 1.5 s back. All sound moves, since Android
    routes media with the call; the page cannot split them. `jarvis_start` tells the mode chosen,
    which the server logs as `jarvis start`.
  - Android normal sound opens no OS echo canceller (that puts Android in call mode), so Jarvis is
    heard back. Two things make that harmless: what is heard over him is marked and may only stop or
    wake (next item), and the page takes his voice out with its own `EchoRemover`
    (`echocancel.ts`). The capture worklet takes the player's output as a second input and posts it
    with the microphone's sound, only for batches in which something was played.
    - `LagTracker` finds the speaker's lag by phase correlation (`Search`: over 1 s of sound and 2 s
      of lags four times a second until found, then over 0.5 s and 64 ms either side, as often, and
      more often until confirmed at the start of a reply),
      follows it with a two-state Kalman filter (lag and drift), and reads what was played between
      samples at that lag. Once it follows, it compares the microphone with what it gave out rather
      than with what was played, as drift within the half second blurs the match. A Bluetooth speaker measured 780-800 ms late, drifting by up to 1 ms each
      second either way: without following that, the filter removes next to nothing.
    - A partitioned-block frequency-domain Kalman filter at 16 kHz (256-sample blocks, 320 ms of
      room) subtracts the echo, and a suppressor lowers what is left: 8-17 dB on that speaker.
    - The cleaned sound is used once it is 5 dB quieter for 0.3 s, until it is under 3 dB for 4 s;
      at once in a later reply whose lag is confirmed; else the microphone's own. The filter starts over when it makes things worse for 0.5 s, when
      the lag jumps, or when the output device changes.
    - It runs only during playback and for 0.8 s plus the lag after; at all other times the
      microphone's sound takes the same path as without it. It costs 0.3 ms per 16 ms of sound on a
      desktop CPU. What it learned is kept for
      the next session on the same page, so that only the first reply starts from nothing (3-5 s; later
      ones about a second, most of it the lag itself). The lag is kept in `localStorage` (`mobimux.voice.speakerDelay`) for the tail of
      a first reply too short to measure, and as where to look first after a reload. Without an AudioWorklet, or at a sample rate that is not
      a multiple of 16 kHz, sound is marked but not cleaned.
    - `EchoRemover.talking` tells someone talking over him, and the page then lowers the player to
      -14 dB (`duckGain`, ahead of where the remover taps what is played, so it knows). It compares
      16 ms blocks with the sound due back from the speaker: over -3 dB of it in the microphone, or
      over -9 dB in the cleaned sound, for 32 ms. On a loud speaker the limits rise to 11 dB and 2.5 dB
      over its learned echo. It needs the lag but no learned filter, so it works early in the first
      reply. The limits are eager: in simulated rooms they notice 19 of 20 people near the microphone,
      and lower him for nothing about a fifth of the time.
    - Where the device cancels the echo there is no remover, and the daemon tells instead: while he is
      heard, speech at `TALK_OVER_PROB` (0.25, below the 0.35 it takes to listen) sends `talk_over`,
      relayed as `voice.talk_over`, every 0.5 s for up to 10 s, and each lowers him for 1.5 s
      (`lowerVoice`), so a lost message cannot leave him low.
    - Nothing is amplified during playback: what is left of the echo would be too, and speech
      recognition then loses a short word in it.
    - After each stretch of speech the page sends `voice_echo` (played, cleaned after, lag, dB
      removed, microphone level, times talked over: numbers only), which the server logs as `jarvis echo`.
    - Cutting him short leaves what had already left the page on its way out of the speaker, so the
      mark stays for the same tail and lag as after a whole reply (`mutedUntilAfterCut`).
    - The daemon has a second check, for the end of his voice in every mode, as call mode has no mark:
      an utterance that began before `_echo_until` (playback plus `POST_PLAYBACK_GRACE_S`, or that long
      after a cut) is dropped when it is `ECHO_BELOW_USER_DB` (6 dB) under the user's level, averaged
      over wake words and turns, and `is_like_tts_echo` finds each word among his.
    - The device's echo cancelling can fail outright, and his voice then comes back as loud as the
      user's, final only once playback is over. `_echo_words` therefore gathers all he says while an
      utterance is heard, and `strip_own_words` takes out stretches of four words or more of it when
      they overlapped playback (`_overlapped`) or the voice match is under `NOT_USER_CONFIDENCE` (10;
      his voice scores about 0). Under that, fewer words like his are dropped too. A match of
      `MEDIUM_CONFIDENCE` or more keeps everything. The speaker check runs early only when the words
      are like his. Number words and digits compare as the same, as he writes "45 minute" for what
      is heard as "forty-five-minute".
  - What is heard during playback, and until its echo is over, is sent as `voice_audio { over: true }` and relayed to
    the daemon as `audio { over }`. An utterance that began so is taken for leftover echo
    (`_only_echo_so_far`) until it holds a stop or wake phrase that is not in
    `last_spoken`, or a word much like one (`match_over_speech`, anywhere in the partial, as STT runs it into
    Jarvis's words; without the mark it only cuts him off): it is not shown, drafted, or
    answered, does not hold up timers, and is dropped when the mark changes. In `Standby` it is dropped at once. What the user was
    saying before Jarvis began is finished first, so it is never mixed with echo. A short word such
    as **stop** is often lost in his; [docs/stop-word-listener.md](docs/stop-word-listener.md) is a design for that.
  - **History**: the daemon sends a `note { kind, text, why }` for each thing it hears, decides and
    says, whether or not a history is kept, and the page a `jarvis_note { what }` for taps and
    audio modes; `voice::note` stores them only while `settings.jarvis.history` is on. A note costs
    one appended line; the file is rewritten only when notes expire or pass the bound. Notes never
    go to the log. While it is on, `RecentSound` (`jarvisclip.ts`) keeps the last 30 s of microphone
    and played sound, before any cleaning, in two 1 MB rings, with marks of what was said over
    Jarvis and in which mode. The player feeds the capture worklet's second input in every mode for
    this. **That went wrong** sends it as `jarvis_clip_part`s, paced so that live sound gets
    through, then `jarvis_clip_save`; the server answers `jarvis.clip_saved`.
    `jarvis_history` / `jarvis_history_clear` / `jarvis_clip_delete` answer with `jarvis.history`.
  - **Two hearings**: `_rehear` in `server.py` gives a finished utterance's audio (`_utt_pcm`, at
    most 30 s, in memory only and dropped with the utterance) to `VoiceEngines.rehear` and picks
    whose words to use; `_is_command` names the phrases that keep the streaming model's. A draft
    asks it first, and the end of the utterance reuses the answer while no more speech came, so the
    wait mostly falls in the silence that ends an utterance. On Linux, Parakeet unified 0.6B INT8
    runs on four Ryzen 7 3700X threads (~0.17 s a sentence, ~0.8 GB RAM); measured on 120 synthetic
    sentences in each of three conditions, word errors fell from 14 to 4% on clean speech, 24 to 5%
    in a room and 57 to 20% in loud noise. On Apple silicon (M4 Pro), Cohere Transcribe 2.0 Nano
    8-bit runs on the shared MLX GPU thread (~42 ms for a 5 s clip, ~176 ms at 30 s, ~0.7 GB peak);
    measured on 40 neural-TTS Jarvis sentences across three conditions, word errors fell from 4.5 to
    3.1% clean, 20.1 to 7.4% in a room and 51.3 to 22.4% in loud noise, with 0/10 non-speech
    hallucinations.
  - **Replay**: `voice/replay.sh` plays saved clips to this checkout: `web/replay.mjs` prepares the
    sound with the page's own `prepareMic` (echo removal, gain), and `voice/replay.py` gives it to
    `_SessionRuntime` with the real VAD and both STT models, a clock that follows the clip, and a stand-in for
    the LLM and speech. It prints the notes of then and now. The timing of Jarvis's speech stays as
    recorded, so a cut that comes sooner now does not silence what follows.
  - In Rust (`src/voice.rs`, `src/voiceprint.rs`), `run_jarvis_session` is decoupled from chat views: it directly
    tails the attached pane's transcript (`views::Follower` + `fswatch::FileWatch`) and `app.tree` /
    `app.chat_notify`, syncs enrolled voiceprint embeddings (stored privately in `voiceprints.json`
    and never published in `tree.voice`; only the count of what was learned is), `speaker_gate_threshold`, and `speaker_required` over
    `start`/`set_config`; the daemon loads its speaker model lazily only when enrollment or
    verification needs it. The daemon marks an utterance as a lesson (`SpeakerVerdict.lesson`, judged
    against the recorded samples only) and sends its embedding as `voice_lesson`;
    `VoiceprintStore::learn` moves the learned vector by `LEARN_RATE`, refuses a step that would
    leave it under `LEARN_MIN_LIKENESS` to the samples' middle, and the revision watch sends the
    profile back. On 24 synthetic voices recorded clean and heard in a room, at a 70% line this
    passed the owner's own voice about 97% of the time and other voices 0.5%, with WeSpeaker's
    ResNet34 on Linux. With other voices held at 0.5%, learning raised the owner's from 95 to 97%.
    On Apple silicon (M4 Pro), pure-MLX ReDimNet2-B6 (`redimnet.py`) runs in ~20–36 ms and raised
    true-accept at 0.5% FAR over SpeechBrain ECAPA from 53.9 to 71.9% on 8 neural voices (and from
    67.0 to 74.7% across 18 distinct voices), more than doubling in-room acceptance at a 70% gate. Rust prepends a structured speaker-confidence header (`format_voice_prompt`, parsed and collapsed to a
    badge by `web/src/voiceprompt.ts`) on enrolled voice prompts, arms/rolls back/clears per-agent
    `Gateway` voice gates around `actions::prompt` and voice-started sessions, enforces defense-in-depth
    refusal on below-threshold `answer_dialog`/`dialog_next`/`dialog_back` actions, lets short replies
    past both (`is_vouched_reply`: the action's `words`, and `App.owner_prompts`, the time of the
    owner's last certain prompt by pane and `AgentIdentity`, in memory; the daemon asks with
    `short_reply` before it answers a dialog, so the rule lives only in Rust), resolves spoken session names deterministically, creates voice-started
    sessions only when `Store.settings.jarvis.start` is explicitly configured (via
    `actions::create_on`), dispatches committed concierge actions (`send_prompt`, `steer`,
    compound switch prompts, `answer_dialog`, `dialog_*`, `interrupt`) via detached tasks scoped to
    the unlocked connection (`UnlockedTasks.open` `watch` channel + shared `voice_actions`
    `Semaphore(MAX_CONCURRENT_ACTIONS)` also shared by `start_session`, so unlocked `jarvis_stop`
    tab switches never abort an already-committed prompt mid-`tmux paste`, restarts cannot bypass
    the concurrency cap, and passkey lock or disconnect cancels suspended actions immediately)
    with privacy-safe dispatch/delivery `INFO` logs, emits `jarvis.prompted { sid, pane }` after `send_prompt` or `steer` so
    an open chat view on `pane` scrolls straight to the latest messages, hot-retargets via
    `set_session` (wiping daemon context, waiting through
    `JARVIS_NEW_PANE_GRACE` when attaching a freshly spawned pane before its agent appears) and
    `jarvis.attached`, propagates cross-device Jarvis and speaker-voice edits live via
    `set_config` (and `VoiceCtrl::UpdateVoice` on `voice_set`), and handles
    `jarvis_start` / `jarvis_attach` / `jarvis_stop` / `jarvis_wake` / `jarvis_standby` /
    `jarvis_interrupt` / `jarvis_settings_set` in `src/server.rs` (keeping Jarvis alive across
    `In::Chat` / `In::Term` / `In::Unview` view switches and interrupting Jarvis speech on
    `In::VoiceRead`).
  - Per-device preferences (`mobimux.jarvis.wakeSound`, `mobimux.jarvis.sleepSound`,
    `mobimux.jarvis.releaseNotify`, `mobimux.voice.route`, `mobimux.voice.outputDevice`,
    `mobimux.voiceRate`, and IndexedDB custom wake clip ≤ 256 KiB and ≤ 1.5 s) live in browser
    storage; server-wide settings live in `Store.settings.jarvis` with label rename/delete
    propagation on `start.labels`. While Jarvis is
    actively listening (`Standby` or `Engaged`), `ScreenWakeLock` (`wakelock.ts`) requests
    `navigator.wakeLock.request("screen")` inside the start tap gesture and keeps it alive by
    re-acquiring on unexpected OS/browser `release` events (bounded backoff, reset after 10 s of
    stable hold), `focus`/`pageshow`/`visibilitychange`, and next user gesture when blocked,
    rendering a quiet status/warning line at the bottom of the Jarvis sheet; alongside it,
    `AudioFocusHolder` (`audiofocus.ts`) loops a same-origin sub-audible 15 Hz `-57 dBFS` WAV
    (`/jarvis-focus.wav`, 3,244 B under existing `default-src 'self'` CSP, above Chromium's
    `-70 dBFS` audibility threshold) so Android Chrome claims audio focus, only while `Engaged`
    (`syncAudioFocus` in `jarvis.ts`). Chrome asks for `AUDIOFOCUS_GAIN_TRANSIENT_MAY_DUCK` for
    media of 5 s or less, so the clip must stay short: other apps pause or duck and come back,
    where the full `AUDIOFOCUS_GAIN` would stop them for good. Chrome keeps the focus of a paused
    element and gives it up only when playback ends, so `release()` clears `loop` and lets the
    0.2 s clip finish. An `<audio>` element playing a WebRTC stream takes the full focus even when
    muted, so Jarvis must not use one. Android moves sound to its call path when an
    echo-cancelled microphone opens, and an output playing then can crack, so
    `VoiceAudioTransport.start` keeps its `AudioContext` suspended until `getUserMedia` answers and
    the focus is taken after that (a restart while `Engaged` keeps it). Chimes are set to
    start `baseLatency` + 10 ms ahead (`soon` in `jarvischime.ts`): one set later than the audio
    thread has rendered skips its fade-in and clicks. Locking, hiding the tab, muting, or ending Jarvis
    releases both the wake lock and audio focus. When the per-device opt-in
    `mobimux.jarvis.releaseNotify` (stored via `jarvisstate.ts` so `audiofocus.ts` stays in the
    lazy Jarvis chunk) is enabled and notification permission is granted, explicitly tapping
    **Mute** or **End** while `audioFocus.active` is true calls `notifyJarvisAudioReleased`
    (`audiofocus.ts`), posting a silent ServiceWorker notification (awaiting `serviceWorker.ready`
    if a registration is still installing) tagged `mobimux-jarvis-release` (`Jarvis audio
    released` / `Jarvis muted` or `Jarvis ended`) with best-effort 2 s auto-dismiss while the page
    stays open (plus immediate cancellation on Unmute/Resume, stale-cleanup on page start and
    service-worker activation, badge exclusion in both `sw.ts` and `notifications.ts`, and
    close-only tap handling) so Android automation (Samsung Modes and Routines, Tasker,
    MacroDroid) can trigger media resume. Hiding the tab records the active
    listening mode (`jarvisHidePauseTarget`) in **Paused** state and automatically resumes into
    that previous mode (`Standby` or `Engaged`) when returning while unlocked (deferring cleanly
    across a mobile WebSocket reconnect if still offline, and never auto-resuming after explicit
    **Mute** or passkey lock); locking stays **Paused** until tapped to resume; tapping **Mute**
    closes the mic track while staying attached; tapping **End** or reloading tears down the
    session and resets the orb position.
- **Sharing in** (`sw.ts`, `share.ts`): the manifest's `share_target` posts
  `multipart/form-data` (`title`, `text`, `url`, `files`) to `/share`; the service worker answers
  it (the server never sees it), puts the files and a meta entry (the distinct text parts, one
  per line, and each file's name and type) in the `mobimux-share` cache, which activation keeps,
  and redirects to `#/share`. The page reads them back into `File`s, lists the agents, and hands
  the picked chat the text and files in memory (`takeShared`), which it adds as if typed and
  attached; the cache is dropped then, or on back.
- **Setup links** (`passkey.ts`): `#/setup/<code>` is read when the module loads (before `main.ts`
  routes) and on `hashchange` (its listener is registered first), replaced with `#/`, and filled
  into the lock screen; a page that has had a tree (so is in) shows a toast instead.
- **Files** (`files.ts`): paths are found in text by splitting at spaces, quotes, brackets and the
  like, then keeping words with a `/` or an extension (trailing punctuation and `:line:col`
  dropped; web addresses and folders skipped). `look` calls gather for 40 ms and go as one message
  per 64 paths; files found are remembered for the page's life, misses are asked again next time.
  A reply is linked when an `IntersectionObserver` first sees it near the screen; links go into
  text outside code blocks (which zoom and pan), and files named only there become chips. Markdown
  images have their `src` moved to `data-path` by `markdown.ts` (so nothing loads before the server
  confirms an image) and get `/file` URLs from `linkFiles`. Viewers use `showFullscreen`
  (`zoom.ts`), which the table expand button shares; it pushes a history entry numbered for it
  and closes on a `popstate` that leaves it, not one that returns to it (a sheet over it closing;
  sheets stack above it): images in a `Zoomer` opening at the screen's
  width, text in a scrolling page (Range for the first 1 MiB). Other kinds open with
  `window.open`; Share fetches the file into a `File` for `navigator.share`. `syntax.ts` registers
  a curated highlight.js core with the languages mobimux names, maps extensions/basenames to them,
  and renders with `highlightElement` (text, so file content is never injected as HTML). A text
  file with a known language starts colored up to 256 KiB and plain above; **Syntax colors** in the
  viewer's ⋯ menu flips it, and `mobimux.syntaxColors` remembers per-file overrides (200 at most,
  forgetting one that matches the size default). Markdown keeps its rendered view and has no
  switch. Adding a viewer is a case in `openFile`.
- **Speech to text** (`speech.ts`, `speech.test.ts`): the browser's `SpeechRecognition` (continuous,
  interim results, the page's language); the composer shows the button only where it
  exists. Stopping via the mic button calls `stop()`, while sending a prompt calls `cancel()`
  (clearing handlers and invoking `abort()`) so a late final `onresult` cannot rewrite the cleared
  composer. A blocked microphone's message names the phone's or the computer's Chrome settings (by
  `pointer: coarse`), and on a Mac macOS's own microphone permission too; a `start()` that throws is
  reported.
- **Page errors** (`main.ts`): `error` and `unhandledrejection` show a toast and send
  `{t: "page_error", text}` (stack, hash, user agent) for the server to log, queued until
  connected. Chrome's benign "ResizeObserver loop" report is ignored.
- **Views** by URL hash: `#/` tree, `#/chat/<pane>[/<sub>]`, `#/term/<pane>`, `#/aside/<pane>/<at>`
  (a new aside: the reply and its prompt are handed over in session storage; `created` replaces the
  page with the aside's chat), `#/status`, `#/devices`, `#/settings`, `#/share`, `#/labels`,
  `#/label[/<name>]` (the label editor; `editLabel` keeps the page it was opened from in session
  storage, `mobimux.labelReturn`, and leaving returns there). For an existing label each change is
  a `label_save` with only that part. The editor remembers the last saved text of each field
  (`saved`): a field that differs is unsaved and is flushed when left, on hide and on closing; one
  that does not follows the tree, unless it has the focus. A rename moves the page's hash in place
  (`history.replaceState`) and waits for the new name to appear in the tree. For a new label the
  ticks are kept by `<server>/<session>` across trees until Create label. The session list is
  redrawn only when the sessions in it change.
- **Drafts** (`drafts.ts`): the composer's text, saved per pane in local storage on every input and
  cleared on sending; each tree drops the drafts of panes no longer in it. Text sent back from an
  aside is appended to the main pane's draft, with a session-storage flag that asks for a review.
  Unsent attachments' bytes are in IndexedDB (`filestore.ts`: database `mobimux-files`, store
  `files`, keyed by id and indexed by pane), with their names, types, sizes, metadata-stripped mark
  and any server path beside the draft in local storage. Every picker/paste/share path enters
  `addFiles`, which calls `stripImageMetadata`: an orientation-aware bitmap is drawn to a canvas
  and re-exported (JPEG quality .92, PNG, or WebP with PNG fallback), dropping metadata. Animated
  GIFs pass through intact. Undecodable camera/raw/other images need an explicit sheet confirmation;
  cancellation drops the file. Older drafts without a `stripped` mark are prepared before upload
  and their IndexedDB record is replaced. `send` uploads the ones with no path, then names the paths
  in the prompt, and records are deleted on send, removal, or a pane leaving the tree. Editing a sent
  message reuses its server paths without uploading again. `imagemeta.ts` recognizes image names and
  animated GIFs for focused tests.
- **Servers** (`servers.ts`): the phone's list of mobimux servers, in local storage as
  `[{url, name}]` (each origin, and the host name its tree reports). Storage is per origin, so
  switching opens `<url>#/servers=<encoded list>`; the new page merges the list into its own and
  removes the fragment before routing. Fragments are never sent in requests, so no server stores or
  sees the list. The server has no part in it.
- **What chats show** (`chatview.ts`): per device, in local storage: `mobimux.chatView`, the
  defaults when changed (`{thinking, tools, notes, footer}`), and `mobimux.chatViewSessions`, the
  sessions with their own by session key, in order of last change (at most 200, the oldest dropped
  past that). Anything missing or malformed reads as the built-in default. A chat takes its key
  from the tree's session for its pane until `chat.meta.session_key` arrives, and re-reads its view
  whenever the key changes or the session page opens. Hiding thinking, tool calls or notes is a
  class on the chat (`hide-thinking`, `hide-tools`, `hide-notes`). A rename asked for from this
  page is remembered until a tree shows the pane's session under the new name; then its own view
  moves to the new key (`tree.ts`).
- **Session controls and actions** (`chat.ts`, `sessionpage.ts`): `quickControls` builds the
  always-visible text-size control once per opening; `viewControls` refreshes and
  supplies the What to show popup's switches. Those switches redraw themselves on each change,
  for their "≠ default" marks. **Terminal** sits in Actions (right after **Find in the
  conversation**) for live tmux agents; the chat header places the **Jarvis** button in its spot
  when a voice service is configured. `chat.meta.commands {clear, reload}`
  comes from the plugin (`clear_command`, `reload_command`); the session page types clear with the
  ordinary prompt path and queues reload. **Find** walks the
  loaded list's text nodes whose element is rendered (`checkVisibility`), and marks matches with the
  CSS Custom Highlight API (`find`, `find-now`), so the chat's DOM is never changed; a page of older
  events re-runs it, keeping the current match.   Tapping the chat title opens `sessionSheet`:
  `renameSessionTo` moves the session's per-device view when the tree shows the new name, and the
  project folder edits the session's shared `sessionstate.ts` object through the `projectfolder.ts`
  input, saved with `followup_session_save`.
- **Button icons** (`icons.ts`): inline SVG line drawings in the text colour, each button with a
  title and an `aria-label`. The status marks at the end of a session row's folder line are filled
  (`solid`) versions of their icons, so they stay legible at that size; their inner detail (a
  pupil, a plus, the struck-through slot) is cut out with `fill-rule: evenodd`. The git status
  mark is amber (`--warn`) with a 1px ring, so it stands out from the dim follow-up marks.
- **Sheets** (`sheet.ts`): bottom sheets for forms, menus, and the label drawer. Each pushes a
  history entry, preserving the parent page's state, so the back gesture closes it without closing
  a Session page or other surface underneath; closing waits for that entry to go before an action
  navigates. Only a tap that starts on the backdrop closes a sheet, and a click inside one counts
  only after a press started inside it (keyboard clicks, `detail` 0, always count): with touch,
  lifting the finger after the long press that opened a sheet makes a click under it, which would
  otherwise choose what is there. Sheets stack: only the top one answers the back gesture, so a
  gear sheet over a Follow-ups sheet closes back to it; a hash navigation closes every sheet.
  Reviewer and action options use `openSheetClass("options-sheet")`, sized 24px shorter than the
  sheet that opened them (78dvh when opened from Settings, where there is no sheet).
- **Long press** (`dom.ts`): 500 ms without moving 10 px; it suppresses the browser's own menu and
  the click that follows. Document-level touch tracking tells every long press about a second
  finger, wherever it lands, so a pinch never opens one and the click after it is suppressed.
  Session rows use `rowgestures.ts` instead.
- **Clearing a text box** (`dom.ts` `clearable`): every text field goes into the page wrapped, in
  its place, in a `.clearable` span with a `.clear-field` button laid over its end. The stylesheet
  hides the button while the field's placeholder shows (a field without one gets `" "`), so a
  value set by code needs no bookkeeping. The button cancels `pointerdown`/`mousedown`, which
  keeps the focus and the phone's keyboard in the field, and on click empties it and dispatches
  `input`, so each field's own handlers (draft, completion, find, counters, growing) run as for
  typing. It carries `icon` so the 8-bit theme leaves it unbevelled.
- **Composer sizing** (`chat.ts`): `grow` fits the textarea to its text up to its six-line
  max-height. Resetting the height resets its scroll, so after resizing it puts the caret back in
  view: at the end (typing, dictation) that is the bottom, and in the middle of a draft it is the
  caret, not the bottom. A manual scroll is left alone until the next input.
- **Turns** (`chat.ts`): events group into turns at each user prompt, keyed by the prompt's event
  index; a page of older events that ends mid-turn joins the turn the list starts with. The `user`,
  `answer` and `assistant` events carry the transcript record's `at` (milliseconds since the
  epoch), set by `stamp` as each parser reads a record; queued and pending prompts carry the time
  they were queued or sent. Each bubble renders it as a `<time>` above the bubble, at its top left,
  in the reader's local time (`2026 Dec 11, 23:55`), in the turn footer's `0.875rem`, so it scales
  and zooms with the chat's text.
  `chat.reset` carries `lead`, the index and text of the last prompt before the page, so a page that
  starts mid-turn still gets that turn's status line. Each reply (assistant event) is kept by its
  event index with its own footer of asides and actions. A turn's status line re-renders only when
  its state or tool count changes, a reply's footer only when its asides do; all reply footers are
  re-checked after a page of older events arrives, since a reply now in view may own an aside.
- **Attachments** (`chat.ts`, `attach.ts`, `imagemeta.ts`): on touch devices (`pointer: coarse`),
  the paperclip opens an Attach sheet with **Photos** (`accept="image/*" multiple`), **Camera**
  (`accept="image/*" capture="environment"`), and **Files** (unrestricted `multiple`), invoking each
  input's `click()` synchronously inside the tap handler so mobile browsers preserve user
  activation; desktop goes straight to the unrestricted file picker. Every picked, pasted or shared
  image passes through `stripImageMetadata` before IndexedDB or upload.
- **Sharing**: the Web Share API (`navigator.share`). A reply or turn is shared as its rendered
  content (plain text, or an HTML file when it is long); the whole conversation as Markdown, with a
  `.md` file when it is long. Where sharing is unavailable, the clipboard gets the text; for a
  reply or turn it gets both the rendered HTML and the plain text, so a paste into an app that
  accepts HTML keeps the formatting.
- **Install**: `beforeinstallprompt` is caught at start and kept for the drawer's entry, which is
  left out under `display-mode: standalone`.
- **Markdown**: `markdown-it` with HTML off, `linkify`, and a built-in linear-time LaTeX math
  plugin (`math.ts`), output sanitized by `DOMPurify`; inline
  code that is exactly one http(s) address (checked with `URL`) is wrapped in a link, since linkify
  skips code; links open in a new tab with `noopener`. Agent output is untrusted. Inline (`$…$`,
  `\(...\)`) and display (`$$…$$`, `\[...\]`) math lazy-loads `temml` (MIT, native MathML with no
  bundled font files; third-party notices preserved in `temml-*.js` and `THIRD-PARTY-LICENSES.txt`)
  and `math.css` (Temml's local-font runtime rules without font downloads, injected once and reused
  in standalone exported HTML). Rendering sets `trust: false`, `throwOnError: true`, `annotate:
  false`, `maxExpand: 200`, `maxSize: [20, 20]`, a 4,000-character per-formula cap, and an AST
  weight guard over Temml's parse tree that rejects exponential repeated-body builders (`\cancelto`,
  `\llap`/`\mathllap`) before MathML construction; strict single-`$` boundaries skip currency, shell
  variables, identifiers, code spans, and multi-line spans, and invalid or untrusted formulas fall
  back to literal text. Pending math hydrates in place once `temml` loads (every hydrated fragment
  is sanitized by `DOMPurify`, failed parse-error blocks dispose their `Zoomer` before unwrapping,
  connected roots survive transient load failures and hydrate on a later retry, and sharing awaits math
  loading only when a shared reply still has pending placeholders). File linking (`files.ts`) skips
  `<math>` and `.math-pending` so expressions like `$a/b$` are never queried or linked as files.
  Tables, code blocks and standalone display equations (`.math-block`) go into zoom boxes, while
  inline display equations (`.math-display`) scroll sideways; `speakable()` names both display
  equation forms rather than reading them as code blocks. Sharing a reply renders it again without
  those zoom boxes and with images as their alt text, since a shared copy cannot reach mobimux's
  files or load what the page's policy blocks, and standalone exported HTML includes the loaded
  MathML CSS when math is present.
- **Diffs**: a line diff (LCS, capped at 250k line pairs) of the edit's old and new text.
- **Terminal mode**: `@xterm/xterm` (DOM renderer). tmux gives colour codes, never the background
  they were chosen for, so `term.meta.light` (`AgentPlugin::light_screen`) picks the `LIGHT` or
  `DARK` theme, and `minimumContrastRatio` 4.5 corrects what still clashes. Frames are written as cursor moves plus rows.
  xterm's helper textarea also gets `autocomplete=off`, `writingsuggestions=false` and Grammarly's
  off flags, and refuses `beforeinput` of `insertReplacementText`: a phone keyboard's suggestion
  must not change the textarea's line, which xterm would otherwise diff into typed input. A
  keystroke opens a one-second follow window; a frame in it reveals the cursor at the current scale
  (`Zoomer.reveal`, which pans only when the cursor is out of view), while a full frame still
  centres it at scale 1. Output on its own does not move a view the user is reading.
  The suggestion row is a `quick-prompts` row above the key bar, kept at a fixed height in shell
  terminals (so showing it never resizes tmux) and absent from agent terminals. It holds at most 10
  lines from `localStorage` `mobimux.termHistory`, newest first and de-duplicated, filtered by the
  line typed so far; a tap sends Ctrl+U and the line, without Enter, and keeps the whole list
  showing until the next manual key. Input is tracked only while
  `Pane.at_prompt` says the pane's shell is in the foreground. A line is remembered only if its
  text was seen on changed screen rows while it was typed (its echo); the same text in old
  scrollback or in a program's later output is not an echo, so hidden input (`read -s`) is not
  kept. Editing keys that cannot be followed (arrows, Tab, escape sequences) make the line
  unrecordable. Nothing about it goes to the server. The row stays in a
  shell terminal whatever runs there, so showing it never resizes the window; a tap sends Ctrl+U
  and the line to the pane, which at a shell prompt replaces the line and in a pager or editor
  goes to that program.
  A terminal's fit is the box, less xterm's padding, over the cell: as wide as a run of the
  font's characters (`.term-probe`, as xterm measures it; the screen's width is rounded to the
  pixel), as tall as the screen over its rows. Its text size is `mobimux.termFont` (6–40 px,
  default 15), which a pinch multiplies by its scale (the `Zoomer`'s `minScale` lets it go below
  the whole width) before the zoom resets and the window is fitted once xterm has drawn at the new
  size. ⤡ Fit shows when a frame's size differs from the fit, judged once drawn and never within 1 s
  of asking for a fit (so it does not flash while one lands). Each frame shows the screen at scale
  1 around the cursor, which matters only while the window is larger than the fit. The shell ⚙
  shows the current X/Y and the default: the fit at the default 15 px, measured with xterm's own
  character-measure element. Reset puts `mobimux.termFont` back to 15 and fits at that size once
  xterm has drawn it. Clear
  (`actions::clear_terminal`) clears tmux's history and writes ED2/ED3 to the pane's tty as output
  (not input, so a running program sees no `^L`), then asks a shell at its prompt to redraw with
  `C-l`; a broadcast (`App::terminal_clears`) tells every view of the pane to reset and clear its
  own xterm scrollback.
  `main.ts` imports `term.ts` only when a terminal view opens, so xterm.js is a chunk of its own;
  likewise `connectionsPage.ts`.
- **Gestures**: own code on touch events, no gesture library (`zoom.ts`).
  - Wide content sits in a box whose content is scaled with a CSS `transform` (scale plus
    translate). It opens at a readable scale (natural size in chat, a remembered scale in the
    terminal), never below the whole-width scale. Clamped so content cannot be lost off-screen.
    `view` centres a point at a given scale; `reveal` pans only when the point is outside the box,
    keeping the scale.
  - One finger: the first direction past a 10 px slop decides. Sideways pans the box (with
    `preventDefault`); up or down is left to the browser (`touch-action: pan-y`), or scrolls the
    terminal's scrollback. In full screen and the terminal, content taller than the box pans freely.
  - Two fingers: the second touch switches the box to `touch-action: none` for the rest of the
    gesture, so the browser cannot pan underneath; the zoomer restores the inline value on
    `touchend`/`touchcancel`, and one-finger scrolling stays native. Zoom and pan around their
    midpoint: an auto-height box is laid out at its new height first, then the page scrolls so the
    content point stays under the current midpoint, which also pans with the fingers.
  - Double tap: readable scale ↔ whole width. A 3 px accent bar at an edge (`more-left`, `more-right`) shows content beyond it; no fade, which hid the text under it. Single-finger pan and double-tap yield when a non-collapsed text selection exists inside the box.
  - Inline copy and full-screen isolation (`zoom.ts`, `boxcopy.ts`, `math.ts`, `passkey.ts`): every `zoomBox` renders a `.zbox-actions` corner pair (**Copy** and **Full screen**), and inline `<pre>` / `.math-block` boxes reserve right padding so single-line content does not hide behind the buttons. `extractBoxCopy` trims a single synthetic trailing newline on fenced Markdown `<pre><code>` and `.diff` blocks while keeping raw tool output/screens verbatim, extracts rendered HTML + TSV for `<table>`, and uses the preserved `data-math-tex` LaTeX source for `.math-block`; `disposeZoomBoxes` cleans up observers, listeners and timers on subtree replacement/teardown (and `Zoomer.dispose()` clears `wheelEnd`). `openFullscreen` adds a `.fullscreen-bar` with **Copy** and (for `<pre>`) a **Wrap** toggle that suspends `Zoomer` and switches the box to native vertical scrolling. `syncModalIsolation` keeps background layers (`#app`, `.session-page`, lower `.fullscreen` overlays, and every non-toast layer beneath `.lock-screen`) `inert` and `data-fullscreen-hidden="1"` (`user-select: none`), clears selections when locking, scopes `Ctrl`/`Cmd+A` to the active fullscreen content only when neither `.lock-screen` nor `.sheet-backdrop` is open, and restores prior `inert` state across stacked overlays on close.
  - Text size is one per-device setting (`textsize.ts`, kept under the existing `mobimux.chatFont`
    key): `--chat-font` (12–32 px, default 18) for chat, and `--ui-font` (a percentage of the
    browser's default font size, 100% at the default) for the rest of the UI, set from the same size. CSS type is `rem`-based, so home rows, sheets,
    menus, settings, dialogs and the lock screen scale with it; icon pictograms stay as they are.
    `textSizeGestures()` on `document` handles a two-finger pinch outside
    `.chat` (its own pinch), `.zbox`/`.zoom-box`, form fields, `.term-box` and `.keybar`:
    `touchstart` takes the size, `touchmove` previews it, and the end saves it. Chat's own pinch
    captures the caret or element under the midpoint (`captureFocal` in `zoom.ts`), switches the
    scroller to `touch-action: none` and `overflow-anchor: none`, and after each size change scrolls
    it back under the current midpoint; the size observer leaves the view alone while it is active.
    End or cancel restores both styles and saves the rounded size. Applying a size
    dispatches `mobimux:textsize`, which an open chat hears to refit its message box and update the
    session Quick controls' readout, and Settings to update its own; zoom boxes re-measure through their
    `ResizeObserver`. A−/A+/Reset in Settings and the session page's Quick controls change the same
    setting.
  - A per-device lock (`zoomlock.ts`, `mobimux.zoomLock`, off unless `"1"`) gates every
    user-controlled text-size and zoom change: `setTextPx`/`previewTextPx`, page and chat pinches,
    the Zoomer's pinch, double-tap and ctrl-wheel zoom, terminal pinch resizing, and the Reset
    that restores the terminal's font. A−/A+/Reset in Settings and the session Quick controls, and the
    shell's size Reset, carry `data-zoom-control` and are disabled while it is on; the lock's own
    button never is. Scrolling, one-finger panning, programmatic `Zoomer.view`/`reset`, and
    automatic terminal fitting carry on. A `mobimux:zoomlock` event (and the `storage` event in
    other tabs) updates open controls.
  - The viewport meta tag disables browser page zoom, since mobimux handles every pinch itself.
- **App icons**: `public/mobimux.svg` (the favicon and the page's own logo); the manifest lists
  PNGs only, as Android installs them most reliably: `mobimux-192.png` and `mobimux-512.png`, the
  same bubble on a white square inside the maskable safe zone (`mobimux-512.png` serves as both
  `any` and `maskable`), named after mobimux so no copy a browser kept from another program
  served at the same address (an `icon-512.png`, say) stands in for them; rendered from the SVG
  with headless Chrome. Chrome sends the chosen icon's bytes when it has the app packaged, so the
  packaging server need not reach a private address.
- **App identity**: the manifest's `id` is `/mobimux`, not the default (the start URL, `/`), so an
  app installed earlier from the same address by another program is not taken for mobimux: Android
  would keep that app's name and icon. The server serves `/manifest.webmanifest` from the embedded
  static manifest with `name` and `short_name` set to `App.hostname`, the machine host name the tree
  shows, so installing from different servers gives different app names while `id` stays
  `/mobimux`.
- **Installable**: a web app manifest (linked with `crossorigin="use-credentials"`: browsers fetch a
  manifest without cookies otherwise, so a login in front of the address, such as Cloudflare Access,
  would answer its login page instead and Chrome could only add a shortcut) and a service worker
  (`src/sw.ts`, built on its own into
  `/sw.js` as one classic script by `serviceWorker` in `vite.config.ts`; only in a secure context)
  that caches the app's own files, never conversation data: `/assets/` cache first (their names
  change with their content), everything else network first, and the cache also when the network
  answers an error (the relay's page while mobimux is away). After a page loads from the network,
  it drops cached `/assets/` files that neither the page nor its scripts name, so old builds do
  not pile up on the phone. It also seals `/file`, `/upload` and `/answer` requests
  (`sealedFetch`).
- **Keys** (`keys.ts`): the device key and the pinned mobimux key in IndexedDB (`mobimux`/`keys`),
  shared by the page and the service worker; a setup link's key is pinned before the first
  channel when none is, else after the lock screen's **Trust the key from the link**.
- **Away** (`main.ts`): the relay's `{"t":"carrier","online":false,"since"}` shows a bar saying
  since when mobimux's computer is away, until a channel opens.
- **Offline input**: prompts wait in local storage with their sequence numbers, are re-sent on
  reconnect, and are shown as pending bubbles until acknowledged (`ack`). One unacknowledged 15 s
  after it was sent while connected is marked failed; Retry re-sends the same number. Edit marks it
  withdrawn and sends `withdraw` (again after a reconnect, if needed); the server's `withdrawn
  {client, seq, typed}` removes it, and `typed` means it was typed already.

## Build and install

- `rust-toolchain.toml` pins the stable channel with the `x86_64-unknown-linux-musl` target;
  `.cargo/config.toml` names `musl-gcc` for aws-lc's C on the musl targets.
- Build: frontend first (`npm ci && npm run build` in `web/`), then
  `cargo build --release --target x86_64-unknown-linux-musl` on Linux or `cargo build --release`
  on macOS, which embeds `web/dist/`. Cargo does not track files inside that embedded directory:
  after a frontend-only change, `touch src/server.rs` before the cargo build, or the binary keeps
  the previous page.
- Run behind `tailscale serve`. To start it with the machine on Linux, save this as
  `~/.config/systemd/user/mobimux.service`:

```ini
[Unit]
Description=mobimux

[Service]
ExecStart=%h/.local/bin/mobimux --allow-host your-machine.your-tailnet.ts.net
Restart=always
KillMode=process
Environment=PATH=%h/.local/bin:/usr/local/bin:/usr/bin:/bin

[Install]
WantedBy=default.target
```

`KillMode=process` keeps systemd from killing a `tmux` server that mobimux itself started when
mobimux restarts or upgrades. Run `systemctl --user enable --now mobimux` (and
`loginctl enable-linger $USER` once, so it runs while you are logged out).

On a Mac, save this as `~/Library/LaunchAgents/mobimux.plist`, with `you` replaced by your user
name (launchd does not understand `~`), and with the folders that hold tmux and your agents in
`PATH` (`/opt/homebrew/bin` for Homebrew on Apple silicon; pi's installer uses
`~/.pi/agent/bin`), so the start buttons find them:

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>mobimux</string>
  <key>ProgramArguments</key>
  <array>
    <string>/Users/you/.local/bin/mobimux</string>
    <string>--allow-host</string>
    <string>your-machine.your-tailnet.ts.net</string>
  </array>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key><string>/Users/you/.local/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin</string>
  </dict>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
</dict>
</plist>
```

and run `launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/mobimux.plist`. It starts when
you log in.

For a relay behind Cloudflare Access, keep the service token in the login Keychain
(`security add-generic-password -U -s mobimux-relay-access -a client-id -w`, then the same with
`-a client-secret`; each prompts for the value) and let bash read it at start and pipe it to
mobimux on stdin, so neither the plist nor the process environment holds the secret.
`ProgramArguments` becomes:

```xml
  <array>
    <string>/bin/bash</string>
    <string>-c</string>
    <string>id=$(security find-generic-password -s mobimux-relay-access -a client-id -w) &amp;&amp; secret=$(security find-generic-password -s mobimux-relay-access -a client-secret -w) &amp;&amp; exec /Users/you/.local/bin/mobimux --relay https://your-relay.example.com --no-listen --relay-access-stdin &lt; &lt;(printf '%s\n%s\n' "$id" "$secret")</string>
  </array>
```

The values stay in bash variables, never exported, and reach mobimux on stdin. They are not in
the environment or the argument list, so `ps eww` (which shows a process's environment on macOS)
cannot show them. The environment variables remain for other service managers, but a macOS service
should use stdin.

## Repository layout

```
Cargo.toml, rust-toolchain.toml, .cargo/config.toml (musl-gcc for aws-lc on musl)
.github/workflows/   ci.yml (see CI)
docs/stop-word-listener.md  a design not built yet: hearing a lone stop word over Jarvis
docs/screenshots/    the README's pictures, and make.sh, which renders them from an invented scene
                     (stand-in agents, sessions.py) on a private tmux server and a throwaway mobimux
src/                 backend (see Modules)
  testutil.rs        test-only bounded polling for conditions, never fixed sleeps
  render.rs          a web page rendered to a PNG on demand, in memory
  agents/            plugin contract, events, kit, discovery.rs; claude/ and pi/, each with mod.rs,
                     transcript.rs, aside.rs, sessions.rs, usage.rs, mcp.rs (its MCP servers),
                     icon.svg and README.md (see src/agents/README.md)
  gateway/           the MCP gateway: mod.rs, mcp.rs, page.rs, oauth.rs, remote.rs, drive.rs,
                     vault.rs, tests.rs (stand-in OAuth and MCP servers on loopback)
    pi/extension/    companion pi extension (pid → session file, working/idle and small-model receipts)
  connectors/        connector contract (mod.rs), tmux.rs, and aside.rs (ephemeral JSONL asides)
relay/               the relay: src/index.ts (Worker and Durable Object), wrangler.jsonc with no
                     account or domain in it, see RELAY.md
voice/               optional local voice concierge companion daemon, MLX on Apple silicon and
                     CUDA on Linux (`mobimux_voice/`, `tests/`, `install-macos.sh`,
                     `install-linux.sh`, `replay.sh` and `replay.py` (saved clips through this
                     checkout's code), `pyproject.toml`, `uv.lock`, `README.md`)
web/                 frontend (Vite)
  replay.mjs         the page's half of `voice/replay.sh`
  vite.config.ts     build, with the Brotli and gzip copies of scripts and styles
  index.html
  public/            manifest, icons, the transparent reindeer and witch pictures,
                     jarvis-focus.wav (sub-audible 15 Hz WAV for Jarvis media AudioFocus), and
                     voice-worklet.js (same-origin AudioWorklet for local voice capture and
                     continuous real-time-thread PCM playback)
  src/               main.ts (router), conn.ts (the page's channel, outbox), noise.ts (Noise on
                     WebCrypto; noise.test.ts and noise.vector.json hold it to snow's bytes),
                     channel.ts (a channel over /ws, sealedFetch), keys.ts (device key, pin),
                     sw.ts (service worker), tree.ts, rowgestures.ts
                     (swipe, hold to select, drag on home page rows), labels.ts (drawer,
                     picking labels), labelpage.ts (labels page, label editor), chat.ts,
                     term.ts, ansi.ts, aside.ts, board.ts, boardcanvas.ts, boardcheck.ts, boardstyle.ts, status.ts, devices.ts, settings.ts, sheet.ts, icons.ts, theme.ts,
                     holiday.ts (the 8 bit theme's local-calendar seasons), textsize.ts,
                     activity.ts (what the agent is doing, for the typing bubble, with activity.test.ts),
                     delivered.ts (delivered-prompt settlement and idle expiration, with delivered.test.ts),
                     chatview.ts (what chats show), install.ts, update.ts, drafts.ts, filestore.ts
                     (unsent attachments' bytes in IndexedDB), servers.ts, notifications.ts,
                     notifydefaults.ts (default push prefs and auto-enable policy, with
                     notifydefaults.test.ts), passkey.ts, attach.ts (attachment upload), imagemeta.ts (image/GIF
                     recognition and canvas stripping, with imagemeta.test.ts), files.ts, pathcomplete.ts,
                     speech.ts (composer speech to text, with speech.test.ts), dictation.ts (weaving live
                     speech recognition with inline composer edits, with dictation.test.ts),
                     speak.ts (reading aloud, with speak.test.ts), voiceaudio.ts (Web Audio AEC mic
                     capture and streaming PCM16 playback, with voiceaudio.test.ts), voicestatus.ts
                     (Jarvis/voice health status and summary helpers, with voicestatus.test.ts),
                     jarvisoverlay.ts (main-bundle persistent floating Jarvis overlay host),
                     jarvis.ts (lazy-loaded floating draggable orb and hoverover sheet),
                     jarvischime.ts (local Web Audio chimes and IndexedDB custom clip),
                     jarvissettings.ts (unified Settings → Jarvis sheet, voiceprint enrollment/testing, and session-create handoff),
                     jarvisaudio.ts (the list of audio modes and outputs that this sheet and Jarvis's own share),
                     jarvisclip.ts (the last half minute of sound and sending it, with jarvisclip.test.ts),
                     jarvishistory.ts (the history sheet), jarvisnotes.ts (its notes in words),
                     jarvisstate.ts (pure Jarvis banner/orb/state helpers, with jarvis.test.ts),
                     voiceprompt.ts (voice speaker-confidence prompt header parser and badge label, with voiceprompt.test.ts),
                     wakelock.ts (Screen Wake Lock lifecycle and OS-drop recovery, with wakelock.test.ts),
                     echocancel.ts (takes Jarvis's own voice out of the microphone's sound and tells
                     when that works, with echocancel.test.ts),
                     audiofocus.ts (same-origin sub-audible AudioFocus holder and optional silent
                     audio-release notification for device automation, with audiofocus.test.ts),
                     asidemode.ts (three-mode menu),
                     share.ts (sharing in),
                     connections.ts (approvals, the sign-in's way back), connectionsPage.ts,
                     sessionpage.ts, shellpage.ts (a shell's size, actions, bell and labels),
                     followups.ts (global defaults, per-session sheet and run page), idle.ts
                     (re-prompt editors, usage-limit retry picker, and automation banners),
                     usagetime.ts (usage-limit clock/countdown formatting and retry-picker helpers,
                     with usagetime.test.ts), idleconfig.ts (override defaults plus its test),
                     recovery.ts (snapshot timeline and session recovery), edits.ts
                     (an edited prompt's note), usage.ts (context and tokens), boxcopy.ts (wide-box
                     clipboard payload extraction, with boxcopy.test.ts), zoom.ts
                     (gestures, inline box actions, and isolated fullscreen views), zoomlock.ts (the zoom/text-size lock), statusdot.ts (the shared connection
                     dot), settingsrow.ts (live-summary popup rows), settingssearch.ts (inline and
                     popup Settings search, with settingssearch.test.ts), modelselect.ts and
                     modelsearch.ts (the searchable model picker and its filter), modelaction.ts
                     (the running session's model command), sessionstate.ts (one follow-up
                     config per session, shared by every editor), sessionpanes.ts (primary and
                     nested panes of one session, with sessionpanes.test.ts), projectfolder.ts (the
                     project-folder input and shared explanation), textsearch.ts
                     (shared client-side term matching), markdown.ts, math.ts (LaTeX math parsing and
                     lazy Temml MathML rendering, with math.test.ts and math.css), diff.ts, dom.ts, types.ts,
                     style.css, theme-lcars.css, theme-8bit.css
```

## CI

`.github/workflows/ci.yml`, on every push, pull requests to main from forks, and release tags:

- **gate**: a tag is a release only when it is on main and equals `[package] version` in
  Cargo.toml (`0.2.0`, or `0.2.0-rc.1` for a pre-release); any other tag fails the run. Also
  forwards `ENABLE_MACOS_CI` (currently `"false"` while GitHub's hosted macOS arm64 runners
  frequently time out waiting for capacity).
- **test** (`ubuntu-latest`, plus `macos-latest` when `ENABLE_MACOS_CI` is `"true"`; format and
  docs on Linux only): the frontend first (`npm ci`, `npm run check`, `npm test`,
  `npm run build`; the server embeds `web/dist`), the relay's type check (`npm ci`,
  `npm run check` in `relay/`), tmux installed on the macOS runner for the shell-prompt test,
  then `cargo fmt --check`, clippy with `-D warnings`, `cargo test`, and `cargo doc` with
  `-D warnings`, all `--locked`.
- **linux**: static musl binaries on native runners, x86_64 (ubuntu-24.04) and aarch64
  (ubuntu-24.04-arm), with `musl-gcc` for aws-lc's C. Each must be static (`file`), answer
  `--version`, and is packed as `mobimux-linux-<arch>.tar.gz` with LICENSE,
  THIRD-PARTY-LICENSES.txt, README.md and the pi extension as `pi-extension/`.
- **macos** (when `ENABLE_MACOS_CI` is `"true"`): both architectures on macos-latest (arm64),
  `MACOSX_DEPLOYMENT_TARGET` 11.0. Each may link only macOS's own libraries (`otool -L`); the
  arm64 one must keep its ad-hoc signature (`codesign --verify`) and answer `--version`. Packed
  as `mobimux-macos-<arch>.tar.gz`, with the same files.
- **release** (release tags only): publishes the built archives and `SHA256SUMS` as a GitHub
  release (allowing `macos` to be `skipped` when `ENABLE_MACOS_CI` is not `"true"`); a version
  with a `-` is a pre-release.

Rust is pinned to the MSRV (`rust-version` in Cargo.toml, 1.100) through `RUSTUP_TOOLCHAIN`, over
rust-toolchain.toml's `stable`, so new lints in a later stable cannot fail CI. No container image
(it must share the host's tmux).

## Later

Designs for SPEC's Not yet items.

- **Screen journal**: for agent panes without a transcript, append each finished turn read from the
  screen to a per-pane JSONL journal under `${XDG_STATE_HOME:-~/.local/state}/mobimux/journal/`
  (directory `0700`, files `0600`: they hold conversation text), keyed by tmux server, pane, and the
  agent's pid and start time; matched on text so a repaint never adds a turn twice; deleted a day
  after its agent ends. Needs a per-plugin screen dialect (prompt glyph, answer bullet, working
  line) to split turns.
- **Control mode**: one `tmux -C` client per server for `%output` (live terminal bytes, and a cue to
  re-read screens instead of polling) and tree events. A control client with no size set does not
  resize windows, so it does not change the fitting.

## Prior art

- **Codeman** ([Ark0N/Codeman](https://github.com/Ark0N/Codeman), MIT): the most detailed record of
  tmux and agent pitfalls (`docs/architecture-invariants.md`, `src/foreign-tmux.ts`). Ideas and code
  may be reused with attribution. It shows no chat for sessions it attaches to and blocks pinch
  zoom.
- **ChatMux** ([devswha/chatmux](https://github.com/devswha/chatmux)) and **handmux**
  ([handmux/handmux](https://github.com/handmux/handmux)): AGPL-3.0. Read for ideas only;
  never copy their code into this MIT project.

## Open questions

- pi locate without the companion extension: how often is the heuristic certain in practice?
- Claude Code subagents of subagents (`spawnDepth` > 1): nest in the tree, or flatten?
- Agent Teams (`~/.claude/teams/`): teammates as subagents, or their own rows?

