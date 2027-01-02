# mobimux — testing

How to check that mobimux does what [SPEC.md](SPEC.md) says. SPEC.md says what mobimux does;
[DESIGN.md](DESIGN.md) how it is built; this file how to test it. Update it with any change to
either that a check here covers, and add checks for new behaviour.

## Where and how

Most of this runs on a test server (its own port, state folder and tmux socket) with stand-in
agents, so no test costs money or touches the user's agents.

- On a real phone (or a browser emulating one with touch), with agents started both by mobimux and
  by hand in plain tmux on more than one tmux server.
- Tests need no account, token, model or network: `cargo test`, `npm run check` and `npm run
  build` pass in a network namespace with no interfaces, an empty home folder and an environment
  holding only the toolchain's paths. The shell-prompt test starts tmux on a socket in its own
  folder under `/tmp` and removes the folder, so even without `TMUX_TMPDIR` it leaves nothing in
  the user's socket folder; `at_shell_prompt` runs `ps`; no test starts an agent or touches the
  user's tmux servers. Test folders are named `/tmp/mobimux-test-*`, and cleanup removes only the
  exact folder the test made. Never `rm -rf /tmp/tmux-*`: it matches `/tmp/tmux-<uid>`, the user's
  live socket folder, and removing that disconnects new tmux clients (mobimux included) while the
  server and its agents keep running. CI
  installs tmux on the macOS runner and uses no secrets beyond GitHub's own token for publishing a
  release.

### Linux checks on macOS

macOS does not compile `cfg(target_os = "linux")` code, and its rustdoc can differ from CI's.
Run the Linux test job's commands in a container (Docker or another Linux-container runtime)
concurrently with the macOS and web checks, not after them. Build `web/` first because the server
embeds `web/dist`, then start the container and run the macOS checks while it works. Its target
volumes and container-local tmux share no test state with the host; the first run also pulls the
image and builds a separate target, so later runs are quicker:

```sh
(
  set -e
  msrv=$(sed -n 's/^rust-version = "\(.*\)"/\1/p' Cargo.toml)
  mkdir -p "$HOME/temp"
  ca=$(mktemp "$HOME/temp/mobimux-ca.XXXXXX")
  trap 'rm -f "$ca"' EXIT
  security find-certificate -a -p /Library/Keychains/System.keychain > "$ca"
  docker run --rm --tmpfs /tmp:exec \
    -v "$PWD":/src:ro -w /src \
    -v mobimux-linux-target:/target \
    -v mobimux-cargo-registry:/usr/local/cargo/registry \
    -v mobimux-rustup-downloads:/usr/local/rustup/downloads \
    -v "$ca":/tmp/mobimux-ca.pem:ro \
    -e CARGO_TARGET_DIR=/target \
    -e CARGO_HTTP_CAINFO=/tmp/mobimux-ca.pem \
    -e CURL_CA_BUNDLE=/tmp/mobimux-ca.pem \
    -e SSL_CERT_FILE=/tmp/mobimux-ca.pem \
    -e RUSTUP_USE_CURL=1 \
    "rust:$msrv-bookworm" bash -c '
      set -e
      apt-get update
      apt-get install -y --no-install-recommends cmake clang tmux
      RUSTUP_TOOLCHAIN=$(cd / && rustup toolchain list | sed -n "1s/-.*//p")
      export RUSTUP_TOOLCHAIN
      rustup component add rustfmt clippy
      cargo fmt --check
      cargo clippy --all-targets --locked -- -D warnings
      cargo test --locked
      RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --locked
    '
)
```

The command uses the MSRV from Cargo.toml and selects the toolchain already in the image, so it
does not download rustup's `stable` channel. `rustup component add` supplies the lint tools the
image omits. macOS's system certificates go to the container because a corporate proxy may
re-sign HTTPS; the temporary file lives under `~/temp` because some Docker VMs do not share
`/tmp`, and the subshell removes it on exit. Named volumes keep the Linux target, Cargo registry
and rustup downloads across runs, and `CARGO_TARGET_DIR` keeps Linux artifacts out of the macOS
`target/`. On Apple silicon the container is ARM64 unless x86_64 emulation is selected; this
check catches Linux compile, lint, test and rustdoc failures, but it does not replace macOS
testing (run locally while `ENABLE_MACOS_CI` is `"false"` in `.github/workflows/ci.yml`) or CI's
x86_64/ARM64 release builds. The tmpfs `/tmp` keeps the socket tests off
overlayfs, which can give a recreated socket the same inode and timestamps and make it look like
the old one.

## Connectors

- `cargo test` covers the connector contract without a network: the registry has tmux, a tmux
  session carries its server/pane and full capabilities, and a fake hosted session appears in the
  same tree and label group as tmux sessions, with its connector, `caps`, harness and conversation
  source. The hosted fixture has no terminal or screen, so the page can hide those actions.
- A session's `caps` narrow its connector's defaults: an agent outside tmux is read only (no
  prompt, answer, terminal or notifications), and the tree keeps it in the outside list.
- A hosted session has no local file folder: `/file`, `/render`, `Look` and completion cannot fall
  back to the server's home. tmux and outside sessions keep their folders.

## Home page and sessions

- Main page: agents appear, change state, and leave; subagents appear and finish. Each lands in its
  group: a stand-in asking a question in Needs you with its answers, one working in Working with
  its activity line and running time counting by the second, one that answered while its chat was
  closed in Finished, unread until its chat is opened, an agent found idle in Idle. A transcript
  whose usage nears the window shows a red "nearly full" bar.
- Multiple screens in one tmux session, with shells and several stand-in agents on a private
  server: the first agent pane in window/pane order is the only top-level row and uses the bare
  session name. Every other pane, including a shell before it and any number of agent or shell
  panes after it, nests in tmux order with its `session:window.pane` name; none also appears at
  the top level or in other panes. Nested agents open their own chats and nested shells their own
  terminals, with their own gestures. A nested agent's question puts the session in Needs you and
  answers there, nested previews match search without separating the hierarchy, and archiving
  keeps it together. Ending the primary promotes the next agent pane. A shell-only session stays
  in other panes. `sessionpanes.test.ts` covers primary selection, all panes before and after it,
  and shell-only sessions. The screenshot scene's nested `release:1.0` has a live `sleep` tool:
  the screenshot driver expands its **Subprocesses** section and requires the tool row's closest
  agent group to be `release:1.0`, not `release`, before taking the picture. Its subagents,
  background tasks and asides must stay inside that same group, indented beneath their agent.
- Moving screens by drag/drop, on a private tmux server with stand-in agents: hold a shell,
  drag it to a label chip and check the label still applies; then drag it into a primary agent row
  and check the confirmation names the screen, destination, pane count, source removal and
  inherited labels. Accept: the pane key and process survive, the source session is gone when its
  last window left, and the shell appears as a nested screen under the destination's labels.
  Cancel and drop elsewhere move nothing. Also drag a secondary window containing an agent from
  one multi-window agent session onto another: its pane key, process and viewer survive, the
  source session and primary agent stay, the screen nests under the destination, and the
  destination's active tmux window is unchanged. A primary agent's own window is not draggable
  (neither is another pane in that window), reviewers, asides, self-drops and targets on another
  tmux server are refused, and an active follow-up run blocks the move. On a phone-size touch
  browser, drag auto-scroll brings the agent into the list's visible area, and a moved shell
  leaves "other panes" for its agent; label chips remain targets for every session.
  `moving_a_screen_into_an_agent_preserves_the_panes` checks pane/process identity, viewer-key
  remapping, the source session/primary surviving, the target's active window, and rejection
  cases. `sessionpanes.test.ts` covers which windows are movable.
- Subprocesses, on a private tmux server with stand-in agents that have `sleep` and
  `node … pi-subagents` children: each pane with child work shows a collapsed **Subprocesses · N**
  at the bottom of its group, below the subagents and background tasks, and a pane with only its
  own agent (or nothing) shows no entry. Expanding lists the parent-before-child tree with
  indentation, executable, PID, and agent/subagent/tool/task labels; full command lines are not
  in the tree. A tap on a process row expands it in place: PID, Parent, Program, Started and
  Descendants each take their own `Key: value` line, and full arguments appear one per line where
  boundaries are reliable, with no count heading; another tap collapses it, and the expanded
  state survives a reload while the process lives. Details arrive only on expansion,
  not on every scan; a process that ends reports that its details can no longer be read.
  Environment and working directory are not shown. The open subprocess section survives a reload
  on that device, and rows disappear as processes exit.
  Swiping a process row left shows one **End**; the first tap changes it to **Confirm** without
  opening a sheet, and the second stops that process and its children, its row disappears, and
  the session and its own agent keep running. On macOS, a child started with an empty argument
  shows no argument section at all, with no command line or environment values; a child with
  ordinary arguments shows one argument per line, including arguments with spaces. Ending the
  session ends its child processes too. Unit tests:
  `subtree_with_depth` is parent-before-child and bounded, sibling processes keep a stable order
  by start time then pid across different insertion orders (`subtree_order_is_stable_and_nested_by_start_then_pid`),
  pi subagent runner arguments are recognized, a process can be ended only when it is a live
  descendant of the pane, not the pane or its agent, a launcher between the pane and its agent
  is not listed as a subprocess (`ancestor_pids` includes the agent, its wrappers and the pane),
  mobimux's own helper is not listed, survives End subs and ends with the session
  (`mobimuxs_own_helper_is_not_a_subprocess_of_the_agent`),
  a zombie is not a live process, `process_info` returns full arguments and identity for a live
  descendant and rejects a process outside the pane. Tests that wait for a process to exit,
  a pasted prompt to arrive, git state to change or a shell prompt to appear poll for the
  condition with a deadline, rather than asserting after a fixed sleep; the TLS test's network
  timeout is generous too.
- Text size, at 412 px wide: at 18 and 26 px the home rows, start/new-session sheet, labels,
  menus, session page, settings, dialogs and lock screen all follow the same per-device size. A
  two-finger pinch on the home page or a sheet changes it, and it is the same on every page,
  chat included, after a reload; a pinch in a zoom box or the terminal changes only that
  content's zoom. At 26 px no important text is clipped or overlaps, and long names still give
  way with an ellipsis. Raising the browser's default font size scales the pages too, while chat
  keeps its own size. Lock sits immediately right of Reset in Settings, is off by default and is
  remembered on the device: on, A− / A+, Reset, page and chat pinches, zoom-box and full-screen
  pinch/double-tap, and terminal pinch/font scaling do nothing, and the Settings/Quick controls
  controls are disabled; scrolling, one-finger panning and automatic fitting still work; the Lock
  button itself unlocks. Browser/OS font and zoom settings are not changed.
- Start sheet models, on a test server on a private tmux socket whose `PATH` starts with a
  stand-in `pi` (it answers `--list-models` from the real pi, and otherwise records its arguments
  and sleeps): the model row follows the agent (no row for a shell), with Default and the
  harness's own list (Claude Code's aliases, pi's table). The model of the last session this
  device created is filled in first on reopening, for that agent; a failed start leaves it as it
  was. A template saves its model and starts with it; a template whose model is gone says so in
  the list, and starting it says the harness has no such
  model. Starting pi with a model records `--model <provider/model>` as its first arguments.
  With a stand-in whose `pi --list-models` prints 1,200 models, the start sheet's model button
  opens a popup: Default plus the first 200 models and the count, a search field that narrows by
  provider and model terms as they are typed (and hides Default when it does not match), a
  no-match line, and a selected model kept when a filter hides it. Set with nothing chosen says "Select a model first." and stays open; choosing
  a model and Set closes the popup and shows it on the button; Default can be chosen explicitly;
  Cancel changes nothing. Typing makes no additional model-list request. The same popup works in
  a reviewer's ⚙ in Settings → Follow-ups. Unit tests: pi's `--list-models` table read as
  `provider/model`, each plugin's model list, `accepts_start_model` (including Claude Code's full
  `claude-…` model names and `[1m]` suffix, rejecting flags and malformed names), `actions::create_on`
  starting with an accepted full model after renaming an existing session away and writing no orphan
  instruction file on model rejection, `server::models_for_request` keeping accepted current/pane
  models in the list while dropping invalid ones, and start arguments; `modelsearch.test.ts` covers
  empty, case-insensitive, multi-term and no-match filtering.
- Text boxes, at 412 px wide by touch, in the light and 8-bit themes: the setup code, the message
  box, find, the start sheet, the label editor and a saved prompt's box show no ✕ while empty
  (the start sheet's filled-in folder shows one); typed into, ✕ sits inside the box at the right
  (top right in a taller one), plain (no button frame on pages or in 8-bit), and the text stops
  short of it; a tap leaves the box empty and focused, and the message box's saved prompts come
  back. Search boxes show no second, browser-drawn ✕.
- Started with no locale, as launchd starts it (`env -i HOME=$HOME PATH=$PATH mobimux`): the main
  page lists the same agents, and a session or folder name with non-ASCII letters reads the same.
- Dead tmux sockets and open files, on a test server whose `TMUX_TMPDIR` socket folder holds one
  live tmux server, 150 sockets nothing listens on dated two minutes back, and one made just
  before, started under `ulimit -S -n 256` as launchd would: the log says the open-file limit was
  raised; within a few seconds the 150 are gone and logged as removed, the live server's socket
  and the new dead one stay, and the new one goes a minute after it was made. The process holds
  a handful of open files throughout. Unit tests: a dead socket is skipped once its command
  fails, kept while young and removed once old; a socket something listens on is never dead; a
  server started again on a dead socket's path is asked again.
- Sort: by name by default (one list, A to Z); What needs you from the sort menu shows the groups;
  Recent change is one list; the choice is kept after a reload. The search field sits at the left
  of the row with Sort at the right, and filters as you type by session name, the creation date
  shown and the last message shown in
  the card; every term must match, group counts follow, the ✕ clears it and restores every card,
  and a query with no matches says so. A non-empty query gives the field a strong red outline and
  bold red text, still there after the field loses focus; clearing it restores the normal style.
  Typing sends no search request.
- Text search: `textsearch.test.ts` covers empty queries and case-insensitive terms across the
  name, creation date and preview text.
- Past sessions, with hand-written pi and Claude transcripts under scratch config homes: Search
  has no **Past** button, filters live cards client-side, and never sends a server request while
  typing or pressing Enter. When **Past sessions** is collapsed, typing in Search filters live
  cards only. Expanding **▸ Past sessions (30d)** sends one `past_sessions` request, shows a
  subtle loading spinner while transcripts load, excludes sessions already live above, and
  displays each conversation's remembered tmux name (when known), title (including pi
  `session_info` names and Claude custom/AI titles), agent, time, and folder. While expanded,
  Search also filters only the rendered past cards client-side within the currently loaded scope;
  **Show all (slower)** loads older transcripts (`all`), updates the scope to **(all)**, and
  client-side Search immediately filters across the full loaded list. Tapping a row or swiping
  right (**Resume**) prompts for confirmation and resumes into its original folder (reusing its
  remembered tmux name or transcript title when free, or opening the existing session if it became
  live); swiping left (**Delete**) prompts before permanently deleting the transcript. Unit tests
  cover plugin session summaries (including pi `session_info` set/clear), cutoff skipping and full
  scans, resume args, incremental appends, tool-result exclusion, equal-size and larger atomic
  replacements, oversized newline-less line resynchronization, and symlink-safe discovery and
  deletion (both symlinked files and symlinked group folders). `restore` tests canonical
  symlink/live matching, deduped newest-first non-live listing, title fallback naming, opening an
  already-live session on resume, live/resuming deletion refusal, and resume-registry cleanup;
  `server` tests that locking aborts in-flight unlocked background tasks and delivers no late
  replies.
