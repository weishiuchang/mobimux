# mobimux

Shows coding agents running in tmux as web pages, with a chat mode built for phones. Rust backend
(one static binary), TypeScript frontend. MIT licensed.

- [SPEC.md](SPEC.md): what mobimux does and why. **Source of truth for behaviour.**
- [DESIGN.md](DESIGN.md): how it is built.
- [TESTING.md](TESTING.md): how to check it.

## Rules

- **SPEC.md first.** Read it before changing behaviour. Update it in the same change as any
  behaviour a user can notice, following its Maintenance section, including behaviour you find
  that it does not yet describe. Describe the current state only, never history.
- **SPEC.md is intent, behaviour and features, never implementation.** It must stay complete
  enough that an agent given only SPEC.md could build mobimux from scratch. How it is built goes
  in DESIGN.md, how it is tested in TESTING.md.
- **TESTING.md stays true.** Add or change its checks in the same change as the behaviour they
  cover.
- **DESIGN.md stays true.** Update it in the same change as any architecture, dependency, protocol,
  or layout change.
- Greenfield: keep no legacy code, shims, deprecated paths, dead code, or stale names. Reshape for
  clarity with every change.
- **Agents are plugins** ([src/agents/README.md](src/agents/README.md)). Everything about one agent
  (its files, screen, commands, tests, notes, and parts such as pi's extension) lives in its folder
  under `src/agents/`. No code outside a plugin, the page included, names an agent or branches on
  one: a difference between agents is a plugin method, never an `if` elsewhere. A fix to one agent
  stays in its folder; if a shared helper (`agents/kit.rs`, `screen.rs`) must change for one
  agent, give that plugin its own instead. A new agent is a new folder and a line in
  `registry()`.
- Never show a transcript you are not certain belongs to the pane. Uncertain means screen fallback.
- Never change a tmux session mobimux did not create beyond what SPEC.md allows, and give back what
  it changed. Never kill a tmux session, server, or process that mobimux or your test did not create
  (the user may end any session from mobimux; tests must not).
- Tests and experiments run on their own tmux socket (`tmux -L mobimux-test-<something>`) and kill
  only that server. The user's real tmux servers (the default socket and any other) host live
  agents.
- ...in their own socket folder, out of the user's mobimux's sight: `TMUX_TMPDIR` set to a short
  private folder such as `/run/user/<uid>/mobimux-test`, for every tmux command and every test
  server. The user's running mobimux watches every server in `/tmp/tmux-<uid>`: a stand-in asking a
  question there sends the user's phone a real notification. Socket paths are limited to 108
  characters, so a deep scratch folder will not do. Name these folders `/tmp/mobimux-test-*`, and
  clean up only the exact folder the test made (`rm -rf "$tmp"`). Never a glob such as
  `/tmp/tmux-*`: it matches `/tmp/tmux-<uid>`, the user's live socket folder, and removing that
  disconnects new tmux clients (mobimux included) while the server and its agents keep running.
- Agent output is untrusted: render it as text or sanitized HTML, never run it.
- License hygiene: MIT. Codeman (MIT) may be reused with attribution. ChatMux and handmux are
  AGPL-3.0: read them for ideas, never copy their code.
- No secrets in tracked files: no tokens, passwords, password hashes, or real conversation content
  in tests or fixtures. Fixtures are written by hand or scrubbed.
- `README.md` is for users, and short: the owner's intro (theirs; leave it), what sets mobimux
  apart, setup through the first passkey, and a few notable design points in plain language. Keep
  it so: the full list of features is SPEC.md's, and the build and service files are DESIGN.md's.
  Design points say what and why, without code names.
- **The README's screenshots stay current.** When a change alters how the home page or a chat
  looks, run `docs/screenshots/make.sh` (after `cargo build`) and look at both pictures before
  finishing. If the scene no longer shows what the README promises, change the scene
  (`docs/screenshots/sessions.py`, `make.sh`), never the pictures by hand. The scene is invented:
  no real sessions, names, paths or host names.

## Toolchain (this machine)

- Rust: `rust-toolchain.toml` pins stable plus the `x86_64-unknown-linux-musl` target; CI uses
  the MSRV (`rust-version` in Cargo.toml) instead, so code must build on it. Raise both together.
  Linux release builds use `--target x86_64-unknown-linux-musl` (aws-lc's C needs `musl-gcc`,
  from musl-tools) and must come out `static-pie linked`
  (`file target/x86_64-unknown-linux-musl/release/mobimux`). macOS builds natively
  (`cargo build --release`); macOS CI jobs are gated by `ENABLE_MACOS_CI` in
  `.github/workflows/ci.yml` (currently `"false"`), so check macOS platform code
  (`procs/macos.rs`, `system.rs`'s macOS module) locally on macOS unless macOS CI is enabled.
- Node 22 runs no TypeScript directly: the frontend is type-checked with `tsc` and built with Vite.

## Check

Before finishing any change:

- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`
- On macOS, start the Linux container checks in TESTING.md's "Linux checks on macOS" first, then
  run the macOS and web checks while it builds, rather than adding a serial wait. macOS does not
  compile Linux-only `cfg` code, and its rustdoc can differ from CI's; the container catches those
  failures before a push. It does not replace local macOS checks or CI's release jobs.
- On non-trivial changes, opportunistically spawn 3 concurrent read-only reviewer agents while
  tests and builds run (when the harness supports subagents) rather than doing review serially
  afterward; skip subagent reviewers for trivial or small targeted edits:
  1. **Performance**: user responsiveness, resource utilization, loop optimization, bounded
     caches/buffers, and timers/watchers.
  2. **Correctness**: logic, races/ordering, edge cases, docs and comments, memory leaks, and dead
     or bad code.
  3. **Security**: keys, tokens, privacy, protected data, input/path validation, and output
     sanitization.
  Keep reviewers read-only so they never race the working tree; verify each reported finding in
  the parent before fixing it.
- In `web/`: `npm run check` (type check), `npm run build`
- Behaviour against real tmux: on a private socket, with real agent processes or recorded
  transcripts and screens.
- UI: Playwright with a phone profile (touch, small viewport, `deviceScaleFactor: 1`): chat with
  wide tables, pinch and pan inside a box, one-finger scroll past it, terminal fit and resize.
  Drive touches through CDP `Input.dispatchTouchEvent`. Look at the screenshots. Headless Chrome
  hangs opening a page when `DISPLAY` points at a display that has gone away: unset it.
- A test server starts locked (the passkey lock is always on). Open it at `http://localhost:<port>`
  (a passkey cannot belong to an IP address), give the browser context Chrome's virtual
  authenticator (CDP `WebAuthn.addVirtualAuthenticator`), get a code from `mobimux enroll` with the
  test server's `XDG_STATE_HOME`, set up a passkey on the lock screen, and save the context's
  storage state for the other tests to reuse. Never add a way around the lock for tests.
- Sending real prompts to a real agent costs the user money: test the prompt path on a stand-in
  program named like the agent (a script called `pi` that echoes) on a private tmux socket. Give a
  script stand-in a direct interpreter (`#!/usr/bin/python3`), not `#!/usr/bin/env`, or its process
  is named after the interpreter and no plugin matches it. Asides start the agent program found on
  `PATH`: test them with a separate mobimux on another port whose `PATH` starts with the stand-in's
  folder (and `XDG_STATE_HOME` pointing at a scratch folder), never through the user's service.
- The full list of what to exercise is TESTING.md.

## Review

Before finishing any change, review the whole repo, not just the diff, for these points, and fix
what you find in the same change. On non-trivial changes, when the harness supports subagents,
overlap this with the test and build step by running 3 concurrent read-only reviewers—one each for
**performance**, **correctness** (including docs/comments/leaks/cleanliness), and **security**
(including keys/tokens/privacy/protected data). Report only real issues, each verified (grep, read,
or run), as `file:line`, problem, fix.

- **Correctness**: edge cases, error paths, async/RPC ordering and races, cancellation and cleanup,
  lock hygiene, restart/recovery invariants, backend–frontend protocol agreement, and tests that
  exercise real failure modes rather than tautologies.
- **Spec drift**: every behaviour in the code is in SPEC.md, and SPEC.md describes nothing the code
  does differently (apart from its Not yet section). DESIGN.md matches the code.
- **Private data**: no keys, tokens, passwords, internal hostnames, personal paths, session files,
  or real conversation content in tracked files or history (`git log -p --all`).
- **Clean code**: no dead code, unused exports, imports, types, or dependencies; no history comments
  ("previously", "no longer", "legacy", TODO); no comment that no longer matches its code; no agent
  named outside its plugin.
- **Security**: Host and Origin checks on every route and the WebSocket upgrade; no agent output
  reaches the DOM unsanitized; files from disk only through `/file`, only to an unlocked login,
  always with its sandbox policy; no shell
  string built from tmux names, paths, or agent output.
- **Performance** (in order: how soon the phone shows something, then CPU, memory, disk): no work
  per output chunk, keystroke, or event that grows with the conversation or transcript size;
  transcripts followed from an offset; no tmux run per scan for a pane whose window had no output;
  no large library in the main bundle that only one view needs (xterm.js loads with the terminal);
  no unbounded queues, maps, or buffers; no timer or watcher that outlives its pane or client; no
  disk write when nothing changed. DESIGN.md's Performance has the figures to compare against.

## Layout

See DESIGN.md's Repository layout. Update both when the layout changes.