- Recovery, with a mobimux on a private tmux socket and invented sessions: create two windows,
  splits, an agent with a hand-written transcript, an ordinary shell, an aside and a follow-up
  reviewer. The first non-empty topology writes `snapshots.json` after five quiet seconds; further
  snapshots save at most once an hour and only when the topology changed, keeping only the 20 most
  recent, and an empty scan leaves the last useful snapshot intact. Kill only this private test
  server and invoke Settings → Session recovery or the home banner. Choosing a snapshot from the
  list shows its sessions without a date/time picker or redundant name header; asides do not
  appear, reviewers start unchecked, live transcripts say Already running, and cards show their
  original saved session names without pre-appending `-restored` (colliding names automatically get
  `-restored` on recovery, refusing if `-restored` is also in use). **Recover selected** prompts
  for confirmation before restoring.
  Restore recreates every window/split and exact layout, applies
  labels/pins/archive/follow-up metadata, resumes verified agents in their original folders, and
  starts plain shells (never the old commands) in other panes. A transcript already live inside or
  outside tmux opens/skips rather than duplicates. Opening an agent goes to chat and a plain shell
  to terminal.   Unit tests cover hourly gating, unchanged-layout skipping, manual **Backup now** (bypassing the
  hourly interval and settle window while still skipping unchanged topologies and rejecting empty
  scans), the 20-snapshot cap, empty scan preservation, release of registered resumes on every
  failed recovery, usage resume validation, `recover_applies_plugin_pane_env_to_every_restored_pane`,
  and `new_owned_session` creating a missing `0700` tmux
  socket folder (refusing a symlink) so recovery and new sessions succeed after a reboot before any
  tmux server exists.
- Hold-drag of a row survives the browser's own link drag: with a mouse (which drags links
  natively, as Chrome does after a hold on a Galaxy Tab S9), a row held 700 ms then moved shows
  the drag ghost, and no `dragstart` or `pointercancel` reaches the page; with touch the same.
  Before the fix the mouse case saw `dragstart, pointercancel` and no ghost.
- Picked labels show in every theme: in the start sheet, a ticked label's background differs
  from an unticked one's in 8-bit (accent blue, white text, pressed in), light, dark and high
  contrast; in 8-bit the chosen chip on the home page's label bar stands out the same way.
  Drag/drop in 8-bit, with a shell dragged: the agent row and label chip targets carry a 3px
  dashed `--bad` outline at 3px offset; the hovered agent row keeps its hard shadow with a
  `--bad` ring and a butter fill, and the hovered chip a `--bad` ring, so neither is lost against
  the pastel styling or state shadows. The same drop-target checks pass in every holiday palette.
  A nested shell's **Free** swipe action is sky with dark text in 8-bit, not the generic white on
  the button background.
- Starting (the claude stand-in, which stays up): + opens the sheet; started from the sheet with a
  label, the next + opens the sheet filled in with the same agent and folder, and starts nothing
  until Start; the first prompt completes self-named paths; a row's swipe left shows Follow-up and
  End subs when its scope has nested agents or child processes, else Follow-up and End, with no
  Model, Rename, Pin or Unpin, and swipe right shows Rename and New. Each End or End subs becomes Confirm on the first tap, with a glow that fades over
  two seconds, and acts on the second, without a dialog; a tap elsewhere closes it unarmed.
- With no agent running: the welcome, its start buttons (the stand-ins first on `PATH`, since they
  start agents), and no rows tip.
- Labels: filter by them in the chips and the drawer (which has no All sessions or No label
  entries, and ends with Create/edit labels); rename a session and keep its labels. Rename from the
  menu, a swipe action and the Session name field in the sheet opened from a chat's title. With a
  real pi, renaming also sets its session name to `<name>-yyyyMMddHHmmss` (the local date and
  time), which its footer and session list show; a receipt without `rename` is not signalled, and
  Claude Code keeps its own name.
- Label pages: Create/edit labels (drawer and ✎ chip) lists each label with its count and
  instructions; + New label with a name, instructions and two ticked sessions creates it on both in
  one change; a new label with an existing name is refused, saying so; renaming one onto another
  asks to merge, and both labels' sessions end with the merged one; unticking a session takes the
  label off it; Delete label asks first. Leaving the editor returns to the page it came from (a
  chat's session page, the labels page). An existing label has no Save or Cancel: a tick, a switch,
  a name and a folder left, and instructions a second after typing each reach `state.json` and a
  second open editor; going back while still typing saves it; cancelling a merge or emptying the
  name restores it; the field being typed in is never overwritten. Settings has no Labels card. The store's tests cover one
  save renaming, setting instructions and giving and taking sessions, and refusing a taken name.
- Created: every session row (agent or other program) shows when its session was created and how
  long ago, in the light and 8 bit themes; a long name keeps its room and the date is cut first.
- Pin and archive: pinning from the row menu or selection bar puts the session first with its pin
  left of its icon and an accent stripe on its left edge (in the light and 8 bit themes, where it
  sits beside the state's stripe), and the store keeps it (Unpin in the same menus); Archive in
  the row menu moves it under Archived · 1, sets the tmux
  option, and the fold opens to show it; an archived asking agent makes the fold say "1 needs you";
  Unarchive brings it back and takes the option away. The store's tests cover pins following a
  rename.
- Label instructions: instructions saved from the label editor reach the store; the start sheet,
  with that label ticked, says they go along; the stand-in pi started from it gets
  `--append-system-prompt <file>` with a private file holding the instructions (the stand-in logs
  its arguments), its first prompt is pasted into the pane, not passed as an argument, and the
  new session has the label; in a running labelled agent's chat, the session page puts the
  instructions in the message box. The plugins' tests cover the arguments, the store's merging and
  dropping instructions.
- Label project folders: a label's editor has a **Project folder** field (empty = none), which
  completes folders from the home folder, and an **Apply to sessions** button. Saving a label
  with a folder and adding it to sessions sets their
  project folder once; later label edits and removal do not change it, and the session can
  override it afterward. Adding several labels uses the last non-empty folder. A new session
  created with a labelled template/start directory takes the label folder after the creation
  directory. Empty label folders are ignored. The store's tests cover persistence, rename and
  delete.
- Sorts: Created lists the newest session first; Label shows a section per label (a session with two
  labels under both) and No label last. The start sheet's form begins with Session name, above
  Agent, and fills in the program and folder this device started last. Its folder field, focused empty, lists the running agents' folders; `~/pro` adds
  `~/projects/` (folders only, a file there is left out); a tap on it lists its folders; a folder
  picked as `~/…` starts the session there; an absolute path completes too.
- A start in a folder that does not exist (a chat's project folder removed, then New → Start)
  shows Create the folder? with the folder; Cancel starts nothing and makes nothing; Create folder
  makes it (nested folders too) and the agent opens in it. Unit tests cover the missing folder
  surviving the connector as `NoFolder` before tmux is touched, a file in the way refused, an
  existing folder left as it is (`a_missing_start_folder_is_named_and_made_only_when_asked`), and
  the `no_folder` reply carrying the request (`a_start_in_a_missing_folder_carries_its_request_back`).
- Start templates: Save as template keeps agent, folder, labels and prompt; the start sheet lists
  it; a tap starts it with its prompt; a hold deletes it after a confirmation. The store's tests
  cover replacing by name, the limit, and labels following renames and deletions.
- Continue on the computer: the row menu copies `tmux -L <test server> attach -t alpha`.
- Follow-ups, on a test server with stand-in agents: Settings → Follow-ups lists the default
  reviewers (Code, Performance, Document) and actions with a ⚙ each and no on/off switches; AI
  remediation has a ⚙ with the same name/agent/model/prompt fields as a reviewer, saved as the
  default. A session's swipe-left sheet lists a **Project folder** (required; empty blocks the
  reviewer/action switches and **Run enabled reviewers & actions now**; `~/…` and absolute paths
  work, a missing folder is refused when enabling/running), completing folders from the home
  folder, with the shared explanation "This folder controls where reviewers and remediation
  agents work.", then every reviewer and action with switches and ⚙ overrides. Reviewer and AI
  prompt editors complete self-named paths. Starting reviewers uses the project folder; baselines, changed-file lists, prompts
  and git actions use it too. A run started where the project folder differs from the session's
  own folder saves the project folder as its cwd, so its reviewers and AI remediation start there,
  shell commands run there, branch and commit-message `{folder}` placeholders expand to it, and
  the AI guard does not report a changed folder. Clearing the folder switches the enabled
  reviewers/actions off. There is no Done button, so it closes by a tap outside or Back. A ⚙ opens its options over the sheet, nearly as tall as Follow-ups, with the reviewer
  prompt field filling it; changes apply as they are made, a value changed from the default is
  marked "≠ default", and there are no Save or Use defaults buttons; tapping outside closes only
  that options sheet and leaves Follow-ups open. Tapping a "≠ default" mark restores that reviewer
  or action's defaults without toggling its switch. Switching on two reviewers starts them after
  the stand-in's stop, four quiet seconds after it worked; a stop after a failure or interruption
  starts them the same way, a question does not, and a session with Only when files changed starts none when the folder is unchanged. A session can switch on an action with no reviewers and run
  it after the stop. Reviewer and remediation sessions nest under the parent agent's row (and one
  whose parent ended stays visible at the top level, marked). The run page shows each reviewer's
  and the remediation agent's state and reply; the completion notification opens it. Post-action tests use a temporary git
  repository: branch creation, staging only the files changed while it worked, commit, and push of
  only the current branch to a local bare remote (never `--all`); `-A`, force-with-lease, the shell
  command and its timeout are covered. A guard test changes the folder while reviewers run and
  checks that git/shell actions are skipped and the notification says why. Unit tests: a stop
  triggers once with its baseline after the quiet period, a failed stop triggers too, a question
  and a reviewer do not trigger, a session can switch on actions only, placeholders are expanded
  and branch names sanitized, a repository baseline changes with files and stages them, and the
  default prompts mention security, secrets and responsiveness. `ai_prompt` carries the run and
  folder, baseline commit, changed files, and the live reviewer sessions associated with the
  parent, with their plugin-resolved transcript paths; it has no parent transcript and does not
  use tmux to read them. State tests show AI waits for every reviewer, starts once, completes
  (including work and idle between scans), fails before the git actions, and is failed rather than
  repeated after a restart. Reviewers from an earlier run are found by their live tmux session
  association; with no associated reviewers, or none with a transcript, AI remediation is skipped
  without starting a session and the run page says why; the git actions still run. A long
  remediation prompt is pasted into the new session, as every first prompt is, so it starts and is
  submitted without a long command line. With a stand-in remediation agent, check its edits land
  before git branch
  and are included by selective git add; never use a real remediation run for this check.
- Follow-up icons on the home page, with stand-in agents: switching on two reviewers, git commit
  and git push puts an eye with 2, then the commit and push icons, at the end of the session's
  folder line, and its `aria-label` names both reviewers and both actions; switching **Only when
  files changed** off adds the struck-through file first; switching everything off removes them.
  While a run for the session is active they take the accent colour. Reviewer rows show none, a
  second agent pane of the session shows the same, and a tap on the icons opens the chat.
- Git status marks on the home page, with stand-in agents: a session whose project folder is a git
  work tree with a modified or untracked file shows the git icon before its follow-up icons; a
  session with no project folder (even in a dirty work tree), a clean repository, a
  non-repository folder, and reviewer sessions show none. Committing or reverting the change
  removes it within a scan or two; while an agent works in the folder the mark follows changes
  within a few seconds.
- Gestures, with touches sent through CDP: a swipe left shows **Follow-up** and **End subs**
  when the row's scope has nested agents or child processes, **Follow-up** and **End** otherwise
  (shells and reviewers show only **End subs** or **End**), and stays open across a tree update;
  a tap elsewhere closes it. **End subs** becomes Confirm, then ends the scoped
  reviewer/remediation sessions and their subprocesses and stops the child processes on the second
  tap, leaving the pane and its agent running. A swipe right shows **Rename** and **New** for
  agent sessions and free-standing shells, **Free** and **New** for a shell nested in an agent
  session, and nothing for a reviewer session; **New** opens the start sheet pre-populated with
  that row's agent (or shell), current model, project folder (or pane cwd), and labels, with
  session name and first prompt blank. Changing the start sheet's folder reloads models for that
  destination folder while keeping the chosen model, and starting rejects a model not offered in
  that folder (unit-tested with two distinct folders and unset `HOME` in
  `models_list_and_create_validation_use_the_destination_folder`). Follow-ups is also in the row
  menu; a hold and drag onto a chip lights it, does not scroll the page, and gives the label. On a
  touch screen, a tap on the revealed left-side **Follow-up** opens the Follow-ups sheet and a tap
  on the revealed right-side **Rename** or **New** runs it (neither tray is closed on pointerdown
  first). On a desktop (hover/fine-pointer) viewport, every row with swipe actions has a gear at
  its bottom right: it opens the same actions (Rename/Free, New, Follow-up, End/End subs), Escape
  closes it, and the swipe trays keep their icons; a subprocess row's gear has End,
  which becomes Confirm on the first tap and removes the process on the second while the session
  stays. The gear is hidden on touch-only
  screens and in selection mode. In selection mode the bar has Label, Pin, Follow-up, End and ⋯;
  Archive is under ⋯. Follow-up opens a sheet whose reviewer/action switches and ⚙ overrides
  apply to every selected agent session, reviewer and remediation sessions left out, and saves
  each one, replacing its own overrides.
- Ending nested panes and multi-pane shell sessions, on a private tmux server with a primary agent
  (with its own subprocess, aside, and reviewer) plus a nested shell window and a split nested
  shell: ending a nested shell (window or split) ends only that pane and its own child processes,
  leaving the parent agent session, its subprocesses, its aside, and its reviewer running; **End
  subs** on a nested shell stops only that shell's child processes; ending one pane of a multi-pane
  shell-only session leaves the remaining pane alive until the last pane is ended; ending the
  primary agent row ends the whole session tree. Covered by
  `ending_a_nested_shell_leaves_its_agent_session_running`,
  `ending_one_pane_of_a_multi_pane_shell_session_keeps_the_other_pane`,
  `stale_nested_pane_close_scope_never_targets_surviving_session`, and `sessionpanes.test.ts`.
- Freeing a nested shell, on a private tmux server with an agent and a shell split into its
  window: the shell's swipe right shows **Free** and **New**, not Rename; a free-standing shell's
  shows **Rename** and **New**. Free confirms, then the shell and its processes become a top-level session while the
  primary agent and every other pane stay, and the new row has the source's labels. The pane key
  is unchanged, and terminal viewers split from any sibling viewers. The source session remains.
  `freeing_a_nested_shell_makes_a_top_level_session` covers the source/primary and labels, pane
  identity, and per-pane viewer counts; `sessionpanes.test.ts` covers which shells are freeable.
- Spawning a nested shell from swipe-right **New**, on a private tmux server with an agent session
  and a nested shell: swiping right → **New** on either the nested shell or the parent agent session
  and starting a **shell** opens a new tmux window inside that same session at the chosen folder
  (hiding Session name, Labels, and Save as template while shell is chosen; switching to an agent
  restores those fields and starts a top-level session; standalone shell sessions start a new
  top-level shell session). Covered by `creating_nested_shell_adds_window_in_same_session`,
  `creating_nested_shell_rejects_auxiliary_missing_and_bad_dir`,
  `create_on_applies_plugin_pane_env_to_new_sessions`,
  `pane_creation_applies_env_without_mutating_existing_session_env`, and `sessionpanes.test.ts`
  (checking that every pane mobimux creates carries plugin `pane_env`, including `PI_HYPERLINKS=1`,
  without mutating an existing attached session's environment).
- Running model and session sheet, on a test server with a real pi in a private tmux socket (no
  prompt sent): the home card shows pi's bare `provider/model` (no "Model" prefix, truncating long
  names from the start with a leading ellipsis so the trailing characters stay visible) from its
  footer before any transcript.
  Tapping the chat title opens a session sheet with only Session name and Project folder (no Model
  row): Save renames the session and tree, and Project folder is the same value as the Follow-ups
  pane and the session settings card (set it in one and see it in the others; clearing it switches
  off that session's reviewers and actions); each project-folder field completes folders from the
  home folder. Unit tests: pi reads its footer's model before the first reply, and Claude Code's
  `/model <alias>` names the model before its next reply.
- Selection mode, the same way: a hold selects a row and swaps the header for the selection bar;
  the back gesture leaves it, staying on the home page; a tap selects another without opening it;
  Label for two half-ticks a label one of them has and gives it to both; dragging a selected row
  onto a chip labels every selected session; Pin and Archive on the bar pin and archive both (and
  read Unpin and Unarchive once they are); ⋯ Send a prompt… with a saved prompt's chip, edited in
  the box, queued for two stand-ins (one working, one idle) reaches the idle one within 5 s and
  the working one once it stops, and Send now reaches both at once; ⋯ Reload harness… asks once,
  naming both, and queues each one's reload command; End becomes Confirm and a second tap ends
  both (on a test server only); no selection entry is left in the history; the bar fits a 412 px
  wide screen.
- From the home page's menus: delete an aside, end a session (on a test server only). Ending a
  session with a child process, a follow-up reviewer and an aside ends them all; ending an aside
  leaves its main session and sibling asides running; ending the main session ends all its asides.
- Add a second (test) mobimux server in the mobimux sheet, switch to it and back; both know both,
  and no request carries the list.
- A session mobimux did not start: after mobimux stops viewing it, its options are as they were
  and tmux sizes it again.

## Usage limits and idle re-prompting

- Usage-limit detection, with made-up screens and structured errors only: Claude's 5-hour
  (`You've hit your 5-hour limit · resets 6pm (Europe/London)`), weekly (`resets Dec 7, 1pm
  (Europe/London)`), footer (`limit resets 6pm` + `Continuing automatically at 6pm · esc to
  cancel`), Opus/extra-usage and raw `usage limit reached|<epoch>` messages yield only explicit
  matches; scrolled-up limit text above a ruled input box without an active footer or tail error
  and ordinary prose about limits yield none. IANA-zone reset times, date-before-time clocks,
  built-in agent timers (`cancel_keys: [Escape]`, `dismiss_keys: []` on `esc to cancel`), and
  retry-after are checked. Claude `system` `informational` records emit `Ev::Status` rather than
  `Ev::User` so notices never render as user bubbles or reset retry sequences. pi's
  429/`rate_limit_error` reads nested reset/retry-after or generic backoff, while 401/403, invalid
  keys and insufficient quota without reset never match. Transcript-tail integration tests preserve
  raw nested reset data while formatting display text.
- Usage schedules, with a stand-in on a private tmux socket: a known reset writes its due time
  two minutes later, generic retries use two minutes/five minutes/one hour and stop after three.
  The 0600 schedule survives a mobimux restart, with no write on an unchanged scan. Queued prompts
  and follow-ups stay held. Before continuing, rescheduling, or cancelling an agent timer, an
  identity/transcript/progress change, a working state, a closed pane, a browser prompt, or a
  changed screen-only terminal turn cancels rather than sending. A recognized blocking dialog's
  dismiss keys run before one exact-once `continue`; the screen remaining unchanged cannot arm the
  same completed sequence again.   **Retry at…** updates and persists the custom due time (rejecting
  past timestamps or times more than 30 days ahead), restores the automatically detected time, and
  optionally sends the plugin's agent-timer cancel keys without losing the schedule to the
  resulting footer or status update; **Cancel** offers keeping vs stopping an active agent timer.
  Cancel, Retry at…, and Resume now share those guards, and home/chat countdowns update without
  rebuilding the touched row. `usage::timed_reset_is_persisted_and_progress_reopens_the_turn`
  covers due-time persistence and progress, `usage::reschedule_and_cancel_agent_timer_survive_settle`
  covers custom scheduling, agent-timer cancellation settle, and rejecting superseded commits,
  `usage::failed_custom_delivery_backs_off_instead_of_dropping` covers transient delivery failures,
  the generic lifecycle test keeps two-minute/five-minute/one-hour
  attempts through three automatic failures and rejects a later user turn, the queue test proves
  queue retention, and `usagetime.test.ts` checks banner/tag formatting and default cancel-timer
  logic.
- Idle re-prompting, with short stand-in delays on a private tmux socket: new global defaults are
  off/60 seconds/`continue`/three/no-tools-stop. The Settings popup saves each field. A session's
  Settings and home row menu change its tmux-local config and show a tappable ≠ default reset.
  Only work followed by uninterrupted configured idleness fires; startup/already-idle toggles,
  questions, failures/interruption, queues, usage waits, asides, reviewers and outside-tmux
  agents do not fire. A follow-up starts first, and idle prompting waits for it. Consecutive
  attempts stop at the configured maximum, a no-tools reply stops when configured, and the next
  user prompt resets both. The home/chat indicator shows countdown/count and Off.
  `idleconfig.test.ts` covers independent overrides; engine tests cover startup, arming and the
  no-tools circuit breaker, fresh ledger sequences across two user-reset cycles, and a stable
  absolute deadline across scans. The frontend decrements that deadline locally without a tree
  redraw every second. No real paid prompt is needed for these checks.

## Chat

- Jumps, with four prompts in a stand-in's chat: at the bottom, ⇈ and ↑ show at the top right, ⇈
  first, while ↓ and • stay hidden (including when the whole chat fits on screen); 70 ms after ↑
  the view is part way, and there 600 ms later; each ↑ (taking the tap over a
  table's ⤢ under it) puts the next earlier prompt 8 px under the view's top; ⇈ reaches scroll position 0 and
  hides. While scrolled up, with the top of the screen inside a reply, and then inside a prompt, •
  shows above ↓ and puts that message's wrapper (its timestamp, when it has one) 8 px under the
  view's top, and stays visible there while still scrolled up; scrolling down keeps it until the
  view reaches the bottom (where both ↓ and • hide), and scrolling above the message keeps it and
  goes to that message's start. Tapping • again at the same start brings it back to .6 before
  the fade. The jumps show at opacity .6 at a
  scroll and hold there through continuous scrolling, without blinking as scroll events repeat;
  once scrolling stops they fade below .6 within a second to .1 after 3 s in every theme; they
  still take a tap there, and are back at .6 on the next scroll. Scrolling across the first
    prompt does not blink the up jumps: their
  visibility holds until scrolling stops, then settles to the right buttons. The buttons' shadow
  is dark in Light and light in Dark, High contrast and LCARS; 8 bit keeps its own hard-edged
  shadow. Scrolled up, a new reply fills ↓ with the accent colour and makes it pulse
  (1 s, .5 to .1, or .6 to .8 in the dark, contrast and LCARS themes) until the view reaches the
  bottom or ↓ is tapped; the arrow stays readable against the fill in every theme. A reply that
  arrived while at the bottom does not fill or pulse it when scrolling up afterwards.
- Composer dictation and Read aloud: Settings → **Jarvis** changes browser speech speed and **Test
  voice** previews it (or uses the local voice service when healthy). The ordinary composer mic
  dictates without sending until Send, and inline edits made while dictating (fixing typos in
  finalized or interim words, typing before or after, or clearing the box) stay intact and weave
  with continuing speech when speech updates, stops, or submits. `speak.test.ts` verifies that idle
  `stopSpeaking()` skips no-op browser cancellation and `speechQueue` appends seamlessly while
  compacting consumed pieces; `speech.test.ts` verifies that `cancel()` (used when tapping Send
  while dictating) ignores late final recognition results instead of repopulating the cleared
  composer and that `onresult` updates only segments from `resultIndex` onward; `dictation.test.ts`
  covers weaving inline composer edits with finalized and interim speech,
  capitalization/punctuation finalization, merged/revised interim words, re-tokenization, CJK
  spacing, clear while dictating, and caret preservation (including right before a live interim
  span); `fswatch.rs` unit tests verify immediate wakeups on transcript appends and atomic
  status-receipt renames while ignoring read-only opens and sibling writes.
- Optional local voice service & persistent floating Jarvis overlay:
  - Rust (`cargo test`): `voice.rs` unit tests verify loopback URL validation (rejecting
    non-loopback hosts, credentials, queries, and unsupported schemes), blocking HTTP 302 redirects,
    Bearer token authentication on `/health`, `/speak_test`, and `/speak` streaming (including
    odd-byte HTTP chunk alignment and lock-during-backpressure frame suppression), structured
    `dialog_json` option metadata, multi-select target deduplication and checkbox dialog identity
    verification across toggles, exact dialog-signature matching, local vs. hosted `TreeVoice.kind`
    handling, rate-limited `probe_fresh` on-demand `/health` probing, deterministic session matching,
    spoken name sanitization, locked-session mutation refusal, explicit start-profile requirement,
    duplicate collision detection, hot pane retargeting over WS, auto-detach on pane exit,
    alarm and timer calls answered with their outcome and the local time,
    detached semaphore-bounded concierge action dispatch surviving session teardown while refusing
    locked execution,
    attaching a freshly spawned pane before `app.tree` scans its agent, speaker HTTP `/speaker_embed`
    and `/speaker_verify` auth/payload validation, soft voice-prompt prefix formatting, fail-closed
    `voice_gate_reason` policy, short replies vouched for by the owner's last prompt (word limit, 10
    minutes, another agent in the pane, a doubted prompt, a closed pane) and passing the dialog gate, corrupt-voiceprint concierge fail-closed daemon configuration
    (`speaker_required` with no profile), and defense-in-depth dialog refusal on low speaker
    confidence;
    `voiceprint.rs` tests verify private `voiceprints.json` persistence, the learned voice (small
    steps, kept near the samples, kept across a restart, forgotten on request and when samples
    change), 16-sample caps, model and
    dimension mismatch rejection, corruption fail-closed handling, embedding omission from browser
    summaries, and no revision or file write when clearing an already-empty clean store;
    `gateway::tests` verify Allowed→Ask voice-gate escalation, `allow_always` semantics, Denied
    preservation, fail-closed unattributed callers, transactional rollback/clear generation matching,
    starting/pending-pane gate migration, `Working -> Idle -> Working` turn tracking, voice starts
    delayed past 15 s, shell-pane expiry, restart persistence of active gates in `voice-gates.json`
    (and removal when empty), and turn-lifecycle cleanup in `observe_agents`; `monitor.rs` tests verify
    omitting `tree.voice` when `--voice-url` is absent; `store::tests::jarvis_settings_validate_persist_and_follow_labels`
    verifies `JarvisSettings` defaults (including speaker-gate toggle and 30–95% threshold bounds), validation bounds, persistence, and label rename/delete
    propagation.
  - Python (`voice/tests/test_concierge.py`): verifies loopback Host/Origin, disabled
    `/docs`/`/openapi.json`, pre-body middleware auth, raw request-body byte caps (413 on oversized
    Content-Length and chunked payloads), Bearer token enforcement, `POST /speak` sentence chunking,
    raw PCM streaming, early-cancel semaphore release, odd-length mic PCM safety, `initial_mode`
    (`"engaged"` vs `"standby"`) startup, 400 ms PCM pre-roll ring buffer, soft-speech VAD start/sustain thresholds (`0.15` / `0.10` when silent; `0.35` / `0.20` during active playback), streaming partial
    wake-phrase detection (word-boundary stability, anywhere in Standby with the words before it
    left out of the request, only at the start after an optional filler once Engaged, wake-only pause without LLM call), standalone and trailing one-shot sleep phrases
    (including `"never mind"` cancelling an open dialog while staying Engaged and returning to
    Standby when idle, plus standalone sleep draining cleanly when an open dialog closes), Standby
    silence on unsolicited replies, 10 s Standby STT rotation cap, `ACTION: ignore` history
    exclusion, sound heard over Jarvis acting only as a stop or wake phrase (leftover echo never
    shown or answered, the user's words before and after it kept apart from it), one cut-off acknowledged once for an
    utterance and never for a tap, the wake phrase acknowledged once for an utterance while Engaged, a misheard **stop**
    counting only alone and over speech, multi-turn `ACTION:`/`SAY:` assistant history formatting and alternation across
    narrated agent replies, `set_session` history/offer wipe and in-flight generation isolation
    across hot A→B switches, deterministic prompt-injection grounding blocking untrusted
    `switch_session` / `start_session` and untrusted section-tag spoofing, `action_result` outcomes
    (`ok`, `ambiguous`, `not_found`, `exists`, `no_profile`), single quiet check-in with 12 s
    response window (including `"yes"`, `"no thanks"`, and ignored chatter surviving VAD's
    `hearing` state transition), `chatter_cap_secs` ceiling, in-flight `thinking` protection
    against check-in timers and single-word background noise artifacts, fallback verbal confirmation
    when `send_prompt` has an empty `SAY:` line and empty-history suppression on downgraded
    `ACTION: sleep`, wake-prefixed `addressed_directly` override refusing `ACTION: ignore` (routing
    multi-word prompts to the agent and asking to repeat on unclear 1-word speech),
    `parse_action_line` spacing/hyphen variant normalization, `promises_agent_delegation` recovery
    dispatching `send_prompt` when an `ACTION: none` reply promises to pass the request to the
    agent, or a dialog action comes with no dialog open (while respecting read-only/dialog guards), `pcm16_rms_db`
    level calculations, a stop misheard after the wake phrase over Jarvis
    (`match_stop_after_wake`) or after a misheard wake phrase (`match_short_stop`), words that only sound like a stop or the wake
    phrase (`match_over_speech`), his last words misheard and faint not taken for the user's, though a faint
    "yes" is (`is_like_tts_echo`), his whole sentences coming back as loud as the user left out while
    the user's words around them and answers in the user's own voice are kept (`strip_own_words`), his voice lowered as soon as someone may be talking, but not for long
    for a television (`_note_talk_over`), and whisper-level (`0.18`) VAD activation + full-duplex stop-word barge-in
    with echo rejection, full-duplex stop-word barge-in across
    the entire client playback horizon (`match_fast_stop` / `match_barge_stop` /
    `match_explicit_agent_stop` / `match_tail_wake_barge` variants, ordered and fuzzy AEC-fragmented
    echo prefixes, echo-scoped negations vs. user negations, tail wake phrases after leaked echo,
    playback-only VAD threshold rejecting `0.22` AEC residual while cutting on `0.45` stop speech,
    STT onset
    artifacts like `"to stop"`, compound-noun/embedded-negation and contiguous/gap-fragmented
    speaker-echo guards, cached partial stop-matching across unchanged PCM chunks, immediate
    `interrupt_audio` emitted before slow TTS worker teardown, immediate partial-STT agent
    interrupt on `"stop working"`, 260 ms fast-finalize on standalone stop commands, room-chatter
    resilience during playback, Engaged wake-prefixed stop interrupting both working and newly
    dispatched `_pending_agent_turn` turns, and MLX `_PriorityGpuExecutor` VAD/STT priority over
    queued LLM/TTS work), fast-path multiple-choice dialog selection (spoken number words, ordinals, STT homophones, partial and
    parenthetical labels, free-text answers, multi-select checkbox combinations, form navigation,
    and no false LLM confirmation on rejected dialog actions), `ActionStreamParser` split-token,
    omitted-`ACTION:` fallback, and truncated `SAY:` prefix safety,
    `SentenceBuffer` chunking, quiet-worker tool silence, proactive dialog narration, audio-worker
    failure reporting, Nemotron `list[str]` token accumulation, GPU-thread VAD materialization, TTS
    speech gain/soft-limiting against mocked engines, and `/health` readiness following the engines'.
    `voice/tests/test_draft.py` covers replies started early: used without asking the LLM again, never
    acted on or spoken before the utterance ends, dropped on more words, a change in the agent or
    another speaker band, not made for words that code answers, the longer wait after an unfinished
    sentence, and reading the context ahead once on attaching and otherwise only while Engaged.
    `voice/tests/test_clock.py` covers Jarvis's alarms and timers: reading Alarm Sync's status,
    lengths, times and days from spoken words, details taken from speech rather than the model,
    targets that must fit the words, unnamed timers told apart by the length they were set for, a
    misheard "timer" put back and other words about time left alone, silencing versus switching off, labels kept inside their
    prompt section, and over the WebSocket a timer set through a question and its answer, a failed
    call never said to have worked, a slow one, one out of reach, a voice to be confirmed on
    screen for an alarm but not for a timer, an agent's reply held meanwhile, an interrupted request's outcome, questions that change
    nothing whatever the model writes, and other words reaching the agent. After changing its prompt or the model, also try about 60 phrasings against the real
    model (plan only, make no calls): none may plan a call the words did not ask for.
    `voice/tests/test_cuda_engines.py` (Linux engine libraries only, skipped elsewhere),
    `voice/tests/test_mlx_engines.py` (macOS only, skipped elsewhere before importing `mlx_engines`: MLX `_PromptKvCache` pinned/dynamic prefix reuse, compact
    slicing, byte/entry eviction, hybrid `ArraysCache` + `KVCache` and `RotatingKVCache` mutation-isolated exact-boundary
    snapshotting across read-ahead/draft-miss/multi-turn prompts, control-token sanitization against role injection,
    non-trimmable fallback, cancellation commits, interleaved event/clock protection, `rehear()` Cohere kwargs,
    duration-scaled token caps and error fallback, and `ReDimNet2SpeakerExtractor` forward pass, ECAPA dispatch, and
    input/weight validation), `voice/tests/test_installers.py` (installer bash syntax, `plistlib` XML escaping, pinned cache pruning, `--no-ui` /
    `--cache-ram 512` flags, and automatic stale-model/cache cleanup on both platforms),
    `voice/tests/test_clock.py`'s changes to a running timer (a new length, time added and taken
    off, which timer is meant, an unnamed one started anew before the old one is cancelled, what is
    unclear or cannot be left alone),
    `voice/tests/test_rehear.py` (the second hearing's words are acted on, one hearing for a draft
    and its end, the first words kept when the second loses the wake phrase, **stop** or all of
    them, short commands and Standby chatter not heard again, written-style words still matching
    spoken commands),
    `voice/tests/test_speaker.py` (embedding scoring, centroid+max-sample blending, VAD speech
    trimming and 8 s cap, which utterances teach the voiceprint and that the learned voice only
    raises a score, short-clip/unavailable/mismatch verdicts, fast-path stop/sleep skipping
    speaker inference, and `/speaker_embed` + `/speaker_verify` HTTP endpoints), and
    `voice/tests/test_config.py` cover CUDA Kokoro/llama.cpp/VAD/STT behavior (including ordered
    3-prompt warmup and context rescue when trimming anchored history), speaker verification
    (its config built with the real library, `<speaker_verification>` concierge prompt injection,
    `user_text` tag neutralization, KV-prefix-preserving context anchoring, and dialog gating in `test_concierge.py`), and config
    validation. Run them on macOS with
    `~/.local/share/mobimux-voice/venv/bin/pytest voice/tests/`, and on Linux inside the daemon's
    container, which runs this checkout's `voice/` as `/src`:
    `docker exec -w /tmp mobimux-voice /app/venv/bin/python -m pytest -p no:cacheprovider /src/tests`.
    On a Linux install, the live check is `/health`'s `engine` (`tts_device` `"cuda"`,
    `tts_gpu_failures` 0) after a long reply is read aloud, and `docker logs mobimux-voice` free of
    `Kokoro failed` and HTTP 400 lines.
  - Frontend (`cd web && npm test`): `jarvis.test.ts` verifies banner/phase formatting (including
    `paused`, `muted`, `standby`, and `engaged` sub-phases), dynamic `<ActivationWord> / Stand by`
    button labeling (`formatWakeButtonLabel`), tap-only Mute toggle, unconditional lock/hide
    teardown, `jarvisHidePauseTarget` foreground auto-resume mode tracking across listening,
    mid-start, muted, locked, and inactive states, centered above-composer default orb placement and viewport drag clamping, route-pane
    matching, merged Settings → Jarvis summaries (both with and without `--voice-url`), pending
    `VoiceAudioTransport.start()` cancellation on early `stop()`, local Web Audio wake chimes (zero
    mic gating), subtle single "heard" pip following the wake/sleep sound toggles and only after
    `HEARD_PIP_DELAY_MS` without a reply, standby tone, and custom clip > 256 KiB rejection;
    `voicestatus.test.ts` verifies local healthy/offline, hosted healthy/offline, and unconfigured
    (no status) summaries;
    `voiceaudio.test.ts` verifies 48 kHz → 16 kHz PCM16 resampling (including smooth gain ramps),
    `VoiceClipRecorder` bounded recording, level reporting, and track/context teardown,
    `voiceprompt.test.ts` verifies exact `[Voice prompt · speaker confidence: …]` header parsing,
    near-miss/malformed rejection, and compact chat badge labels,
    `MicAutoGain` adaptive whisper (`-56 dBFS`) boost, room-noise idle hold, loud-transient
    backoff and attack-chunk `peakCap` clamping, unity `1.0×` playback hold without corrupting
    `noiseRms`, bounded `[0, 1]` post-AGC meter level, and soft clipping guard, base64 little-endian
    round-tripping, bounded playback-ahead checks, `VoiceReadPlayer` chunk queueing and
    end-of-stream completion, Android normal sound vs. call sound and desktop `getUserMedia` constraints
    (with `noiseSuppression: false`, `voiceIsolation: false`, and full-duplex `echoCancellation: true`
    preserved), telling when Jarvis may be heard
    back, normal-sound Android route default, Android
    detection for a tablet that calls itself desktop Linux, `listAudioOutputs` deduplication /
    default ordering, and `applyAudioOutput` fallback when a saved sink disappears;
    `echocancel.test.ts` verifies on simulated rooms that `EchoRemover` takes out a Bluetooth
    speaker's echo and does so sooner in the next reply, keeps the words of someone talking over
    Jarvis, tells that they do (not from echo alone, held between two tries, given up when it goes on), finds a late speaker's lag and follows it as it drifts either way, makes no claim for an
    echo it cannot take out or while nothing plays, learns a changed echo path again, starts sooner
    from the lag of last time (and recovers from a wrong one), and works at 48 kHz;
    `wakelock.test.ts` verifies unsupported reporting, bounded backoff re-acquisition on unexpected
    OS `release` events, stable-hold budget reset, focus/gesture recovery after rejection,
    in-flight sentinel release on early `release()`, and zero leftover timers or listeners;
    `jarvis.test.ts` verifies that the output starts only once the microphone is open and that
    chimes start ahead of the audio thread; `audiofocus.test.ts` verifies `/jarvis-focus.wav` looping while held,
    release by letting the clip end, acquiring again before it has, autoplay rejection safety, headless no-op behavior, and
    the opt-in `notifyJarvisAudioReleased` / `cancelJarvisReleaseNotification` lifecycle
    (per-device storage, permission/enable gating, tagged silent ServiceWorker notification +
    auto-dismiss, installing-SW `ready` await, in-flight resume cancellation, stale async cleanup
    never closing a newer notification, disabled-state zero-IPC cancel, and non-SW fallback).
  - Manual Playwright & hardware check: verify in phone portrait (390 × 844) and tablet landscape
    (1280 × 800) across dark, light, LCARS, and 8-bit themes:
    - Chat header shows the **Jarvis** mic button (hidden when `--voice-url` is absent) in place of
      the Terminal button, while **Terminal** sits in Session page → **Actions**; navigation drawer
      and home swipe-right have no Jarvis launch entries.
    - Tapping the chat header **Jarvis** button spawns the floating double-heart-beating mic orb
      centered just above the composer stack in **Standby** mode (waiting for the activation word,
      default **Computer**).
    - Dragging the orb (including touch drag via CDP `Input.dispatchTouchEvent`) moves it freely
      anywhere on screen without opening the sheet; navigating to other chats/pages keeps the orb
      visible and attached to the original session without changing attachment.
    - Tapping the chat header **Jarvis** button on a different chat while Jarvis is already active
      opens the hoverover sheet with a strong warning confirmation button (**Switch to \<name\>?**
      replacing the status banner) without switching until tapped; minimizing cancels without
      switching, and tapping the button switches to that session while restoring the status banner.
    - **Always attach Jarvis to this session on open**: flipping it in the label editor and going
      back keeps it, and another open page shows it at once. With it on for a label, opening a chat with
      that label starts Jarvis there; opening a second such chat moves him with no confirmation and
      a message naming it; opening a chat without it leaves him where he is. After **End**, he
      stays away until the chat is opened again. Muted, he moves and stays muted. A session's own
      switch set off beats its label, and set back follows the label again (`state.json` has no
      `jarvis_open` entry for it). A page loaded straight into such a chat attaches him, or shows
      him Paused with the reason. Without `--voice-url` neither switch shows, and saving a label
      keeps its value. The store's tests cover label renames, merges, deletion and session renames;
      `jarvis.test.ts` covers the decision. A microphone follows the label's name (chips, drawer,
      group heading, labels page, session page) and its sessions' names (home row, chat header), on
      every open page as soon as the switch is flipped; a session switched off for itself has none,
      and a long name is cut before it.
    - When Jarvis sends a prompt to the currently open chat session while scrolled up, the chat
      scrolls straight to the latest messages (`jarvis.prompted`).
    - Tapping the orb with a real touch tap (CDP `Input.dispatchTouchEvent` `touchStart` +
      `touchEnd`) expands the hoverover sheet and keeps it open (no ghost-click dismissal on the
      backdrop), and tapping the top-left **Minimize** button, backdrop, or pressing Escape
      collapses it; Jarvis speech never auto-expands or auto-collapses; the sheet
      shows heard/spoken text only (never duplicate agent reply text), dynamic `<ActivationWord> /
      Stand by`, **Mute / Unmute / Resume**, **Stop**, **Audio** output picker (live Android
      normal sound ↔ call sound switching without dropping the session), **Chat**, and **End** (which
      stops Jarvis and resets the orb position).
    - Settings → **Jarvis** unifies health indicator (local healthy/offline, hosted healthy/offline,
      omitted when unconfigured), shared global **Voice** selector + **Test voice**, wake/sleep
      phrases, quiet check-in, chatter cap, start profile, wake chime + custom clip, standby tone,
      opt-in audio-release automation notification toggle (permission prompt + silent notification
      on explicit Mute/End, cleared after 2 s or immediately on Unmute, never fired on hide/lock
      or End while already muted/paused), Android audio route, and browser **Read aloud** Speed +
      Test voice (still shown when `--voice-url` is omitted). Its **Connections** list every
      connection, off at first; one without alarm and timer tools is greyed out with why; a switch
      applies at once, and is back in place on reopening.
    - **History** in **Settings → Jarvis**: off at first, with no **That went wrong** in Jarvis's
      sheet. On, a conversation shows in **Open history** as sentences, agent text as plain text; a
      tap on **That went wrong** says it saved, and lists a recording that **Clear history** leaves
      and **Delete** removes. Off, the button and the notes are gone. `jarvishistory.rs`'s tests
      cover restart, bounds, expiry and file modes; `jarvisclip.test.ts` the half minute and pieces.
    - A wrong turn: save it with **That went wrong**, change the code, and run `voice/replay.sh`
      (with `MOBIMUX_VOICE_ROOT` if the service is not in the default place), which prints what
      happened then and what happens now. Clips are real speech: never copy one into the repo; add
      the words that were misheard to a test instead.
    - Music (Android, with **All on Bluetooth** and a player that resumes after an
      interruption): it plays on through **Standby** at full quality, pauses when the wake phrase is
      said over it, and resumes on returning to **Standby**, and after **Mute**, **End**, and hiding
      the tab while **Engaged**. `adb shell dumpsys audio` lists the focus requests: Chrome's is
      `GAIN_TRANSIENT_MAY_DUCK`, and is abandoned at each of those points.
    - **Audio (this device)** at the top of **Settings → Jarvis** and **Audio** in Jarvis's sheet show
      the same list and choice; one made before Jarvis starts is what the microphone opens with, and
      one made while it runs reopens it.
    - **Jarvis on this device** (Android, music on a Bluetooth speaker): the music stays there in **Standby**,
      pauses at the wake phrase, Jarvis answers from the device with no first word missing, and the
      music comes back on the Bluetooth speaker, never for a moment on the device. `adb shell dumpsys
      media.audio_flinger` lists each move. Muting or hiding the page during a move leaves no
      microphone open.
    - Talking over Jarvis (Android, **All on Bluetooth**): any sentence lowers him for as long as it
      lasts and 1.5 s more, a speaker lag late; left to talk, he never dips (`talks=0` in
      mobimux's `jarvis echo`).
    - Stop by voice (Android, **All on Bluetooth**, a Bluetooth speaker): saying **stop** or **\<wake phrase\>, stop** at a normal
      volume cuts Jarvis off with one wake chime, in the first reply too (tapping **Stop** gives none; the daemon logs `Jarvis barge-in:`, and
      mobimux `jarvis echo` with the lag, the dB removed and when the cleaned sound took over). Left to talk, Jarvis never cuts
      off or answers itself, and words said right after a reply are all heard.
    - Per-reply **Read aloud** local TTS streaming under strict CSP via `/voice-worklet.js`,
      interruption of active Jarvis speech, and immediate mic/wake-lock teardown on lock/hide/Mute.
- Install identity: `/manifest.webmanifest` is served as `application/manifest+json`, names the
  server's host name in both `name` and `short_name`, and keeps `id: /mobimux`; the unit test
  checks those fields and that the start URL and icons survive.
- Sharing in: the manifest has the share target; with the service worker in control, a form
  posted to `/share` (title, text, url, a file) opens on `#/share` with the text once and the
  file; picking an agent opens its chat with the text in the composer and the file attached.

- Chat mode for each supported agent, from transcript and from screen: long conversations, wide
  tables (Markdown and box-drawn), long code, LaTeX math (inline `$…$` and `\(...\)`, standalone
  `$$…$$` and `\[...\]` in zoom boxes, inline display equations, cancellation/accents/overline/
  equation numbering, tables/lists/blockquotes, Markdown file previews, sharing as rendered
  text/HTML including during initial chunk load, and read-aloud), diffs, images, thinking, tool
  calls that fail, a
  subagent, a question, a permission prompt, a prompt sent while the agent is working, and a prompt
  sent while offline. Unit tests (`web/src/math.test.ts`): inline and display delimiters, tables,
  blockquotes and lists, code/URL/escape exclusions, currency/shell-variable/identifier/unclosed
  non-math rejection, linear-time scanning on large repeated invalid inline/block delimiters, lazy
  placeholder emission, retry hydration of earlier connected roots after transient load failures,
  error fallback, and Temml security/DoS caps (`trust: false`, `maxExpand`, `maxSize`, exponential
  `\cancelto`/`\mathllap` AST weight guard including macro aliases, `\gdef` isolation, length cap,
  HTML escaping).
- Gestures: tables and code open at full text size with an edge fade; one-finger sideways pan inside
  them; one-finger scroll past them; pinch and pan inside them; an asymmetric pinch with one finger
  still keeps the content between the fingers under them, near the bottom of the conversation too;
  after a pinch, one-finger scrolling is native again; double tap switches to the whole width and
  back; pinch outside them and the A− / A+ buttons change the device's text size, on every page;
  an asymmetric text-size pinch on the conversation keeps the line at its midpoint in place as it
  rewraps, and one-finger scrolling is native again afterwards. At 18 and 26 px, in the light and
  8-bit themes, the agent's question card (its question and options) is at the chat's size.
- Every reply has its footer; a turn's status line on a long turn whose prompt is above the loaded
  page; typing dots while working, with the stop button beside them (none in view-only chats).
- Typing dots, by touch: the dots expand the same bubble to what the agent is doing and a second
  tap collapses them back to dots. Two opposing highlights rotate slowly around the bubble's border
  in both states and are still under `prefers-reduced-motion`. The open bubble follows a transcript
  as it grows, showing the current turn's newest non-empty thinking block, keeping that cached
  thinking on display across later steps with empty or absent thinking blocks and tool calls/interim
  messages, and falling back to tool calls or interim messages only when the current turn has no
  current or cached thinking yet (including across `prepend` chunk boundaries and long-turn resets).
  Live streaming excerpts show and stay cached if an aside clears `meta.thinking` mid-step while
  working, and matching server excerpts never downgrade full multi-line thinking; starting a new
  turn or answering a dialog clears it, and with nothing in the current turn it says so
  (`activity.test.ts`, and `monitor.rs` for the excerpt). Checked with a stand-in Claude Code and a stand-in pi. The stop button
  beside it still interrupts rather than toggling the bubble. When the connection to the mobimux
  backend drops while the bubble is shown, the border stops spinning, the stop button hides, and
  the bubble turns into a **Not connected** button that opens `#/status` (where Back returns to the
  chat), reverting to the dots or activity once the backend connection returns (`activity.test.ts`
  and Playwright phone-profile checks across dark, light, 8-bit and LCARS themes).
- Suggested prompts: long suggestions above the composer stay on one line with no width cap inside
  `.quick-prompt.suggested` chips without ellipsis truncation, scrolling sideways alongside saved
  prompts.
- Stop button, on a test server with a real Claude Code (`--model haiku`) running a 40-second
  foreground loop: five taps 120 ms apart interrupt it once ("Interrupted"), the button is dimmed
  meanwhile, and no Rewind menu opens; in vim mode's INSERT the same, and INSERT is back after; in
  NORMAL mode (as with vim mode off) one Esc. Unit test: Claude Code's footer with and without
  `-- INSERT --`.
- Stop button in pi with pi-vim-editor, on a test server with a real pi (its cheapest model)
  running a 40-second `sleep`: in INSERT (the mode after sending a prompt) one tap interrupts it
  ("Interrupted") and INSERT is back after; in NORMAL one Esc. Without a model: an idle pi with
  only that extension (`--no-extensions -e`) on a private socket, 40 columns wide, shows ` INSERT `
  in its bottom border, ` NORMAL ` after `send-keys Escape`, and ` INSERT ` again after `i`. Unit
  tests: pi's borders with each label (the working status, `↑ 3 more`, the mode), and pi's footer,
  input and insert mode read through them.
- Receipt ownership, with a real file-backed pi and a test extension that opens and disposes an
  auxiliary in-memory SDK session without sending a model prompt: the two extension instances share
  one PID, and the file-backed instance writes its receipt. Disposing the in-memory session emits a
  `quit` shutdown with no session file, leaves that receipt byte-for-byte unchanged, and mobimux
  continues showing the running pi's transcript. Quitting the owning file-backed pi then removes
  the receipt.
- A Claude Code idle with a background task (its session file says `shell`) shows idle, not
  working. Unit test: each `status` value's state.
- Background tasks, on a test server with a real Claude Code (`--model haiku`) asked to start a
  background loop and a Monitor: both show under the agent with counting times and the watch's
  latest event and count; the chat shows both on their tool calls; stopping the shell from the
  home page (after the confirmation) ends it within 2 s and it folds under "ended background
  tasks" as stopped; the same for the watch; the agent shows idle meanwhile. Against the user's
  own 12 MB transcript: every task, with how it ended, read in about 20 ms; the running watch's
  process found by its command. Unit tests (`claude/tasks.rs`): a shell and a watch start,
  report and end; a call run in the foreground is no task; expired, stopped and timed-out
  watches; reading goes on from where it stopped and waits for whole lines; the process match.
  `boxcopy.test.ts` verifies fenced code/diff trailing-newline trimming, raw tool-output newline
  preservation, table TSV + HTML extraction, and display-math LaTeX source copying; Playwright
  phone-profile checks verify inline **Copy** on a long single-line code block copies cleanly with
  checkmark feedback, full-screen **Copy** and **Wrap** toggle work without overflow, **Select all**
  inside full screen selects only the box's text without including the chat transcript behind it,
  and locking over an open fullscreen view makes the fullscreen layer inert and blocks Ctrl/Cmd+A.
- Share a reply, a turn up to a reply, and a whole conversation; copy from the mobimux sheet. A
  reply or turn is shared as rendered, not Markdown source: no `**`, backticks, code fences or
  zoom buttons in the text, and pasted into a rich-text target it keeps headings, lists, code and
  tables; a long one is an HTML file. On a desktop browser without Web Share the button copies
  both HTML and plain text. The whole conversation is still Markdown.
- The chevron appears when scrolled up and goes back to the latest message.
- A failed request (a made-up rate-limit entry appended to a stand-in pi's session file): a red box
  with the readable reason in chat, in dark and light themes; "Error: …" on the home page; the turn
  says it stopped by an error.
- The session page's Quick controls: text size (A+ grows the chat's text and every other page's).
  The What to show popup follows the
  defaults (thinking and footer shown, tool calls and notes hidden; with notes off, a pi
  extension's note is not in the chat and Find does not match it). Turning tool calls on there
  shows them at once, marks that switch "≠ default", and says the session has its own settings,
  with no reset button; after a reload it is still so, and another session's chat still hides them.
  Changing the defaults in Settings leaves that session as it was; Settings lists it, newest
  first, with what it shows, and its Reset has it follow the defaults again. Renamed from
  its menu, the session keeps its own. A subagent's chat follows its session's. A session's own
  notifications mark each switch that differs from the default the same way. Unit test: a pi `custom_message` shown is a note
  under its `customType`; one not shown is left out. Find, first of the actions, closes the page and
  opens the bar; View file… opens the path sheet and a file; find with several matches, moving
  between them, and none. ⚙ is the header's one way to the page. Clear from the session page on a
  stand-in (Clear asks first, and Cancel types nothing); renaming from the title changes the chat's
  title and the tree's.
- Session page, on the stand-in pi (which records real times): a swipe left on the chat opens it,
  and ⚙ does too. Project folder, Quick controls (text size) and Actions stay
  inline and first, with no Stats card. The popup rows then appear in order: Asides, What to show,
  Notifications, Follow-ups, Idle re-prompting, Labels & instructions. Their one-line summaries
  update with the session: aside count/unread badge, What to show and Notifications ≠ default
  marks, follow-up choices, idle on/off, and label/instruction counts. Each › opens its own sheet
  and Back returns to the session page; closing the long-press New aside mode menu returns to
  Asides first, not directly to chat. Opening and closing a nested Follow-ups editor also leaves
  its parent sheet and Session page open. A shell still has only its existing single compact sheet.
  Project folder is the same value as Follow-ups and the chat
  title's session sheet, with the shared explanation; clearing it switches off the session's
  reviewers and actions. Every action has an icon, left-aligned with its name, Find first, Terminal
  second (for live tmux agents), and Reload harness just before Clear session, and neither Pin nor
  Compact is among them; Reload harness asks first,
  then queues `/reload` (a dashed queued bubble while the stand-in works, typed once it stops).
  Asides starts with none, and its popup's **+ New** opens a new aside about the latest reply;
  Labels & instructions shows the label with its instructions, Edit label opens the editor, and
  its button fills the message box; Share the conversation is there, and the chat's header has no
  share button and shows the Jarvis mic button (when a voice service is configured); a swipe right,
  or the back gesture, returns to the chat.
- Context and tokens (412 × 915), after two turns with growing context and costs are appended to
  the stand-in pi garden's conversation: "101k of 1M tokens" and "Room for about 39 more turns like
  the last"; Latest turn "1m 20s", 2 requests, context "+23k" over "78k → 101k", sent "192k" over
  "88.5% from the cache, 11.5% into it", cost "$0.46"; Whole session 3 turns, working "6m 40s"
  over "about 2m 13s a turn", requests and cost a turn, the model over its provider; no turn under
  way. On the working api-docs: This turn, so far ("2m 0s", context "101k" over "none measured
  before it") and The turn before "None finished yet.". What these mean opens on a tap. Unit tests:
  `Turns` in `events.rs` counts turns and their time, not the time between, a record that shows
  nothing does not stretch a turn, a prompt with no time is timed from the next record that has
  one, and requests, tokens, context from and to and cost split by turn; both transcripts check
  their turns (one request per reply however many records, Claude Code's cost none) and count
  compactions (pi's once when its file is read again); `utc_millis` reads transcript times; the tmux
  parser test covers `session_created`.
- Flashes, on a test server: nothing flashes on opening the stand-in pi's chat or while it works;
  when it finishes, its latest bubble flashes once, fading out over 1 s; the stand-in Claude's
  question, there on opening, does not flash; answered, and asked again 4 s later, it flashes so
  and can be answered again.
- Terminal footer, on a test server with a stand-in pi that draws pi's input box and footer: the
  chat shows the footer's two lines in one line, and both once tapped; a prompt still reaches the
  agent; the ⚙ switch hides it, still hidden after a reload; a stand-in Claude Code with no input
  box shows none. Unit test: Claude Code's and pi's footers read from their screens, the status
  above the box left out, none without a box.
- Context and tokens, on a test server with a stand-in pi whose replies record usage: the meter
  shows the latest reply's share of the window from pi's catalog, and changes when a prompt's reply
  arrives; its sheet shows the same share and the totals and cost summed from the session file;
  Close returns to the chat; a stand-in Claude Code read from its screen has no meter. With the
  sheet left open, a model change updates the Model row before the new model replies, and a reply
  appended to the session updates the share, turn and totals in place; **What these mean** stays
  open.   **Compact** at the top right, beside **Context and tokens**, closes the sheet and sends
  `/compact` to the agent; directly under **Compact**, a button shows the current model and opens
  the running session's model picker (no Default), sending `/model <provider/model>` on **Set** and
  updating the button while the sheet stays open. Neither button is offered for a subagent or an
  agent outside tmux. Unit tests: Claude Code's repeated records of a reply count once, a subagent's reply in the
  same file counts but does not size the context, a compaction's `postTokens` sizes it, and context
  windows by model name; pi's totals count every branch once while the context follows the shown
  branch and is unknown after a compaction; pi's model changes apply before the next reply and a
  branch takes its model and context from their own latest records.
- Claude Code's transcript tree (unit tests): the same prompt twice shows twice; an edited prompt
  replaces the branch it left (and a new root starts over), bumping `epoch`; calls made together
  show with all their results, without a bump; prompts sent while it works and task notices from
  `queued_command` records; a compaction keeps what came before. On the user's real transcripts
  (a scratch test, not committed): reading record by record ends where a full rebuild from the
  newest record does, in every file, and against the reader that matched by text, every
  difference was checked: repeated prompts now show, abandoned versions of edited prompts and
  Claude Code's own text ("Tool loaded.", skill bodies) no longer do, and mid-turn prompts show as
  typed rather than wrapped in "The user sent a new message while you were working".

## Talking to the agent

- A draft survives leaving the chat and reloading, and clears on sending. Long composer text on a
  phone profile: typing 20 lines keeps the last line visible, a programmatic value update (as
  speech makes) shows the end, scrolling the box up leaves it there, and typing in the middle keeps
  the caret in view without jumping to the bottom.
- Saved prompts, on a test server: a fresh list is the defaults in order, beginning `continue`,
  `yes`, `no`, `run the tests`, and with `/compact` before `/model`; a list saved before a new
  default was added gains it after a restart; the user's own prompts come first, kept once however many times they are saved;
  defaults have no ✕, each default has its own on/off switch (on at first), and switching one off
  removes it from the merged list on this device and after a restart until it is switched on;
  adding a 13th of the user's own is refused while the defaults are not counted. Unit test: own
  prompts and defaults
  merge in order, an empty saved list reads as the defaults, and the custom limit still applies.
- A new Claude Code (a stand-in named `claude` whose `~/.claude/sessions/<pid>.json` names a
  session with no file yet): listed; its chat is an empty conversation from the transcript with
  "No messages yet", not its screen; a trust prompt on its screen shows in the question box; once
  its first prompt and reply are written to the file, the chat shows them and the note goes. The
  stand-in Claude with no records still shows its screen. Unit test: `transcript_path` gives the
  folder project's path before the file exists, and finds it under another key once it does.
- Staying at the bottom (a conversation ending in a short reply after long ones): open, to the
  home page by back and by its address, and open again, at the bottom each time; then the area
  above the composer grows 70 px and the last bubble 300 px, and the view is still at the bottom
  (without `sizes`, 30 and 330 px short); scrolled up, a bubble growing leaves the view where it
  is; a held long reply stays 8 px from the top as the composer area and the bubble before it
  grow.
- Reopening a chat (a long stand-in transcript): scroll back, go home, reopen with no new events
  and the same turn and offset are back, including a position in an older page that has to be
  loaded again; append new transcript events while away and reopening goes to the latest; leave
  at the latest and reopen with none and it stays there.
- Long replies (appended to stand-in conversation files at 412 × 860): idle, a 30-paragraph reply
  lands with its start at the top; a short reply after it goes to the bottom; the next long one is
  held too, and opening the chat lands at it; a short last reply leaves the bottom; while the
  stand-in works, a long reply follows the bottom with the dots in view, and when its receipt says
  idle the dots go and the view moves to the reply's start.
- Bubble times, with a stand-in transcript whose records carry known timestamps: each user,
  answer and assistant bubble shows `YYYY Mon D, HH:MM` above the bubble, at its top left, in the
  reader's local time; tool calls, results, thinking, status and error lines show none. The time's computed font
  size equals `.turn-foot`'s, A−/A+ and the conversation's pinch change it with the rest of the
  chat, and a queued or just-sent prompt shows its queued/sent time. Unit tests: `stamp` sets the
  time on bubble events only.
- Sending to a working stand-in pi (which never records typed prompts): the bubble shows at once, at
  0.6 opacity, "Sending…"; once confirmed it is opaque, without buttons, while the stand-in works
  and after a reload; when the prompt is appended to the stand-in's conversation file, it shows
  once, as part of the conversation. With a stand-in pi that records each typed line: a prompt sent,
  the chat left at once, and two prompts typed at the terminal; reopened, the prompt is in the
  conversation and nothing is left below it (before the fix it stayed below as delivered). Sent and
  the page reloaded 80 ms later (the confirmation lost, answered on reconnect): shown once, nothing
  left below.
- Sending `/clear` or `/new` to a stand-in clears the delivered bubble as soon as the agent
  switches to the new conversation, including when another prompt is sent right away and the agent
  is working.
- Sending an unrecorded command such as `/compact` or `/model` clears the delivered bubble
  automatically after 15 seconds while the agent sits idle without further updates, or at once as
  soon as a later prompt from the same browser appears in the conversation.
- `delivered.test.ts` covers delivered-prompt matching, FIFO superseding across retried sequence
  numbers, conversation switches, conversation resets and shrinks, and idle-expiry timing and
  clock-skew bounds. Rust unit tests cover `ConversationRef::id()` and `chat.meta`'s `conversation`
  field across conversation switches.
- A prompt typed while a stand-in Claude Code asks a question, which it records as the question's
  answer (as Claude Code does with a typed answer): shown below until then, then shown as the
  user's answer, with nothing left below within seconds (before the fix it stayed below until the
  agent had been idle 15 s).
- Reconnect with a chat open and navigate to another session while the handshake is in flight: the
  new session's title and conversation load, not the old view's; the old view's meta, reset and
  screen messages carry its pane/sub and are ignored, so the page is not blank. On macOS, an agent
  whose process cwd is under Downloads does not make mobimux ask for Downloads access or block the
  scan: tmux supplies the pane path, and the agent's receipt supplies its transcript.
- Sending on a bad network (the test holds or drops WebSocket messages): the bubble shows at once;
  Edit while the prompt is held takes it back and it is not typed when it arrives; Edit after it
  was typed says so; a lost prompt shows "Not sent" with Retry after 15 seconds, and Retry types it
  once; with only the confirmation lost, Retry does not type it again.
- Completing names (made-up folders in a stand-in's working folder): a path in the middle of a
  sentence lists matches; a folder tap keeps the keyboard up and lists its contents; a file tap adds
  a space and closes the list; two letters list nothing, three do; Tab, Escape, other capitals; a
  web address lists nothing; the draft survives a reload. A typed answer to a stand-in's question
  with "Type something." completes a file of its folder in the home page row, and a tap stays on
  the home page; a new aside's question completes `~/projects/ga`; in Send a prompt… to two
  agents, `/comp` and `read proj` list nothing, `read ~/pro` lists `~/projects/` and a tap lists
  inside it, and an absolute path completes. In a label's instructions, `~/…` and an absolute path
  complete the same way, while a command-like `/comp` lists nothing.
- Attach two files from the picker and paste a screenshot; they stay in IndexedDB with the draft
  after leaving the chat, with no upload before sending, and arrive in one prompt on a stand-in,
  saved privately. An EXIF-bearing JPEG, PNG and WebP is decoded and re-encoded before IndexedDB,
  with orientation baked in and no EXIF/GPS/XMP/IPTC/MakerNotes bytes left; an animated GIF keeps
  every frame. PWA Share follows the same addFiles path. An undecodable HEIC/HEIF/DNG/TIFF/RAW/AVIF
  image warns that location data may remain: Cancel drops it and only Attach without stripping keeps
  it. A draft saved without a stripped mark is processed before upload too. `imagemeta.test.ts`
  covers MIME/extension recognition and animated GIF detection. The sent prompt shows its files; a
  long press puts it back in the composer with
  them. Sending uploads them; removing a draft file deletes its IndexedDB record. An upload from
  another origin, or with none, is refused.
- Prompts and quick actions, on a test server with a stand-in Claude Code that shows a permission
  prompt: the home page's Needs you group shows its question and three choices, and a tap answers it
  (the stand-in sees 1) and disables the buttons; the card's ✕ closes it (the stand-in sees Escape),
  at once and for good when the stand-in ignores Esc: in the chat, on the home page and on a second
  page. The session then says needs you if its receipt says `waiting`, idle if it says `idle`, and
  another question shows; the ✕ of a stopped server's page brings the card back after 5 s. A stale
  card's ✕ sends nothing; `/answer` refuses a stale prompt (409) and a
  locked browser (401); the service worker's notification for it has Yes and No buttons, and its No
  answers (the stand-in sees 3).
- A permission prompt with a live countdown, covered by countdown unit and real-tmux answer tests in
  `claude/dialog.rs` (including rejection of lookalike commands and non-time payloads), `views.rs`
  (`chat.dialog` question-only delta), and `voice.rs` (`same_checkbox_dialog` across countdown
  ticks), and by a stand-in Claude Code whose countdown ticks every second: chat and home-page cards
  update the countdown text in place without flashing or resetting, unsubmitted typed text on the
  home page survives, and tapping Yes after ticks succeeds. A failed answer re-enables the choices,
  while offline taps say so and leave them enabled.
- Answers, on a test server with a stand-in Claude Code (receipt and transcript written by hand)
  whose conversation asked two questions and got answers, one with a note: one answer bubble on
  the user's side after the agent's text and before its reply, each question small over its
  answer, the note in italics, all in one turn. Unit tests: the plugin gives the answers in the
  questions' order, with notes, after the call's result, and nothing for a declined form; the
  export quotes each question.
- Panels, on a test server watching a private tmux server with a real Claude Code and a real pi
  (no prompt sent: only their own commands and keys, typed with `tmux send-keys`): idle, no card;
  Claude Code's `/usage` shows the card after 1.5 s (not before) with the panel and not the
  banner above it; Esc closes it on the agent's screen, the card goes and the footer is back;
  `ctrl+o` shows the card; `/model` is a question with buttons and no card, its question without
  `▔`. pi with text typed in its box: no card; `/settings` shows the picker, not the footer; Esc
  closes it; `/tree` shows its title over its list. No page errors.
  `/usage`, wider than the phone, shows its text up to the box's right edge with a 3 px accent bar
  there and no fade over it (before, a 28 px fade hid the characters at both edges). Afterwards, remove the
  conversation files the test's Claude Code wrote. Unit tests: Claude Code's panels (under its
  `▔` line, with rules above not counting, the detailed transcript, a blank screen) and pi's
  pickers (each kind of key line, a counter, a picker in parts) against its input box, also
  holding a prompt about keys.
- A centred panel, on a phone profile with the 8-bit theme: a stand-in `claude` with a session file
  and transcript, on a 177-column pane, draws a boxed letter 64 columns in under a `▔` line: the
  card shows the letter's text in its box without panning, readable in every theme, also full
  screen. With Claude Code's `theme` set to `light` the box is white with the letter's own colours
  (a red frame, grey hints) in every mobimux theme, also full screen, and Copy gives plain text;
  with `dark` it has the mobimux theme's colours.
- Printouts in the user's case, on a test server watching a private tmux server: a copy of a long
  pi conversation, its window shrunk from 177 to 41 columns (pi then redraws and clears tmux's
  history), `/session` sent from the chat twice: two cards, each the screen above the input box
  (before, the second was taken for "nothing printed", as its screen was as before).
- Printouts, on a test server watching a private tmux server with a real pi and a real Claude
  Code, each on a made-up two-message conversation (no prompt to a model; the Claude Code files are
  removed afterwards): pi's `/session` sent from the chat shows a card with "Session Info" and its
  totals, no input box or footer, and nothing left below as sent; sent again, printing the same, a
second card; `/settings` is a panel and adds
  no card; after a reload the cards are still there. On a 420 px tall screen, ↑ twice from the
  bottom lands the first card (not the prompt above it), and from inside it • shows and lands its
  top. Claude Code's `/session` ("Unknown command",
  which it saves) and `/context` show in the conversation with no card. pi's `/new` sent from
  the chat, after a `/session` card: the chat shows the new, empty conversation, with neither the
  `/session` card nor a `/new` one; the server's log says "another conversation is open". Unit
  test: a printout shows only with its conversation. Unit tests: what was
  printed since (a changed last line, the same printout twice, lines scrolled out of reach,
  nothing new, redrawn, nothing before), what
  is above the input box, and whether a conversation file kept anything past a length (nothing, a
  line being written, a message).
- Question forms, on a test server with a real Claude Code on the cheapest model (`--model haiku`, a
  few cents) in a private tmux socket, asked to call AskUserQuestion: with two and three questions,
  a long question (70 words) on a 50-column window, a checkbox question, and one question alone. The
  card shows the whole question, each option's description, the titles with ticks as answered; a
  digit's option advances, **‹ Back** returns with the earlier answer ticked, **Type something**
  sends typed text (and replaces text given before), checkboxes turn on and off (also with the
  cursor left in the text box), **Next ›** moves on, and the review's **Submit answers** ends with
  the answers Claude Code records (`toolUseResult.answers`). No notification buttons for a form. The
  plugin's tests hold the screens as drawn, in both drawings its README lists. A numbered list
  (`1. …`, `2. …`) answered at the terminal, while typed and once sent, in a named session too,
  leaves no card and no **Needs you**, and the footer still shows. The screens alone cost nothing
  to see: point Claude Code (`ANTHROPIC_BASE_URL`, a scratch `CLAUDE_CONFIG_DIR`, a made-up key) at
  a local stand-in for its API that streams an AskUserQuestion or Bash tool call. Saved prompts show as chips, a tap fills the composer
  without sending, and they hide while typing; removing and adding one in
  Settings changes the chips. Read aloud speaks a reply with its table named and stops on a second
  tap. With a stand-in speech engine (an init script): one that drops what is queued within 100 ms
  of a cancel still reads a reply read again straight after stopping; one that never starts is tried
  twice, then "did not start" is shown; one that refuses says to tap the page, and the button is
  back to Read aloud. On a chat, a swipe left stays, a short swipe right springs back, one from the
  screen's edge stays, one on a wide table stays, and a full one goes to the home page. `mobimux
  enroll --url` prints a QR code; its link opens a fresh browser's lock screen with the code filled
  in and the address cleaned, and Create passkey gets it in; the link in a browser already in says
  so.
- Queue, on a test server with a stand-in pi that reports working and idle as the extension does,
  takes a while on "slow" and fails on "fail", using touch holds: holding ➤ while idle offers Send
  now and Add to saved prompts; adding puts in the chip and keeps the text, and adding it again says
  it is there already; the empty composer has no placeholder text, and while working its hint says
  "Hold ➤ to queue" and it offers the three choices; queueing clears the composer and shows the
  bubble; Edit takes one back into the composer and Remove drops one, neither ever
  sent; the queued prompt is not sent while the agent works and is sent after the turn; a turn that
  fails holds the queue with its error, nothing is sent while held, and Resume sends it; Send now on
  a queued prompt sends at once. Unit tests: a pause between tool calls sends nothing, one prompt
  per finished turn, a prompt that sets no work going lets the next go after 15 s, a failed turn
  holds until resumed with one note, another agent in the pane holds for good, a closed pane drops
  its queue with a note; read back from `queues.json`, a queue keeps its prompts and numbering and
  goes on unheld for the same agent, a head being sent at the restart counts as sent (handed to
  the submit check once) and the next waits out the 15 s, and another agent there holds it. Live:
  two prompts queued for a working stand-in are in `queues.json`, and after the test server
  restarts the chat shows both, not held.
- Suggested prompts, on a test server with a stand-in pi RPC script: Settings → Suggested prompts
  shows the switch on with its warning and the Number of suggestions (1–10, default 3) input; the
  idle agent's chat shows the requested number of suggestions first in the row, saved ones left out;
  the second turn reuses the same warm `pi --mode rpc` PID via `new_session` + `set_model` +
  `set_thinking_level`; a tap fills the composer, hides the chips and sends nothing; emptying the
  composer brings them back; reopening the chat runs nothing; changing the count persists and
  fetches the new number of suggestions; switched off, no chips and the saved prompts stay.
  Unit tests: every registered plugin provides a structured `headless_command` and `aside_session`;
  `pi list` package folders and `--list-models` providers read; warm RPC worker reuse across turns
  (`new_session` + `set_model` + `set_thinking_level` on the same PID), small-model 404 fallback +
  caching, non-JSON stdout noise immunity, dialog auto-cancel, and shutdown cleanup; suggestion
  count validation and persistence (1–10, default 3); suggestions read from an answer up to the
  configured count (list marks, quotes, repeats, saved prompts); the last turn counts only when it
  ended in a reply.
- Restart mobimux mid-turn and drop the network mid-turn: nothing lost, nothing sent twice, agents
  unaffected.

## Asides

- Asides (with stand-in JSONL and headless agents, to avoid cost): a tap opens the latest aside,
  or New Aside with This turn only selected. Long-press the reply icon and Session Asides + New to
  choose all three modes; the composer selector changes mode before sending. Turn-only starts an
  ephemeral read-only subprocess with the parent's provider/model and no resume/fork argument, and
  no tmux session. Its first prompt contains the whole prompt and every assistant reply in that
  turn with no truncation, plus compact tool calls/results and the question, delivered over stdin
  JSONL (never argv). Summarize shows Summarizing the conversation…, records a small-model
  full-conversation summary (goal, decisions, files, current state), then shows Starting the
  aside… and starts the same fresh read-only aside; a summary failure creates none. Full
  conversation copy forks from the parent transcript into a private scratch folder (deleted on
  close) or uses `--no-session-persistence`. All three attach to the same parent transcript, reply
  event and question, so chips/unread/ending work identically. Unit tests in
  `src/agents/pi/aside.rs`, `src/agents/claude/aside.rs`, and `src/connectors/aside.rs` cover
  command flags, streaming thinking deltas, O(1) incremental appends, prompt/steer/interrupt/model
  encoding, auto-cancel/deny of unexpected dialogs, unread seen-marking, subprocess shutdown, and
  scratch cleanup; `actions.rs` tests complete-turn and tool-summary seeds.
- With a turn long enough to make the question over 1,000 characters, the stand-in still starts:
  no prompt text appears in argv, and everything arrives on stdin JSONL. Reopen an aside from the
  reply, get an unread reply while away, and send its answer to the main composer. Ending the main
  session ends its aside; ending the aside leaves the main session running and deletes its scratch
  folder. On the home page, swiping an aside's row left shows End, then Confirm removes only that
  aside; a long press offers Open aside and Delete aside. An aside's end button is a red ✕.

## Boards

- `boards/` tests cover the words, ends of the steps, updates that keep the step, ticks and toggles,
  what an agent can mark, point at and rearrange, refused content, an old page or another agent,
  saving, the length of what agents are told, and which screen is in use. `voice/tests/test_board.py` covers whole-utterance
  matching, Standby staying Standby, the wake phrase with a board word, Jarvis's own words, and the
  control words no board can take.
- On a test server, with a stand-in agent that runs `mobimux mcp` as its child, and a phone (412×860,
  dark) and a tablet (1280×800, light) both on its chat:
  - Before a board, `board_read` gives the phone's room; `board_show` with a canvas answers with its
    drawn size there, names what was removed, and lists under `to_fix` tiny, faint and cut-off text
    and small or nameless buttons; a sound canvas, in light and dark, lists none.
  - A canvas's **Next**, toggles and values, and two quick taps on a steps view's **Next** (two steps),
    hold after the server answers and show on both; HTML in a list item shows as typed.
  - A `data-ask` button shows its text for two seconds, then types it after **From the board:**;
    **Cancel** stops it. With a permission question on the agent's screen, nothing is typed. A prompt from the phone makes it the
    screen in use, the next from the tablet moves that there; turning the tablet changes its size;
    closing it leaves it named as off.
  - Put aside on the phone, `set` and `mark` leave it aside; `focus` brings it back, scrolls and flashes.
  - A hostile canvas (scripts, handlers, links, a frame, a popover, a form, an image map, outside images,
    `url()` of `/file` in a style, an attribute, a variable and with escapes, `:host` with
    `!important`, a huge `position: fixed` box): nothing runs, no address is fetched, and the
    board's own buttons and the composer are still on top.
  - A reload shows the same step; **✕** closes it on both and the agent's next update is refused;
    the header's board button, there only then, opens it on both at the same step.
- Look at it on both, in `split` and `single`, and with little height, as with the keyboard open: a
  step's text is not covered by the buttons.
- With a real agent (this costs money, so only when the prompts changed): asked for a recipe, a trip
  or a comparison with no mention of a board, it puts up a canvas of its own design unasked; told
  "done with that", it moves the board without being asked to; prompted from the other device, it
  redesigns for it.
- On the real tablet, with music playing in Standby: **next**, **back**, **ingredients**, **step two**, and
  **\<wake phrase\>, next**; talk in the room does not move it, and a step that contains the wake
  phrase does not wake Jarvis.

## Files

- Files, on a test server with made-up files: `/file` gives an image without an extension as
  `image/png`, a `.ts` file as text, Markdown and PDF by kind, `/etc/hostname` by absolute path, 404
  for a missing file, a folder and `/dev/null`, 206 for a range and 416 past the end, `attachment`
  with `download`, the `sandbox` policy, and 401 to a locked browser; an HTML file opened directly
  runs none of its script. In a reply: links for the real files only (not "and/or", "e.g.", a
  version, a web address or a missing file), a thumbnail for an image, the Markdown image loaded,
  a chip for a file named in a code block; the image, Markdown, text (at the chat's text size) and
  a 3 MB log (with its note) open full screen and close with back; a PDF opens in a new tab; a
  long press offers the file actions; a tool call shows its file; View file… completes, opens,
  and says when a file is missing. In a text file opened from View file…, ⋯ shows the file actions
  over the viewer; Copy path closes the menu and leaves the viewer open; back with the menu open
  closes only the menu, and back again the viewer. A small `.rs` file opens with syntax colors
  (`hljs` spans); **Syntax colors: on** turns them off and the choice survives closing and
  reopening the file, then **Syntax colors: off** restores them. A `.patch` over 256 KiB starts
  plain with **Syntax colors: off**, and turning it on colors additions and deletions. Unit tests
  map extensions/basenames to languages and cover the size default and per-file override.
- Page previews, on a test server with a made-up site (an HTML page with a local script, a style
  sheet, a `data.json` it fetches and an `assets/` folder with a script): `/render` answers 401
  to a locked browser; a non-HTML path is refused; with Chrome or Chromium (`MOBIMUX_CHROME` can
  name it), Open hands the HTML file to the browser as it is (no scripts), and Preview in the
  file's menu or beside Open in View file… shows a picture of the page at the phone's size, its
  scripts having run and root-relative assets loaded, with pinch and pan as for an image, and no
  `mobimux-render-*` folder or PNG left in the temp folder after the response. The page's
  folder is the site root; a path through `..` and a link out of the folder are 404 from the
  loopback server, which stops when the render ends. Without Chrome, the viewer says so. The
  ignored test `cargo test renders_a_page -- --ignored` renders a page and checks its PNG and the
  temp folder. A page's scripts cannot reach mobimux's page or keys, and its requests come from
  the server, not the phone.

## Terminal

- Header at 412 px wide (a stand-in Claude Code's chat): back is 60×48 from the screen's edge, the
  session's name starts 6 px after it, a tap at 56 px (past the old 40 px button) is back, and
  back goes home. No page errors.
- Terminal key bar at 412 px wide (the stand-in release session in terminal mode): all ten keys
  on screen, each at least 34 px wide, ⏎ and ⌨ drawn large; ⏎ presses. Before, ⏎ and ⌨ were past
  the right edge.
- Terminal colours: with `"theme": "light"` in the `settings.json` of a stand-in `claude`'s
  `CLAUDE_CONFIG_DIR`, its terminal is white with dark text; with `dark` or none it is dark. On
  both, greys such as `38;5;240` and `38;5;236`, black (`38;5;16`) and white are readable.
- Terminal input, on a phone profile: the helper textarea has `autocomplete=off`,
  `writingsuggestions=false` and Grammarly's flags off, and an `insertReplacementText` `beforeinput`
  is refused, so a keyboard's suggestion cannot change the line xterm diffs into typed input.
- Terminal recent input, on a test shell: the row above the key bar starts with a hint; a command
  typed and Enter appears in it and in `localStorage` `mobimux.termHistory`; typing a prefix
  filters it; a tap replaces the current line with the command and does not press Enter, and the
  row keeps every suggestion until the next manual key filters it again; the list
  holds at most 10, newest first, without repeats, and survives a reload. Input to another
  program is not recorded, and hidden input such as a shell `read -s` is not recorded either, even
  when it equals a word the command prints (`done`); old scrollback matching the text does not
  count. An agent terminal has no row. The row keeps its height and its suggestions while an
  ordinary command and a full-screen `less` run.
- Terminal mode: opens fitted; resizing with rotation; pinch; scrollback by dragging; key bar.
- Cursor in a window larger than the screen: resized from outside to 100×40, 40 typed characters
  keep the cursor inside the box and bring it back after it leaves; typing does not reset a pinch's
  scale. Fitting back to the phone leaves the cursor visible.
- Cursor with a long coloured shell prompt: at 31 columns a 74-character prompt with ANSI colour
  markers wraps three times and bash/readline itself puts the cursor at column 21 while the visible
  text ends at 15; typed characters appear there too. At 37 columns (two lines), or with
  `PROMPT_DIRTRIM=1`, the cursor is at the text's end. In mobimux's shell terminal, at a 20 px font
  (33 columns on the phone), the page notices the cursor past the text, widens the tty (43 columns
  in the test) until the cursor is on the text, shows the wider tty at the cursor, and typing
  appears there. Pinching that wider tty still changes the text size (20 to 40 px in the test)
  while its column count stays put. A 150-character prompt stays correct too, whether or not it needs
  widening. Applying **Terminal size** by hand leaves that size alone. In tmux copy mode the
  page does not widen the tty for the cursor, since the cursor is tmux's there.
- Sizing, on the test's own tmux servers: a shell started from mobimux opens fitted to a 412 px
  phone (44×41, fewer columns than tmux's 80, `window-size` manual) with the screen inside the box;
  pinching in makes the text 9 px, remembered, and fits 74×74; leaving the page unsets
  `window-size`, and a terminal attached at 120×35 then gets 120×34; opened again it fits 74×74 at
  the remembered size, and on leaving the attached terminal's size is back. The shell's ⚙ shows
  the same live size after a pinch; editing X or Y and Apply sets the window to those columns and
  rows (clamped to 20–500 × 5–300), and the fields follow the next fit once they are no longer
  being edited. The sheet shows the Default X/Y for this screen at the default text size; Reset
  restores that text size and its X/Y. The ⚙ is absent from an agent's terminal.
- Shell labels, through the UI: the shell ⚙'s Labels card lists the session's labels and Pick
  labels opens the same picker as an agent's; a label added there appears on the home row and in
  the label editor, and its instructions are not injected into the shell.
- Stuck and loop detection, unit: three identical tool-call/result cycles are a loop, and a
  changed result is not; a two-action cycle is found; a working transcript is stuck only after
  10 minutes without progress, which restarts the wait; a loop alerts after 30 s, and a dismissed
  alert stays away until the condition changes. On a test server, a transcript that repeats one
  tool cycle shows **loop** on its row and in its chat, Fix sends the corrective prompt, Dismiss
  hides it, Auto sends without asking, and Off shows no Fix.
- Shell actions, on a test tmux server: Clear empties the visible screen and the pane's history,
  and the browser's own scrollback, and leaves a background `sleep` running; a shell running
  `cat` sees no `^L`. There is no confirmation. Reset runs `reset` at the shell's prompt, with no
  confirmation, and is disabled while a foreground `sleep` runs; the server also refuses a reset
  sent while busy. A shell with a background job still allows Reset. Unit test (Linux and
  macOS): a pane running a shell is at its prompt only when the shell's process group is the
  terminal's foreground group, waiting for tmux to exec the shell and for `sleep` to take over.
- Fitting any terminal, on the test's own tmux servers: a shell mobimux did not start (100×40)
  opens fitted to a 412 px phone (44×41, `window-size` manual, marked `- -`); pinched apart, the
  text is 30 px (not a picture zoom) and the window 22×21; leaving gives it back (no mark, no own
  `window-size`). A window split in two with its own `window-size largest` and a terminal attached
  at 120×35 (120×34): opened, the viewed pane is zoomed and fitted, marked `zoomed largest`;
  leaving unzooms it, sets `largest` again, and the attached terminal's 120×34 is back. Opened again
  at the size it was left at, it is still marked (held while viewed). mobimux killed (SIGKILL)
  while showing it and started again with no page on it: the window is given back. No page
  errors. ⤡ Fit stays hidden
  while the window is fitted (also just after opening); resized from outside (`tmux
  resize-window`, as another device would), it shows, and a tap fits the window back and hides it.

## Agents outside tmux

- Agents outside tmux, on a test server with a stand-in pi started in its own session outside
  tmux: after 30 s the home page shows a collapsed section of one; opened, its row has its
  folder, state, "view only" and its last answer, and it is not in Needs you; its chat shows the
  conversation and the "View only" note, with no message box, terminal link, saved prompts or
  reply asides, and a menu of Find and Open a file only; a prompt, keys and a queued prompt sent
  straight over the socket are refused; its terminal page goes back home. Unit test: finding
  ancestors (in tmux, outside it, an unknown process).

## Settings, status and updates

- Settings: Search settings, Theme, Text size and Notifications stay inline. Chat & prompts holds
  What chats show, Jarvis, Saved prompts and Suggested prompts; Automation holds Stuck &
  loop detection, Follow-ups and Idle re-prompting; System & security holds Session recovery,
  Passkey lock and About. Every row has a current one-line summary and ›, opens its own sheet, and
  returns to Settings on Back. Each theme (System, Dark, Light, High contrast, LCARS, 8 bit),
  chosen on one device and not changing another's, text size reset (both sample lines follow), and
  What chats show's defaults changed and kept after a reload are exercised in those positions.
  About shows the author, the server's version (as its hello names it) and the project address with
  Copy and Open, and no status or addresses buttons; the mobimux sheet keeps the servers and this
  server's address, without the project's. Search filters inline controls and indexes everything
  inside the detached popups: a distinctive word in a reviewer's prompt leaves only the Follow-ups
  row with an Inside hint naming that reviewer; saved prompts, idle values, suggestion count,
  reviewer/action options, voice/speed, passkey rules and About's version also match without
  opening their sheets. A label, hint or current value matches its setting; unrelated rows and
  cards hide; tapping the hinted row opens the matching popup (Suggested prompts shows both its
  switch and Number of suggestions); clearing restores every setting;
  no search request reaches the server. `settingssearch.test.ts` covers inner prompt matching and
  concise parent hints. Status page figures; connected, no
  Open Tailscale button and, without a tailnet login (a direct connection), no Tailnet login line;
  and the page opening with the server unreachable, with Open Tailscale and Try again now.
- Accent, warning and danger fills, in every theme: the update bar, primary and start buttons,
  the floating action button, send, the question, unread and alert badges, label chips, swipe
  actions, task stops, the Jarvis floating orb and unlock buttons, and the key bar's on key have readable
  text and icons (4.5:1, or 3:1 for large symbols); a checked switch's knob has 3:1 against its
  track. Dark, high contrast, LCARS and 8 bit all keep their own contrasting foreground.
- LCARS: at phone width, black panels carry the orange, lilac, blue and peach rails and accents;
  headings and controls are condensed uppercase, panels and controls are rounded, and chat and
  reading text stays in the system face. No external font or image is fetched.
- Seasonal 8 bit: `holiday.test.ts` covers the exact local-date boundaries and manual override
  cycling (`plain → christmas → halloween → plain`) from ordinary, Christmas and Halloween dates.
  Long-pressing the **8 bit** option in Settings cycles through those looks immediately (and
  switches to 8 bit if another theme was active), persists the override across reloads on that
  device, and clears it when cycling back to the calendar default. In a phone-sized
  browser with the date set in each window, 8 bit keeps its name and shows the Christmas palette
  and drifting snow at two background depths plus a sparser, slightly faster foreground snow layer
  over the page (never taking touches) with the supplied reindeer picture, its colours and detail
  unchanged and its background removed, in the bottom left corner, above the suggestion row and
  message box in a chat, an 8-bit pixel-art Santa-on-a-sleigh silhouette where the Halloween witch
  rides, a pixelated white crescent moon where Halloween's full moon hangs and a pixel-art
  snowflake prompt submit button, or the Halloween dusk palette, pixelated full moon with clouds
  crossing it and an 8-bit pixel-art cat in a witch's hat in the same spot. The supplied pixel-art
  witch-on-a-broom picture, the broom's tip toward the moon, sits a quarter of the chat's width
  from the left and a third of its height from the top; the prompt submit button is an 8-bit
  jack-o'-lantern with a stem and leaf. Only the active holiday's decorations appear: no Halloween
  witch, cat, moon or pumpkin in Christmas, and no Christmas character, sleigh, snow or snowflake
  in Halloween. Other themes and dates outside the windows show no decorations. Background scene
  decorations stay behind the controls and foreground snow stays non-interactive (`pointer-events:
  none`), and reduced motion stills all snow layers and clouds. Text fields,
  including the project-folder field, keep a light background and readable text in both seasonal
  palettes. A page left open across a window boundary changes on the next local midnight, or when
  it returns to the foreground.
- Edit and send again, on a stand-in pi: holding the user's prompt and choosing it puts the text
  back with a bar quoting the message it replaces; the draft and the bar survive leaving the chat;
  the prompt the agent receives starts with the note and quote, then the new text; the chat shows
  only the new text marked ✎ Edited; the bar is gone once sent; editing the edit gives its own
  text and still replaces the first message; ✕ on the bar sends a plain message; a two-finger pinch
  on the prompt opens no menu, and a single long press still does afterwards; no page errors.
- Connected devices, on a test server with two browsers (a phone's user agent and a Mac's): the
  drawer leads to the page; the phone is connected, marked this device, named "Chrome 131 on
  Android" with its address; the laptop shows within a refresh as "Safari 18 on macOS"; when it
  leaves it moves to Recently with its stay; back and gone again within minutes it stays one entry;
  the server's log has a `new connection` line for each, its time in UTC with the address, device
  and user agent; each connection shows its passkey's 8-character id, which its log line has too;
  the only passkey's button is disabled; a tablet set up with a second passkey shows with its own
  id; removing it from its row asks first, naming the id, then marks it removed; the tablet hits the
  lock screen within 30 s; the log says that passkey was removed; the phone still works; no page
  errors. The drawer's Create/edit labels badge equals the number of labels, and its Connected
  devices badge equals the page's Connected now count, changing when the second browser connects
  and leaves; neither badge is red. The Connection status item's dot is the header's live dot
  (online/offline). The `devices.rs` tests cover merging a device back soon (and not
  across another device or an hour), keeping 10, and saving the history.
- Rebuild and restart mobimux with a chat open and in use: the update bar offers to reload, and
  reloading clears it. In a browser test, with the socket routed so that after a dropped connection
  the server's hello names another build: no bar before; then the bar on the settings page, with
  the header just below it; it stays on the status page, the home page and a chat; the session page
  opens below it; a tap reloads; no page errors.
- Updating by itself, on a test server run from a copy of the binary, touched and restarted for each
  "new build" (the build id follows the file's time), with `visibilityState` set and
  `visibilitychange` dispatched for leaving and coming back: touched after 10 s, then restarted: no
  reload, the bar; coming back: reloaded, no bar. Restarted while away, then back: reloaded without
  a tap. Restarted while away and found by the socket's own retry more than 10 s after opening: the
  bar, no reload, until back: reloaded. With a passkey, coming back after the restart: one reload
  and one passkey prompt in all. No page errors.

## Notifications

- Notifications, end to end through the real push service (headless Chrome, with its background
  networking on so it keeps its push connection): on a fresh unlocked device with permission granted,
  notifications subscribe automatically with `asking`, `stopped`, `bell`, and `followups` on and
  `replies` off; with permission at `default`, the first user tap requests permission once and
  dismissal/denial stops automatic retries; test message, a stand-in agent's reply arriving when it
  stops, switches saved, opening the chat clears it, turning off forgets the phone and persists
  opt-out across reload. Unit tests: `push.rs` verifies `Prefs::default()` enables every kind except
  `Reply` and every kind is sent at high urgency; `notifydefaults.test.ts` covers `DEFAULT_PREFS`
  and every `autoEnableAction` branch.
- The home page's bell, through the real push service (an on-disk profile: Chrome refuses push in
  incognito-like contexts): off, dimmed and struck through at first; a tap subscribes
  ("Notifications on for this device") and fills the bell green; a tap pauses (dimmed, struck
  through), and Settings shows the switch off with the pause explained and the defaults kept;
  paused on another page and after a reload; a tap resumes. With notifications on, and again
  paused, restart the backend: the bell returns to the same state without Settings being opened,
  and does not flash off while the new connection's answer is pending. Unit test: a paused
  subscriber gets nothing whatever its settings, and as before once resumed.
- Badge, in desktop headless Chrome (which has the Badging API), with `navigator.setAppBadge`
  wrapped to record its calls in the page and the worker: a test notification sets 1, a second
  session's sets 2, opening the first's chat sets 1, closing the last clears it.
- A session's own notifications, through the real push service: with the defaults on for stops,
  the stand-in pi's chat menu shows them as followed; turning off its stops gives it its own
  settings, marked "≠ default", and its next stop is not sent; there is no reset button in that
  menu. Settings lists it with "needs you" and Reset; after the reset the list is empty, its next
  stop is sent, and its menu follows the defaults again. Unit test: a session's own settings over the defaults, kept when the
  defaults change, on subscribing again, over a restart and through a rename; reset; an empty
  session key refused.
- Shell bells, on a test server with its own tmux socket directory and a private state folder:
  Settings' fourth default, **When a shell rings the bell**, is on for a new subscription. It
  installs the session's `alert-bell[mobimux]` hook (visible in `tmux show-hooks`) and records it
  in `bell-hooks.json` (0600); `mobimux bell` sends the event to `bell.sock`, and a shell's BEL
  reaches the subscribed browser as a notification whose tap opens `#/term/<pane>`. A device
  showing that terminal gets none. The shell ⚙ follows the global default until changed and marks
  a per-session difference, with no reset button; Settings lists and resets sessions with their
  own settings. A per-session off removes the hook only when no browser wants bells. Pausing
  notifications removes the hooks, and resuming restores them. An agent
  session has no bell row and never gets the hook. Unit tests: an old `push.json` without the
  field means bell on, an explicit off stays off; the hook command quotes paths and tmux formats;
  the hook file is 0600 and removes itself when empty; events round-trip.

## Access and security

- Passkey lock, with Chrome's virtual authenticators as devices on a test server: a fresh install
  is locked with setup open, and Unlock says to run `mobimux enroll`; its code sets up the first
  device (`auth.json` is 0600); Settings offers no way to turn the lock off and no remove button for
  the only passkey; a second device cannot upload; wrong codes are refused, a try at once gets
  "Wait 1 second", and the waits grow 1, 1, 2 seconds; a right code during a wait waits too, and
  after it, typed in lower case, sets the device up; Lock now shows the lock screen without asking,
  and Unlock gets back in on the same WebSocket (the page opens no second one); removing the second
  device's passkey locks it out; the server refuses to remove the last. Each lock rule, with the
  page out of sight and back; a restart locks an open page, and unlocking it goes on where it was,
  with what was typed; last-seen times saved at SIGTERM. Unit tests (`channel.rs`): a new
  device's channel says locked and answers anything but a passkey step with `locked`; a finish
  for a step another channel started is refused; a wrong code makes a right one wait; options
  come for a right code from another address; an unlocked page without a fresh confirmation is refused
  a setup code, removing a passkey, and adding, deleting or resetting voice samples. `auth.rs`: a
  confirmation allows only its own action, once, and not when old.
- Asking for the passkey again, in a browser with two virtual authenticators and a stand-in voice
  service: Add another device, removing the other device's passkey, Record sample, deleting a sample
  and Reset voiceprint each ask once and then work; with the authenticator refusing
  (`WebAuthn.setUserVerified` false), each says no passkey was given, and no code shows, the passkey
  stays and nothing records.
- End-to-end encryption, unit tests: `web/src/noise.test.ts` (`npm test`) and `secure.rs` produce
  the same bytes for `noise.vector.json` (handshake and a message each way); long messages go in
  pieces; a changed byte does not open; a handshake for another identity key is closed unanswered;
  a sealed request from a locked device gets 401 with its body after the head. In a browser on a
  test server: `/file` through the service worker answers 200 with its sandbox policy and 206 for
  a range, an `<img>` of it shows, a sealed 200 KB upload saves, and the same `/file` unsealed
  answers 401. After mobimux's `identity.key` is replaced, the page does not connect and the lock
  screen says mobimux's key changed; a new `mobimux enroll` link then asks to trust its key, and
  after that the existing passkey unlocks.
- Relay, with `wrangler dev` in `relay/` (`--var HOST_KEY:$(mobimux relay-key)`, a test state
  folder) and a test server started with `--relay http://localhost:8787 --no-listen`: the relay's
  page says mobimux is away until it connects, then `/` and `/key` come through; the `mobimux
  enroll` link opens at the relay and sets up a passkey there; a reload stays in; the file, image,
  upload and unsealed checks above pass through the relay. Stopping mobimux shows the away bar with
  the time; a reload shows the app from the cache with the bar; starting mobimux again connects
  the page by itself. A link proving a wrong key is closed (`relay key` in mobimux's log). Unit
  tests: the relay key's proof verifies with its public text in the r‖s form WebCrypto checks;
  relay addresses must be `https://` (or `http://localhost`); 10 wrong setup codes through the
  relay end every code, and the same from the tailnet do not. An Access token needs both halves
  (one alone is refused at start, empty counts as unset); two lines on stdin are read as id then
  secret, and an empty stdin is refused; the link's request carries `CF-Access-Client-Id` and
  `CF-Access-Client-Secret` only when a token is set.
- Relay behind Cloudflare Access (a deployed relay whose Access application has the user's login
  and a Service Auth policy for a service token): with the token's two lines piped to
  `--relay-access-stdin`, mobimux's log says `on the relay`, `ps eww` shows neither value, and
  `curl` of `<relay>/key` with the token's two headers answers mobimux's key; with no token, the
  log says Access turned the link away (HTTP 302).
- Internet requests, on a test server, with curl adding `Tailscale-Funnel-Request: ?1` as Serve
  does: without `--allow-funnel` the page and `/ws` answer 403 with the reason, and the same
  requests without the header 200; with it, the page answers 200 and a WebSocket opens. Unit test
  (`channel.rs`): a page from Funnel is refused setting up a passkey, with the reason, and may
  start unlocking.
- Body limits, on a test server: 8 locked 25 MB sealed uploads at once answer 401 and leave its
  peak memory where it was; unlocked, 3 MB and 26,000,000 bytes save and 27,000,000 bytes answer
  413; a message over 1 MiB closes the page's channel.
- HTTPS of its own. Unit tests (`tls.rs`, certificates made by `rcgen`): a request over the TLS
  listener answers with the client's address as the TCP peer, and ALPN settles on `http/1.1` when
  the client also offers `h2`; a client that opens a connection and says nothing does not hold up
  another's request; a key that is not the certificate's is refused with "do not go together". On
  a test server started with `--https 127.0.0.1:<port>`, a certificate for a test name and
  `--allow-host` for it: `curl --cacert <cert> --resolve <name>:<port>:127.0.0.1` gets the page and
  `/key`; the same without `--allow-host` gets 403 "Unknown host"; the status page lists both
  addresses (`http://` and `https://`). Unit test (`server.rs`): `X-Forwarded-For` and
  `Tailscale-User-Login` name the client only when the TCP peer is loopback; from a network
  address the client is the peer and has no login. Chrome (a throwaway profile and NSS trust store) opens the page with only the
  certificate trusted, and the `mobimux enroll --url` link sets up a passkey there. `--https`
  without `--tls-cert` and `--tls-key`, either of those without `--https`, and `--https` with
  `--no-listen` are refused by the command line; a missing certificate file stops mobimux at start
  naming it.
- Post-quantum TLS: the same rustls and aws-lc-rs versions negotiate `X25519MLKEM768` with
  fcm.googleapis.com and updates.push.services.mozilla.com, and `X25519` with web.push.apple.com.

## Connections

- Unit tests (`src/gateway/`, with a stand-in MCP server and its OAuth server on loopback, axum): a
  server that answers 401 is discovered (resource metadata, then its authorization server's),
  mobimux registers as a public client, the sign-in address carries PKCE S256, `state`, `resource`
  and the listed scopes; a sign-in finishes only on the device that started it, once, and for a
  known `state`; the tools appear as `<connection>_<tool>` with the connection's description; a call
  reaches the server; a token the server stopped taking is refreshed once unasked; no file in the
  state folder holds a token, and each is 0600; Denied fails at once; Ask shows a pending call with
  its class, session and each argument (the recipient first, a long body cut), and Once, Deny and
  Allow do what they say; the owner's class for a tool wins over mobimux's; the log has every
  outcome and ids, never arguments, and pages through (`log(2)`); removing the connection revokes
  the refresh token. A call cancelled while it waits leaves the sheet and is logged `cancelled`.
  Tokens that expire at once are refreshed before each call; `invalid_grant` signs the account out
  with the reason, and later calls fail at once without asking the server or saving. After a restart
  the vault is locked, the tools are still listed, a call waits (and says so in progress); removing
  the account's last connection is refused until unlocked; a class Denied meanwhile fails the
  waiting call once the vault opens; only the passkey that made the vault opens it (another passkey
  cannot, a wrong PRF cannot); a passkey used while open is added, and the last one needed cannot
  go. An ordinary unlock without `create` makes no vault; an unreadable `vault.json` refuses unlocks
  and changes, saying so, and is never written. Bad names, plain `http` to another host, a taken
  name, a locked vault, resource metadata for another server, metadata from another issuer, and a
  sign-in answer naming another `iss` are refused, and metadata naming loopback for a server
  elsewhere; a server without sign-in works at once and needs no unlock. Classes: Gmail's sending
  tools, Calendar's `respond_to_event`, and Drive's sharing and comment tools are outbound, a
  sending verb elsewhere too, read-only hints read, the rest (Drive's download included) write.
  Google account setup scopes only chosen services (`gmail`, `drive`, `calendar`, `docs`, plus
  `drive.metadata.readonly` for Docs without full Drive), `add_google_services` adds missing
  services to an existing Google account without re-entering the client and flags re-sign-in,
  removing an unconsented service clears its scope-gap problem while leaving unrelated auth errors
  intact, stale overlapping OAuth flows cannot overwrite newer consents, and Calendar/Docs outbound
  checks classify attendee invites/edits (ignoring caller `self: true`), any calendar but the main
  one, edits and deletes of events with others or that Google does not clearly say are the owner's
  alone, Docs person mentions/comments, and shared/unverified Google Docs as outbound while
  surfacing nested recipients first in `shown_args`, and issuing only one approval prompt when both
  Write and Outbound are Ask. A stand-in for the stateless protocol refuses requests without its
  headers and `_meta`; its question waits as a pending call with its own choices, only those answer
  it, the call goes again with the same arguments, the state as it came and the choice, a no sends
  nothing more, a class denied meanwhile holds, a form with details to fill in fails with nothing
  done, and a server that keeps asking is given up on. A call left waiting is told of once more, and
  only once. Unanswered, it ends as set (refused, or run once and logged so, its class still
  asking), a late answer is refused, and silence never answers a server's question. One that knows
  no `server/discover` gets `initialize`. Jarvis is offered nothing until turned on, only a
  connection with all its tools can be, and no other tool or argument of its reaches the server; the
  grants hold for it, a voice in doubt asks for each change to an alarm but not for timers (an agent's too), and no program on the MCP socket passes
  for it. An agent's own server for the same upstream (any case, trailing slash) hides the
  connection (Gmail, Calendar, and Docs included); the owner's choice wins; what is kept of its
  servers holds no key from their command lines or addresses. Drive: hidden files and folders and
  mobimux's state folder are out of reach, through links too; a download makes a new `0600` file,
  never over one or through a link, and its content never reaches the agent; an upload Google asks
  about goes again unchanged though the file changed; what lands in a folder or file that Google
  does not say is the owner's alone is outbound, for Docs too. Opening the vault lists the tools
  again, saving and telling nobody when they are the same. Server-sent events end at `\n\n` or
  `\r\n\r\n` from where the search stopped. Adding a server that needs no sign-in works with no
  vault, and makes none; one that asks for a sign-in while there is no vault answers `Locked` and
  adds nothing. A server's address is https, or plain HTTP to this machine or the local network
  (`localhost`, a `.local` name, a loopback, private, link-local or unique local address), never to
  a public name or address, a name merely ending in `.local.` something, or CGNAT's 100.64.0.0/10; a
  sign-in goes only over https or to this machine by `localhost`, `127.0.0.1` or `[::1]`. On Linux,
  a stand-in on 127.0.0.2 is added and called while it needs no sign-in, and refused when it asks
  for one, with no account kept. `mobimux mcp` (driven in-process over pipes): without mobimux it
  answers by itself; once the socket is up the agent's next request reaches it, after
  `tools/list_changed`; calls run, with a progress token; unknown methods get -32601; a change to a
  connection announces `tools/list_changed`; a call the agent cancels stops waiting, is logged, and
  gets no answer; a new session's instructions name the connections; an unknown protocol revision
  gets the newest. The agents' plugins parse `claude mcp list` and pi's `mcp.json`, and give their
  add and remove commands.
- In a browser (phone profile, Chrome's virtual authenticator with `hasPrf`), on a test server with
  its own `HOME`, `XDG_STATE_HOME`, `TMUX_TMPDIR` and `PI_CODING_AGENT_DIR`, stand-in `claude` and
  `pi` scripts first on `PATH` (answering `mcp list`, `mcp add`, `mcp remove` from a file), and a
  stand-in MCP server with its own OAuth server on loopback: set up a passkey; Settings shows
  Connections; opening and cancelling **Google account** with no vault yet creates no vault, and
  submitting **Google account**, or **Another MCP server** for the stand-in that asks for a sign-in,
  automatically prompts the passkey once to create and open the vault without a separate Turn on
  step; the passkey is made as discoverable (CDP `WebAuthn.getCredentials` says
  `isResidentCredential`), and with an authenticator without `hasPrf` the vault is not made and the
  page says how to replace the passkey; **Another MCP server** for the stand-in's open address adds
  it without the passkey and makes no vault; typing a plain HTTP address to another machine
  (`http://box.local/`) says it isn't encrypted, and one to `127.0.0.1` doesn't; the agents list
  shows the stand-in's own servers; **Add mobimux** writes the command line to the stand-in's file;
  **Another MCP server** goes to the stand-in's authorization page and back to `/#/connections` with
  **Signed in**, its tools, and no code left in the address; the Google sheet shows
  `<origin>/oauth/callback` and checkboxes for Gmail, Google Drive, Google Calendar, and Google
  Docs; with **Send to others** on Ask me, a `mobimux mcp --agent claude` call waits, the approval
  sheet shows on the page, **Just this once** lets the call finish, and progress came while it
  waited; a stand-in for the stateless protocol asks its own question, whose sheet shows its message
  with no link to follow, its choices and **Don't allow**, and that the setting for unanswered calls
  is not used, in a card in the middle at phone and desktop widths; a tap as it opens does nothing,
  and closing it leaves the bar with **Answer**; Recent calls lists the calls without their
  arguments; after a restart the page is locked, and its unlock opens the vault too; with the vault
  still locked (a passkey without PRF) a call waits, the bar, above the message box, says so, and
  the call finishes once it is used; after another restart, Lock now and Unlock with the passkey
  open the vault too. No page errors.
- With Alarm Sync's MCP server on the home network (the owner, once, asked before anything
  rings): added as **Another MCP server** by its plain HTTP address, with no passkey asked; an
  agent's `alarms_status` lists the devices, and a `set_alarm` for a minute ahead with a probe
  label shows on the phone and tablet, rings, and `stop_ringing` quiets both; `delete_alarm`
  removes it.
- With the real accounts (the owner, once): a Personal mode Google client; sign in from the tailnet
  name; `gmail`, `drive`, `calendar`, and `docs` list their tools; Claude Code (`MCP_TOOL_TIMEOUT`
  raised) and pi each search mail, read, download and upload a Drive file, list Calendar events, and
  read/update a Google Doc through mobimux; an unticked box on Google's consent page is reported;
  Remove revokes the grant in the Google account's third-party access list.

## Speed and footprint

- On a test server with a stand-in pi, in headless Chrome with the cache off: opening the home
  page and a chat fetches the main script and style sheet Brotli-compressed (about 85 KB) and not
  the terminal's code; opening the terminal fetches it (about 72 KB) and draws the pane; back in
  the chat, all still works. With the service worker: an old build's asset planted in its cache
  is gone after a reload, the current ones (the terminal's included) stay, and the terminal page
  opens offline. Unit test: which encodings a request's `Accept-Encoding` takes, `q=0` refused.
- On the user's server, at rest with agents idle and one working, over a minute: CPU, `tmux` runs
  (`strace -f -e trace=execve`; a capture only for the working agent's window), resident memory,
  and no disk writes (`write_bytes` in `/proc/<pid>/io`). A 54 MB transcript parses in about
  0.2 s.

## Platforms

- macOS (locally, and in CI on GitHub's macOS runner when `ENABLE_MACOS_CI` is `"true"` in
  `.github/workflows/ci.yml`): the unit tests, among them this process found in the
  process table with its parent, owner, folder and `PATH` as the system gives them, its start
  written exactly as `ps -o lstart=` prints it with `LC_ALL=C TZ=UTC`, and every status-page figure
  present and in range; release builds for both architectures that link only macOS's own libraries,
  the arm64 one signed and answering `--version`. Compile, clippy and doc checks for both
  architectures also pass on Linux in a container with `zig cc` for the C of the TLS library. Unit
  tests (macOS): a process named by the last part of its first argument; dates written as `ps`
  writes them. The macOS modules (`procs/macos.rs` and `system.rs`'s) also pass `cargo clippy
  --all-targets --target aarch64-apple-darwin` on Linux in a scratch crate with the same rustix
  and sysinfo, since the whole project needs a C compiler for macOS there.
- No unsafe code: `unsafe_code = "forbid"` in `Cargo.toml`'s lints makes any a compile error, in
  tests too. Unit tests (Linux): `terminate` ends a process that leads its group with a SIGTERM to
  the group, one in the tests' own group by itself, and a process gone already is no error;
  `/proc/loadavg` read into three averages.
