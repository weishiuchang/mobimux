# mobimux — specification

What mobimux is for, what it does, and how it behaves for its user. This file is the source of
truth for behaviour, and complete enough that someone given only this file could build mobimux
from scratch: every feature, screen, rule and limit a user can notice is here. It does not say how
mobimux is built ([DESIGN.md](DESIGN.md)) or how it is tested ([TESTING.md](TESTING.md)).

## Maintenance

This section binds every agent and person changing mobimux.

- **Any change that adds, removes, or alters behaviour a user can notice updates this file in the
  same change.** A behaviour found only in code, a chat, or a commit message is a bug in this file:
  capture it here when you find it.
- Read this file before changing behaviour. When code and this file disagree, this file wins until
  the user decides otherwise; surface the disagreement rather than silently picking one.
- Describe the current behaviour only, edited in place as a snapshot. No history ("previously",
  "now", "no longer", "new in"); that belongs in git.
- Intent, behaviour and features only: what the user sees and does, what mobimux promises, and
  why. No implementation: no code, pseudocode, file layouts, file or function names, protocols,
  libraries, data formats or algorithms, and no test procedures (those are TESTING.md). A short
  example is fine where it makes a feature clearer than prose would. What the user types or sees
  (commands, flags, the agents' own commands) is behaviour, not implementation.
- Complete enough to rebuild from: a behaviour that is only in code is missing here.
- Numbers are defaults: keep the behaviour, tune the number if needed.
- Sections marked **Not yet** describe what mobimux will do but does not do yet. Move a behaviour
  out of that state when it ships.
- If README.md, AGENTS.md, DESIGN.md or TESTING.md disagree with this file, this file wins.

---

## Purpose

People run coding agents (Claude Code, pi, and others) in tmux on a server and want to follow and
steer them from anywhere, mostly from a phone. A phone screen is too small for an agent's terminal
interface: lines wrap or get cut off, tables fall apart, and there is no zooming in on the part that
matters. mobimux presents every agent running in the user's tmux as a web page, either as the real
terminal fitted to the screen or as a **chat**: the conversation laid out as message bubbles, the
way a chat app would, with wide content the user can pinch to zoom and pan.

It works on agents the user started by hand in plain tmux just as well as on ones it started.

## Users and situations

- **On the phone while away** (the main case): checking whether agents are working or waiting,
  reading what they said, answering a question or a permission prompt, sending the next prompt.
- **On a laptop or desktop browser**: the same, with more room; terminal mode is more useful here.
- One user, their own machine, their own tmux. Reached over a private network (for example
  Tailscale) or on the machine itself.

## Principles

1. **Phone first.** Every screen works one-handed on a phone; bigger screens get more room, not a
   different product.
2. **tmux stays in charge.** Agents keep running in tmux whether mobimux runs or not. Stopping,
   restarting, or upgrading mobimux never stops an agent or loses its state.
3. **Hand-started agents are first-class.** Anything running in the user's tmux shows up without
   registering, wrapping, or restarting it.
4. **Never show the wrong conversation.** When mobimux cannot be sure which transcript belongs to
   an agent, it shows the agent's screen instead of a guess.
5. **Leave other people's settings alone.** mobimux changes nothing about a tmux session it did not
   create beyond what the user explicitly asks for, and what it does change returns to normal when
   it stops viewing.
6. **Readable over faithful in chat; faithful over readable in terminal.** Chat reshapes content to
   fit the screen. Terminal shows exactly what the agent drew.
7. **Nothing typed is lost or sent twice**, even when the connection drops.
8. **Readable without squinting.** Text opens at a size that reads comfortably on a small phone
   screen, on every page. One per-device text size makes it larger still wherever there is
   something to read; the user zooms out to see more, never in just to read.

## Concepts

- **tmux server**: one tmux instance, identified by its socket. A user can have several.
- **Session, window, pane**: tmux's own units. An agent runs in a pane.
- **Connector**: where an agent runs and how mobimux reaches it. tmux is the only one today.
- **Agent**: a supported coding agent, running in a tmux pane today (Claude Code, pi).
- **Subagent**: a helper an agent starts inside its own process (for example Claude Code's Task
  agents). It has no pane of its own.
- **Background task**: work an agent left running while it goes on or waits: a shell command, or
  a watch on one that reports events (Claude Code's background commands and monitors).
- **Transcript**: the conversation record an agent writes to disk as it works.
- **Server**: one running mobimux, on one machine. A user may run several (one per machine) and
  switch between them.
- **Owned session**: a tmux session mobimux created. **Attached session**: one it found.
- **Chat mode** and **terminal mode**: the two ways to view a pane.
- **Turn**: one prompt and everything the agent did in answer to it.
- **Reply**: one of the agent's answer bubbles; a turn can hold several, between tool calls.
- **Aside**: a separate read-only agent session started to ask about one reply, with conversation
  context chosen by the user, without the original agent seeing the question.
- **Board**: a page an agent designs and works for its session, such as a recipe to cook from.
- **Label**: a name the user gives sessions to sort them, like a mail label. A label may carry
  **instructions** for the agents started with it.
- **Start template**: a saved way to start an agent: the agent, folder, session name, labels and
  first prompt, started with one tap.
- **Follow-up defaults**: the reviewer prompts and action options every session starts from.
- **Follow-up run**: one execution of a session's enabled reviewers and actions: its reviewer
  sessions, their states and replies, and the post-action results.

## Connectors

- Every session belongs to a connector. The tmux connector finds agents in tmux panes and, read
  only, the user's agent processes outside tmux. The asides connector runs ephemeral read-only
  aside subprocesses outside tmux. A connector finds sessions, reports what each can do, and
  performs actions on them.
- What a session can do is explicit: a terminal, a screen, prompts, steering, answers, interrupt,
  close, rename, archive, labels, files, asides, background tasks, model changes, follow-ups and
  notifications. tmux sessions have all of them; ephemeral asides have chat, prompts, steering,
  interrupt, close, files, model changes and notifications; agents outside tmux have only reading
  their conversation and files. The page offers only what the session supports.
- A session's labels, pins and per-session settings belong to the session, not to tmux, so a
  connector's sessions can sit in the same lists and label groups as tmux sessions.

## Text size and zoom

- One text-size setting per device covers chat and every other page: the home list, labels, the
  start/new-session sheet, session pages, settings, menus, dialogs, the lock screen, and text
  opened full screen. Chat uses its own size (default 18 px); the rest of the UI scales from it
  (16 px at the browser's default font size), so one choice suits the whole app and is remembered
  on that device. Raising the browser's own default font size scales those pages too.
- A two-finger pinch on any page changes that size, outside the terminal, zoomable wide content,
  form fields, and chat's own conversation area, which has its own pinch. A− / A+ and **Reset**
     in Settings, and the session page's Quick controls, change the same setting. Reset returns to the
  default.
- Text stays laid out and wraps at the chosen size. Wide content keeps its own zoom box, and the
  terminal keeps its own font size and pinch-to-fit behaviour.
- **Lock**: the Settings page's **Text size** section has a **Lock** button with a lock icon
  immediately to the right of **Reset**. It is off by default on each device, and the same button
  unlocks it. While locked, every user-controlled text-size and zoom change in mobimux is off:
  A− / A+, Reset, page and chat pinches, wide-content and full-screen zoom and double-tap, and
  terminal pinch/font scaling. Scrolling and one-finger panning still work, and automatic fitting
  still lays the screen out. The lock is remembered on that device. It does not control the
  browser's or operating system's own font and zoom settings.

## Text boxes

- Every box the user types into (the message box, find, the start sheet's fields, labels and
  their instructions, the setup code, saved prompts, a typed answer, an aside's question, and the
  rest) shows ✕ at its end while it holds text: at the right of a one-line box, at the top right
  of a taller one. A tap empties the box and leaves the cursor, and the phone's keyboard, in it;
  what follows from emptying it follows as if the text had been deleted by hand (the saved prompts
  come back over an empty message box, a find shows no matches). There is no ✕ in an empty box.

## Main page: the agents

The home page lists every agent running in the user's tmux, sorted by name, or (the user's
choice) by recent change or creation, or grouped by what it needs from the user or by label,
pinned sessions first. Archived sessions fold at the end. Grouped by what needs you:

```
[ All 5 ] [ api 2 ] [ work 1 ] [ No label 2 ] [ ✎ ]
                                       Sort: What needs you ▾
● NEEDS YOU · 1
  claude  api-refactor                       needs you
          ~/src/api
    Do you want to proceed?   [1. Yes] [2. Yes, and don't ask again] [3. No…]
● FINISHED, UNREAD · 1
  pi      notes                      finished 4 min ago
          Here's a summary of this week's notes…
○ WORKING · 1
  claude  site                          working · 6 min
          ◌ Bash cargo test --all                 1m 12s
          Context ━━━━━━━━──────────── 34%
    └─ Explore "find auth handlers"                  ◐
● IDLE · 1
  pi      infra                               idle · 2 h
▸ 2 other panes
```

- **Panes of one tmux session stay together**: the first pane in tmux's window/pane order that runs
  an agent is the session's primary, top-level row, named with just the session's name. Every
  other pane, however many and whether it runs an agent or another program, nests under that row
  in tmux order with its qualified name. For example, `mobimux:1.0` nests under `mobimux`. This
  includes panes before the primary one. If the primary agent ends, the next remaining agent pane
  becomes primary. A nested pane keeps its own state, preview, questions, chat or terminal,
  gestures, subagents, background tasks, asides and subprocesses. Its child work is indented
  beneath that nested agent again, never lifted to the primary agent or moved beside a sibling
  pane. Sessions with no agent have no primary row and stay under **other panes**.
- **Pinned** sessions come first: at the top of the list, or of their group when grouped, marked by
  a pin left of their icon and a stripe of the accent colour down the row's left edge (beside the
  state's, in themes that mark the state there). Pins are kept on the server for every device and
  stay with the session's name like labels (a rename from mobimux keeps it; a session started again
  under the same name is pinned again).
- **Archived** sessions leave the list, the Needs you group and the label chips' counts, and fold
  under **Archived · N** at the end (above other panes), closed until opened, under the chosen
  label. Inside, their rows work as usual. While one of them waits on a question, the fold says
  how many need the user. Archiving stops nothing and changes nothing else (notifications
  included); it lasts until the user unarchives the session or the session ends, and every device
  sees it.
- **Sort**: a small **Sort: …** button above the list picks one of five, kept on that device:
  - **Name** (the default): one list, A to Z (numbers in order: "s2" before "s10"), so rows stay
    where they are as agents change state.
  - **Recent change**: one list, the session with the latest agent state change in any of its
    panes first.
  - **Created**: one list, the newest tmux session first.
  - **What needs you**: the groups below.
  - **Label**: a group per label, in the labels' order, each with its count and its sessions by
    name, then **No label** for sessions without one. A session with several labels shows under
    each.
  Agents waiting on a question show their question and answers under their row in every sort.
  Other panes and agents outside tmux stay folded at the end whichever is chosen.
- **Search**: a field at the left of the row, with **Sort** at its right, filters the session
  cards on this device as the user types, by the name shown, the creation date shown, and the
  last message shown in the card.
  Every whitespace-separated term must match, ignoring case. A match on any pane shows the whole
  session, with its primary and every nested pane. The ✕ clears it. The filter applies to agents,
  other panes, archived sessions and agents outside tmux, and group counts follow it; label
  counts do not change. While the field holds text, a strong red outline rings it and its
  text is red and bold. Search is strictly client-side and never sends a request to the server.
  A collapsible **Past sessions (30d)** / **Past sessions (all)** toggle under the home list
  loads non-live stored conversations on demand (defaulting to the last 30 days; **Show all
  (slower)** loads up to the newest 2,048 stored sessions per agent on disk and switches back with
  **Last 30d**) and collapses
  again from its header, excluding sessions already live above; while the server is listing
  transcripts, a subtle loading spinner appears under the header. When **Past sessions** is
  expanded and loaded, **Search** also filters those rendered past-session cards client-side on
  their displayed text (remembered tmux session name, conversation title, agent, time and folder),
  and only within whatever scope is loaded (**30d** or **all**); when collapsed, **Search**
  filters live sessions only. Each past row shows its remembered tmux session name when known, its
  conversation title, agent, last activity time and folder. Tapping a past row or swiping it right
  (**Resume**) prompts for confirmation before resuming it in a new tmux session (reusing the
  remembered tmux session name, or the conversation's own title, when free; if that conversation
  is already live in tmux or outside tmux, mobimux opens the existing chat instead of starting a
  duplicate); swiping a past row left (**Delete**) prompts for confirmation before permanently
  deleting its transcript file from disk. When no live sessions (or no loaded past sessions) match,
  the page says so.
- **Groups** (sorting by what needs you), in this order, each with its session count, hidden when
  empty. A session belongs to the first group that any of its agent panes matches; each pane still
  shows its own state:
  - **Needs you**: an agent waiting on a question or permission prompt (on any server, whatever
    label is chosen), each with the question and one button per choice under its own row, answered
    from there as in its chat.
  - **Finished, unread**: an idle agent with a reply the user has not seen. Its own name is bold.
  - **Working**, then **Idle** (at its prompt, its latest reply seen).
  - Within a group, the session with the latest agent state change in any pane comes first.
- **Unread**: a reply counts as seen once its chat has shown it while the page was in view, on any
  of the user's devices. A conversation mobimux meets for the first time (every conversation, the
  first time mobimux runs) counts as read up to its latest reply. Subagents, asides (which have
  their own "new reply"), agents read from the screen and agents outside tmux are never unread.
- Each agent row shows the agent program's icon (its name for screen readers), its session's name
  (so a rename shows at once), its state and for how long, its model and when the session was
  created (see below), its folder, the agent's own name for the conversation when it has a
  different one, the tmux server's name when the user runs more than one, its session's labels,
  and any active usage-limit countdown or armed idle re-prompt. Usage-limit waits show the target
  clock time and countdown and offer **Cancel**, **Retry at…** and **Resume now**; idle re-prompts
  show their countdown/count and **Off**, with settings on the row menu.
  - **How long**: "working · 6 min", "finished 4 min ago", "idle · 2 h", counted from when mobimux
    saw the agent change state. A pause in working of a few seconds (between tool calls) does not
    restart it. An agent found idle (when mobimux starts) counts from its conversation's last
    change; one found working, from then.
  - **What it is doing**: a working agent's row shows its latest tool call, prompt or reply on one
    line with a spinner and how long it has been at it, counting by the second. Other agents show
    up to two lines on what they did last. Both only when chat reads the transcript.
  - **Context**: how full the model's context is, as a bar with its percentage: amber from half,
  red and "nearly full" from 80%, as in a chat's meter. Shown when the transcript says.
  - **Model and created time**: on the line directly under the session name and status, the model
    in use on the left with no "Model" prefix when the agent has named one (following the agent's
    model changes before its next reply; a new agent shows the model its own screen names until its
    conversation names one; long model names shorten from the start with a leading ellipsis so the
    trailing characters stay visible), and when the session was created and how long ago ("14:05
    (3h ago)" today, "Dec 4 (2d ago)" earlier, with the year when not this one) right-aligned
    beneath the status.
  - **Git status**: at the end of the folder line, an amber git icon in a 1px ring when the
    session's project folder (see Follow-ups) is set and is a git work tree with uncommitted
    changes: staged, unstaged or untracked. A session with no project folder, a clean repository,
    a folder that is not one, and reviewer sessions show none. Every agent pane of a session shows
    the same icon.
  - **Follow-ups**: after the git status icon, small filled icons for what the session's
    follow-ups (see Follow-ups) will do when its agent stops: a struck-through file first when
    **Only when files changed** is off (every stop starts a run, files changed or not), an eye
    with the number of reviewers switched on, then an icon for each action switched on, in the
    order they run (AI remediation, git branch, git add, git commit, git push, shell command).
    They are dim, and in the accent colour while a run for the session is active. Pointed at or
    read aloud, they say what they stand for, naming the reviewers; a tap on them opens the chat
    like the rest of the row. A session with nothing switched on shows none, nor do reviewer and
    AI remediation sessions. Every agent pane of a session shows the same icons: the choices are
    the session's.
- Each subagent row, nested under its agent, shows its kind, description, and whether it is still
  running. Finished subagents fold under their running siblings. What the user unfolded stays
  unfolded on that device.
- Each running background task shows the same way under its agent: shell or monitor, its
  description, how long it has run (counting), and a watch's latest event with how many it has
  reported. A stop button beside it ends the task once the user confirms; the agent is told the
  task ended and goes on. Ended tasks (the latest 20) fold under "ended background tasks", each
  with how it ended: completed, failed (with the agent's reason), stopped, expired, or ended with
  its agent (when the agent restarted). A task stopped from mobimux says "stopped" (until mobimux
  restarts; the agent itself records it as failed). Tapping one opens the agent's chat. Agents
  outside tmux show their running tasks, without a stop button. An agent idle with only
  background tasks running counts as idle.
- A pane whose process has descendants has a collapsed **Subprocesses · N** entry at the bottom
  of its row's group, below the subagents and background tasks (per pane for a multi-pane session).
  Expanding it shows that pane's live OS process tree, indented parent-before-child: nested agents
  and subagents, direct tools and background tasks are labeled, and every row shows its executable
  and PID. The order is stable while processes live: siblings appear by when they started, oldest
  first, with the PID as the tie-breaker, and a new process appears after its older siblings.
  The pane's own agent and any launcher processes between it and the pane are not repeated; the
  agent's own descendants and other work started under the pane are shown. A tap on a process row expands it in place, and another
  tap collapses it. The details show `PID: …`, `Parent: …` (its PID and executable), `Program: …`,
  `Started: …` (the time and how long ago), and `Descendants: …` (with a `+` when the bounded
  walk cut the list short), each on its own line, then the complete arguments one per line so
  spaces stay visible where the platform provides reliable boundaries. When macOS cannot prove those boundaries, the details omit the
  argument section rather than show a guess or environment values. The arguments are read only
  when the row opens, not in every scan; environment variables are never shown, and the process's
  working directory is not read. The expanded state is
  remembered on that device while the process is listed. A process row swipes left to one button,
  **End**. The first tap changes it to **Confirm** (no dialog opens),
  and the second stops that process and its children; the session and its own agent keep running.
  Ending the session ends them too. The entry updates
  with the page and remembers whether it was opened on that device; a pane with no subprocesses
  shows none. mobimux's own helper, which an agent starts to reach the user's connections and
  boards, is not work the agent started: it is not listed or counted, and only ending the session
  ends it. A zombie (exited, not yet reaped) is not live and shows no row. The walk is bounded
  (256 processes, 8 levels), and a `+` after the count means the list is partial.
- Panes running something other than a supported agent (a shell, an editor) nest under their
  session's primary agent when it has one. Those in sessions with no supported agent fold under
  **other panes**, each with its program, its session's name and when it was created
  (right-aligned); they open in terminal mode only.
- The page updates live as agents start, change state, and exit, and as subagents come and go,
  except while a finger is on a row: it catches up when the finger lifts. Times count on between
  updates.
- Tapping an agent opens it in chat mode; tapping a subagent opens that subagent's conversation;
  tapping any other pane opens terminal mode. An agent's terminal is reached from inside its chat.
- **Gestures on a session's row** (agents and other panes):
  - **Swipe left**: agent sessions (except reviewer and remediation sessions) show **Follow-up**
    and **End subs** when the row's scope has nested agents or child processes, otherwise
    **Follow-up** and **End**; shells, reviewer, and remediation sessions show only **End subs**
    or **End**. **Follow-up** opens the session's Follow-ups sheet (also in the row menu).
    **End subs** ends the row's reviewer/remediation sessions and their subprocesses and stops
    child processes, leaving the pane and its agent running; **End** closes it. For a primary
    agent row or a single-pane session, **End** and **End subs** apply to the whole session tree;
    for a nested pane (such as a shell window or split pane under an agent session, or a nested
    agent) or one pane of a multi-pane shell session, **End** closes only that pane and its own
    subprocesses (and for a nested agent, its own asides and reviewers), leaving the parent
    session and sibling panes running, and **End subs** likewise checks and ends only that pane's
    own subprocesses and reviewers. Each End button becomes **Confirm** on the first tap, with a
    glow that fades over two seconds, and acts on the second, without opening a dialog. A tap on
    a button uses it; a tap anywhere else closes it, and it stays open when the page updates.
    Pinning and unpinning are not swipe actions; they stay in the row's menu and the selection
    bar.
  - **Swipe right**: non-auxiliary rows show **Rename** and **New**; a shell nested in an agent
    session shows **Free** and **New** instead. **New** opens the start sheet pre-populated with
    that row's settings—its agent (or shell), current model, project folder (falling back to the
    pane's working directory, and using the pane's working directory for shells), and labels, with
    session name and first prompt blank. Starting a **shell** from an agent session or any pane
    nested under it adds a new shell window nested inside that same session (showing a note and
    hiding session name, labels and Save as template while shell is chosen; switching back to an
    agent starts a new top-level session instead). After a confirmation, **Free** makes a nested
    shell a top-level tmux session of its own, keeping its processes and the labels shown on its
    old row. The source session and every other pane stay as they were. The new session has its
    own name, derived from the source and screen, and can be renamed like any free-standing shell.
    Free works even when the shell shares its window with the primary agent; it never moves that
    agent. Free is refused while that session has a follow-up run in progress. Reviewer and
    remediation sessions have no swipe-right action. A tap on a revealed action uses it; a tap
    anywhere else closes the tray.
  - **Gear (mouse)**: on a hover-capable screen with a fine pointer, a small gear at the bottom
    right of each row that has swipe actions opens the same actions in a menu: **Rename** (or
    **Free**) and **New** where the row has them, then **Follow-up** where offered, then
    **End subs** or **End**; a
    subprocess row's gear has **End**. Each End item arms the same way, with the same glow. It is
    hidden on touch-only screens and in selection mode.
  - **Hold** (half a second, then let go): selects the row, in selection mode (below).
  - **Right click**: its session's menu: select it, pin or unpin it, archive or unarchive it,
    rename the session, pick its labels, open its **Follow-ups** (agents), copy the folder path,
    **Continue on the computer** (as on a chat's session page), and end the session (or **End
    shell** / **End agent** for a nested pane or one pane of a multi-pane shell session).
  - **Hold and drag** onto a label chip: gives the session that label (every selected session,
    when the row is selected). The chips are outlined while a row is dragged, the one under the
    finger lights up, and the row's name rides above the finger. Dropping it elsewhere does
    nothing.
  - **Hold and drag a screen onto an agent session**: moves its whole tmux window, with every
    pane and process in it, after a confirmation. A shell-only session can move any of its
    windows; an agent session can move a window that does not hold its primary agent. The primary
    agent's own window stays put: a nested row in that same window is not movable on its own.
    Asides and reviewer/remediation sessions cannot move this way. The destination must be the
    ordinary primary agent row of a session on the same tmux server. While a screen that can move
    is dragged, those destination rows outline, and the list scrolls to bring them under the
    finger. The confirmation names the screen and destination, says how many panes move, and
    whether the source session remains with its other windows or disappears because it becomes
    empty. The moved screen takes on the destination's labels and session settings, and its pane
    ids and running processes stay intact; only its tmux session and window number change. Moving
    is refused while either session has a follow-up run in progress. What was selected beforehand
    does not move; the confirmation applies to the one screen dropped. Label-chip drops keep
    their original behaviour and no move occurs there, or when a screen is dropped anywhere else.
  - A swipe that starts at the screen's very edge is left to the phone's back gesture.
  - Until the user swipes a row or taps **Got it**, a tip above the groups says what these do.
- **Selection mode**, for acting on several sessions at once: a selected row is outlined and tinted;
  a tap selects or unselects a row instead of opening it, and rows do not swipe. A bar takes the
  header's place, and the + button hides: ✕ (leave), how many sessions are selected, then each
  action as its icon over its name: **Label**, **Pin** (**Unpin** when all are pinned),
  **Follow-up**, **End**, and ⋯.
  - **Label** picks labels for all of them: a label some have and others not starts half-ticked
    and, left so, stays as it is on each.
  - **Pin** pins or unpins every selected session (when all already are, it takes the pin away).
  - **Follow-up** opens a sheet for every selected agent session: every reviewer and action has a
    switch and a ⚙, and each applies to all of them (the hint says how many are on). The ⚙
    replaces those sessions' own reviewer or action settings with the same values. Reviewer and AI
    remediation sessions are left out. Changes are saved to each session as they are made. The
    sheet stays open until dismissed; selection mode stays as it was.
  - **End** becomes **Confirm**; a second tap ends them all (and those mobimux did not start).
    Ending selected nested panes (or panes of a multi-pane shell session) ends only those panes
    unless the session's primary row is also selected.
  - ⋯ offers **Select all shown**, **Archive** (**Unarchive** when all are archived); for
    selected agents, **Send a prompt…** and **Reload harness…**; and for one session, **Rename
    session**, **Copy folder path** and **Continue on the computer**.
  - **Send a prompt…** opens a box for any prompt or command (such as `/compact`), with the saved
    prompts as chips under it that fill the box, to send as is or change. It names the agents it
    goes to, and sends to each: **When each finishes** (the default) queues it, as holding ➤ does,
    so each agent gets it once its turn ends (an idle one at once) after anything already queued;
    **Send now** sends it at once, which steers a working agent.
  - **Reload harness…**, after one confirmation that names the agents (and those it leaves out,
    which run no agent that can reload), queues each agent's reload command, as the session page's
    Reload harness does.
  - A queue that refuses a prompt (it is full, or its agent changed) says so, naming the session.
  - Selection mode ends after Label, Pin, Archive, End or a drop, when the last row is
    unselected or its sessions end, and on ✕ or the phone's back gesture. Two rows of one session
    count as that session once; agent actions reach every selected agent row.
- **A swipe left on an aside's row** shows **End**, which becomes **Confirm** on the first tap and
  ends the aside's session and subprocesses on the second. **A long press on an aside's row** offers
  to open it or delete it; Delete aside becomes **Confirm** on the first tap and acts on the
  second.
- A large **+** button at the bottom right opens the start sheet, filled in with the program and
  folder this device started last, to start a new agent or shell with **Start**.
- **When no agent runs** in the user's tmux (and none outside it), the page says so and what
  mobimux does: start an agent here and talk to it like a chat; agents started by hand in tmux on
  this machine show up by themselves within a few seconds. It offers one-tap starts: the user's
  start templates, then the agents and folders this device started last (up to 3), or else each
  agent in the home folder, then **Start something else…** (the + sheet), and two tips: questions
  show under their agent with their answers, and rows swipe, and hold to select.
- The header holds the drawer (☰), the app's name, a bell for this device's notifications, the
  connection dot, and settings (⚙). The bell, where the browser can have notifications, turns them
  on, pauses them and resumes them with one tap each, without asking (the browser asks its
  permission the first time): on, the bell is filled green and a tap pauses them on this device
  only, keeping every setting; paused or off, it is dimmed and struck through. After a server
  restart or a reconnect, the bell takes its state from the server's answer for this browser's
  subscription as soon as the new connection is ready: it does not show off merely because that
  answer has not arrived, and it does not need Settings opened to become correct. Below the labels
  (see Labels), the drawer links to the connection status page, the connected devices page and
  settings, and, while mobimux is open in the browser rather than as an installed app, **Install
  as app**: Chrome's install prompt when Chrome offers one, otherwise a note on where Chrome's
  own menu item is. The drawer's **Create/edit labels** item has a badge with the number of labels,
  and **Connected devices** one with the same current number of active devices as the connected
  devices page's **Connected now** count, refreshed while the drawer is open. Both badges use a
  neutral or accent colour, never red. The **Connection status** item uses the same live
  connection dot as the header. Tapping the name opens the
  **mobimux sheet**:
  - **Servers**: the mobimux servers the user has added, this one marked; tapping another opens it.
    The user can add a server by its address and forget one. The list is the phone's alone: no
    server keeps it or ever receives it, and it follows the user from one server to the next.
    Each server is its own site, so the app installed from one opens the others in the browser.
  - This server's address, with a copy button.
  Tapping the dot opens the connection status page.
- **Asides** nest under the agent whose conversation they were forked from, like subagents: each
  row shows the aside icon, its question, and whether it is thinking, has a reply the user has not
  seen (highlighted, "new reply"), or needs the user; tapping it opens the aside. An aside waiting
  on a question is also in Needs you, with its answers. An aside whose main conversation is no
  longer open in any pane shows as an agent row of its own.
- The page fits a phone screen without sideways scrolling; long folders shorten in the middle.

### Labels

- The user gives each session any number of labels from its menu (ticks existing ones, or names
  a new one), or by dragging its row onto a label chip; several sessions at once from selection
  mode.
- **Label chips**, under the header whenever there are labels: **All**, every label, and **No
  label**, each with how many sessions it has, then ✎ (Create/edit labels). They scroll sideways
  and stay in place while the list scrolls. A tap shows only those sessions (a tap on the chosen
  one shows all again); a hold on a label's chip offers **Edit label** (its editor),
  **Delete label** (after a confirmation) and **Create/edit labels**.
- The drawer (☰) lists every label with its count, the way a mail app lists its labels; a tap
  shows only its sessions (on the chosen one, all again). Under them, **Create/edit labels**. The
  choice made in the chips or the drawer stays on that device. Labels are one level deep: no label
  inside another. A label's name is at most 40 characters.
- **Create/edit labels** (the drawer, the ✎ chip, a chip's hold menu) is a page of every label,
  each with how many sessions have it and the start of its instructions ("No instructions"
  without), and **+ New label**. A tap on a label, or + New label, opens the **label editor**, a
  page of its own (also opened by **Edit label** on a chip's hold menu and on a chat's session
  page). An existing label has no Save: every change takes effect as it is made, on every device,
  and an open editor follows changes made elsewhere, except in the field being typed in. Ticks and
  switches act at once; the name and project folder when the field is left; the instructions a
  moment after typing stops. Leaving the page, or mobimux going to the background, saves what was
  still being typed. While disconnected, a tick, switch or name goes back to what is saved and says
  so; typed instructions and project folder are kept and saved on reconnecting while the editor is
  open. It has:
  - **Name**. Renaming onto an existing label merges the two, after a confirmation that says so
    (the merged label has this label's instructions, project folder and Jarvis switch); without
    the confirmation, and when left empty, the name goes back to what it was. A new label cannot
    take an existing label's name.
  - **Instructions**, with a count of characters left and a placeholder that shows what they are
    for (the project, its tools, rules such as "never push to main", what to ask about first).
  - **Project folder** (empty = none). Adding the label to a session applies it once, overriding
    that session's folder; later label edits and removal do not change it, and the session can
    override it afterward. **Apply to sessions** pushes the folder to every live session that
    currently has the label. Empty label folders are ignored.
  - **Always attach Jarvis to this session on open** (with a voice service configured): see
    **Attaching on open** under Jarvis mode.
  - **Sessions with this label**: every session in tmux (not asides), archived ones last and
    marked, each with its agent's icon (or its program), name, folder and other labels, ticked
    when it has the label; ticking or unticking gives or takes the label. With more than six, a
    find box narrows the list by name or folder. Sessions that come and go while the editor is
    open join or leave the list; what the user ticked for a new label stays.
  - **Create label**, for a new label only: nothing is saved until it is tapped, then everything as
    one change. ‹ leaves without creating it.
  - **Delete label**, for an existing label, after a confirmation: takes it off every session and
    template and stops nothing. Creating, deleting and ‹ return to the page the editor was opened
    from.
- **Instructions**: a label's instructions (at most 2,000 characters) are added to those of every
  agent mobimux starts with that label, each label's once when it starts with several, without
  showing in its conversation. The start sheet says so as labels are picked. Agents already
  running, or started outside mobimux, get them only when the user sends them (Put the
  instructions in the message box, on the chat's session page). Kept on the server, for every
  device.
- Labels are kept on the server, so every device sees the same ones. They stay with a session's
  name: a session renamed from mobimux keeps them, and a session started again under the same name
  (after a reboot) gets them back. A session renamed outside mobimux loses them.

### Renaming sessions

- Any session, owned or attached, can be renamed from its menu, its swipe actions, the selection
  bar, or by tapping the title at the top of its chat or terminal. Renaming a session also gives
  its pi session, when that pi runs the current extension, the display name
  `<name>-yyyyMMddHHmmss` (the local date and time of the rename), which pi shows in its footer and
  session list; other agents keep their own names. Renaming, and the archive mark (which only
  mobimux reads, and which unarchiving takes away), are the only changes mobimux makes
  to an attached session, and only on request. Names cannot contain a colon or a dot (tmux
  would change them).

## Starting and closing agents

- From the main page the user starts a new agent, or a plain shell: optionally names the
  session (the form's first field), picks the program, its **model** and the folder (completed as
  it is typed, see below), and optionally adds **labels** (ticked from the existing ones, starting
  with the label the home page shows, or a new one named there), and a **first prompt** the agent is sent as it starts (agents only). The labels'
  instructions go to the agent (see Labels). The program and folder filled in first are those this
  device started last (from the sheet, a template or the empty home page), else the first agent and
  the last of the offered folders in alphabetical order; a template fills in its own. mobimux
  creates a tmux session for it on the user's normal tmux server, so `tmux attach` from any
  terminal reaches it too.
- **Model**: the start sheet's model list is the chosen agent's own for the destination folder
  (falling back to the source session's folder or the home folder, and refreshing when the folder
  changes while keeping the current selection). **Default** starts it with
  its own setting, as before; Claude Code offers its latest-model aliases (`opus`, `sonnet`,
  `haiku`, `fable`) and also accepts full `claude-…` model names (such as a running session's
  model pre-populated by **New**, or a `[1m]` suffix), and pi offers the models its own `/model`
  picker lists for the user's logins and
  extensions in that folder. Starting rejects any model the harness does not accept in the
  destination folder. A
  shell has no model. The model of the last session this device created with an
  agent is remembered for it and filled in first on that device; a template or a row's **New**
  fills in its own, as for its agent and folder.
- **Model picker**: every model choice, in the start sheet and in reviewer editors, is a button
  showing the current model (or **Default**) that opens a popup. The popup has a search field and
  a list: typing narrows it on this device to models whose names contain every
  whitespace-separated term, ignoring case, and sends no request. **Default** is a choice when the
  search is empty or matches it. Long lists show the first 200 with a count, so a narrower search
  reaches the rest. **Set**
  confirms the choice and closes the popup; with nothing chosen it says to select a model first
  and stays open. **Cancel** leaves the model as it was. A selected model stays selected while the
  filter hides it, and clearing the search restores the whole list. A running session's model
  button under **Compact** in **Context and tokens** opens the same popup without **Default**;
  **Set** sends `/model <model>` to the agent, and the button and sheet follow the model the agent
  records.
- **The start sheet's folder completes as it is typed**: focused, it lists the folders of running
  agents and the home folder; typing narrows them and adds the folders on the computer that match,
  read from the home folder for `~/…` or a relative path, and from the root for `/…`. Files are not
  offered. A tap (or Tab, for the first) puts a folder in and lists what is inside it, so a folder
  deep down is reached a tap at a time; Escape closes the list. A folder may be given as `~/…` or
  relative to the home folder, and starts there.
- **Start templates**: **Save as template** in the start sheet saves what it holds under a name
  (saving under an existing name replaces it). The templates are listed at the top of the start
  sheet and on the empty home page, each with its folder, labels and model; a tap starts it at
  once. A
  hold offers **Start**, **Edit template** (the start sheet filled in; saving under a new name
  replaces it) and **Delete template** (after a confirmation). At most 20, kept on the server for
  every device; a template's labels follow renamed labels and lose deleted ones.
- The new agent opens in chat mode, and a new shell in terminal mode. A session name already in
  use is refused, saying so.
- **A start in a folder that does not exist** (such as **New** on a chat whose project folder has
  gone, a template's or a typed folder) asks first: **Create the folder?** names the folder, and
  **Create folder** makes it, with any folders above it, and starts there; Cancel starts nothing.
  A file in the folder's place is refused, saying so.
- The user can end any session from mobimux, after a confirmation. Ending a session ends its whole
  tree as the home page shows it: its subprocesses, any asides forked from its conversation, and
  its follow-up reviewer and remediation sessions. Ending an aside ends that aside's own tree.
  For a session mobimux did not start, the confirmation says so and that everything running in it
  stops. mobimux never ends a session on its own.

## Stored sessions and recovery

- Stored conversations are discovered through each supported agent's own records. The default
  past list covers the last 30 days, and **Show all (slower)** loads up to the newest 2,048 stored
  sessions per agent on disk. Resuming needs the original folder; if it is unavailable mobimux
  refuses rather than starting in the wrong place.
- A conversation is never resumed twice. Before starting one, mobimux checks every live agent in
  tmux, every read-only agent outside tmux, and resumes already being started elsewhere. A match
  opens the existing chat (read only for an agent outside tmux), even when its transcript path
  reaches the same file through a different link.
- A non-empty topology snapshot survives an empty tmux scan, a crash or a host reboot. If no tmux
  panes are visible and a non-empty snapshot exists, a dismissible home banner offers **Recover
  sessions…**. **Settings → Session recovery** always opens the same recovery popup.
- Recovery lets the user choose from the recorded snapshots. The popup shows sessions as cards with
  a checkbox beside the editable session name (hiding the default tmux socket name and showing
  `tmux: <socket>` only for custom sockets) and their nested windows and panes. Asides are never
  included. Follow-up reviewer/remediation sessions are offered but unchecked initially. Any agent
  whose transcript is live already is marked **Already running** and is opened or skipped, never
  duplicated.
- Selected agent panes resume their verified conversations in their saved folders. Other panes
  reopen strictly as plain shells in those folders, without replaying anything that used to run
  in them. Recovery recreates all selected windows and splits and reapplies their layouts, session
  names, labels, pins, archive marks and follow-up configuration. Each card shows its saved session
  name (editable before recovery); if a chosen name already exists on that tmux server at recovery
  time, mobimux automatically appends `-restored` (refusing if that name is also in use). **Recover
  selected** prompts for confirmation before creating or resuming any session.
- Snapshots are recorded automatically at most once an hour and only when the tmux topology has
  changed from the previous snapshot (with a short settle window for the first snapshot or a layout
  change). **Backup now** in **Settings → Session recovery** records the current tmux topology
  immediately without waiting for the hourly interval or settle window; it writes nothing when the
  topology already matches the latest snapshot, and refuses without erasing saved history when no
  tmux sessions are running. Only the 20 most recent snapshots are kept.
- Opening a recovered agent goes to its chat; opening a recovered plain shell goes to its terminal.

## Usage limits

- A verified temporary usage limit on an agent in any tmux session, whether mobimux started it or
  attached to one started by hand, schedules **continue** automatically. There is no switch.
  Read-only agents outside tmux and other view-only sessions never receive automatic prompts.
- When the agent gives a reset time, continuation is scheduled two minutes after it. A generic
  rate limit without one retries after two minutes, five minutes, then one hour, at most three
  times. Progress made by mobimux's own continuation belongs to the same retry sequence, never a new
  first retry; a later user turn supersedes it. Pending continuations survive a mobimux restart.
  Queued prompts and follow-up runs wait while the agent is waiting on its usage limit.
- Before continuing, mobimux verifies that the same agent is paused on the same turn and that no
  user prompt or cancellation has superseded the wait. It dismisses a blocking limit dialog when
  needed.
- While a usage-limit wait is active, the home row and chat banner show the scheduled clock time
  and countdown (and the agent's own built-in timer when the agent reports one), with **Cancel**,
  **Retry at…** and **Resume now**:
  - **Retry at…** opens a sheet with quick relative presets (`+5m`, `+15m`, `+30m`, `+1h`, `+3h`),
    a one-tap option to restore the automatically detected time when one exists, and a date/time
    picker accepting any future time within 30 days. Saving updates the persistent schedule under
    the same safety guards.
  - When the agent has its own built-in auto-continue timer running, mobimux leaves it untouched by
    default (acting as a fallback two minutes after reset). In **Retry at…**, the user can choose
    whether to keep the agent's own timer untouched or cancel it so only the chosen time runs
    (defaulting to cancelling when the chosen time is later than the agent's timer). Tapping
    **Cancel** while an agent timer is active asks whether to cancel mobimux's retry only or both.
  - Once cancelled, the banner is dismissed until a later turn hits a limit.
- Conversation text about limits does not schedule anything: the agent must show a recognized
  temporary-limit message or structured rate-limit error. Authentication and permanent billing
  failures do not trigger it.

## Idle re-prompting

- **Settings → Idle re-prompting** holds the defaults: disabled initially, 60 seconds idle, the
  prompt **continue**, at most three consecutive automatic re-prompts, and stopping an automatic
  sequence when its reply used no tools. **Session → Idle re-prompting** and the home row menu
  have the session's switch and optional overrides of those defaults, marked **≠ default** when
  they differ; tapping that mark restores the default. Session choices end with the tmux session.
- Re-prompting fires only after ordinary work has stopped and the configured uninterrupted idle
  delay has passed. An agent met idle on startup or already idle when enabled is not armed.
  Questions, failures, interruptions, usage-limit waits, queued prompts, asides, follow-up
  reviewers/remediation sessions and agents outside tmux are excluded.
- Follow-ups take precedence on a stop: when a follow-up runs, idle prompting waits for it to
  finish. A sequence stops at its configured count or, when configured to do so, after a reply
  with no tool calls. A user prompt resets the count and clears a stopped sequence.
- An armed sequence shows a countdown, its position in the maximum count and **Off** on the
  home row and chat. Off pauses that session's automatic prompting.

## Follow-ups

- **Follow-up defaults** live in the Settings → **Follow-ups** popup. It lists the reviewer
  prompts and the action options every session starts
  from. There are no on/off switches here. A new setup has three reviewers:
  - **Code reviewer**, whose prompt covers correctness, regressions, security, missing tests, and
    tokens, passwords or other secrets that might be committed or are already checked in.
  - **Performance reviewer**, whose prompt covers performance and responsiveness, including
    latency, unnecessary work and scalability.
  - **Document reviewer**, whose prompt covers documentation, comments and user-facing text.
  Each reviewer's ⚙ changes its name, agent, model and prompt; a reviewer can be added or removed
  (1–4). Each action's ⚙ changes its options, or removes it from the defaults. The defaults are
  one list, not a set of recipes.
- **Every agent session** has the same reviewers and actions available, and its home-page row
  shows which are switched on. The row menu's **Follow-ups** opens its sheet (reviewer and AI
  remediation sessions excepted):
  - **Only when files changed** (on by default): Review when agent has stopped AND there are file
    changes.
  - Every reviewer has a switch (off until the session switches it on) and a ⚙ to override its
    agent, model or prompt for this session. Changes apply as they are made, and a value that
    differs from the default is marked "≠ default"; tapping the mark puts the default back.
  - Every action has a switch (off until the session switches it on) and a ⚙ to override its
    options for this session, with the same immediate changes and "≠ default" mark, tappable to
    put the default back.
  - **Run enabled reviewers & actions now** starts the session's enabled reviewers and actions at
  once. While a run is active it appears under **Runs** and opens its page; finished runs are not
  kept.
  Choices are kept in the tmux session, so they end with it; a new session starts with everything
  off and the defaults unchanged. A reviewer or action switched on while the agent works takes
  its files-changed baseline then.
- **Project folder**: required before any reviewer or action can run; there is no default. A new
  session gets its creation directory as the project folder, and a session attached from outside
  starts empty until one is set. Empty blocks enabling reviewers/actions and starting runs. The
  same folder is edited from the chat title's session sheet and the session page's Project folder
  card: all three fields show one value and update together, and clearing it turns off the
  session's reviewers and actions; each field says "This folder controls where reviewers and
  remediation agents work." A label can carry a project folder (empty = none): it is
  applied once when the label is added to a session, overriding that session's folder, and the
  label editor's **Apply to sessions** button pushes it to every live session with the label.
  Users can override the session's folder afterward; later label edits do not. The folder is used
  for baselines, changed-file lists, reviewer/remediation working folders and prompts, git actions,
  shell commands, `{folder}` expansion, and the "folder free of other working agents" guard.
  Reviewer sessions are tagged with their project folder, so remediation only uses reviewers from
  the same project.
- **When it runs**: the same stop as a **When an agent stops** notification: after the agent has
  worked, once it has been idle for 4 seconds, so a pause between tool calls does not count. A
  question resets that, as it does for the notification; a stop after a failure or interruption
  counts, and an agent already idle when mobimux starts does not until it works. With **Only when
  files changed** on, the folder's git state must differ from when the agent started working
  (HEAD, staged and unstaged changes, and untracked files); outside a git repository that condition
  cannot be met. A run needs at least one reviewer or action switched on. A trigger while a run is already
  active for the session is skipped, and each stop starts at most one run. Actions can run without
  reviewers.
- **Reviewers** are ordinary owned tmux sessions in the session's project folder, started with
  the agent, model and prompt chosen for the session, plus the parent session, baseline commit
  and changed-file list. They get no labels or label instructions from the parent. They are told to
  review only: not to edit, commit, push or end their session. They are visible and interactive
  like any other session, and they never trigger follow-ups themselves. On the home page they
  nest under the agent that started them, in the same tree as subagents and background tasks; if
  that parent session is gone, they remain at the top level marked as reviewers.
- A **run** tracks each reviewer: starting, working, needs you, idle, ended, or failed. A reviewer
  is done when it is idle after working, its session ends, or it fails. A reviewer's question still
  raises the usual **Needs you** notification, and the run waits for it. When every reviewer is
  done, mobimux runs the session's actions and sends one notification; the run page lists each
  reviewer, the remediation outcome if configured, and the action results. Ending the parent
  session ends its reviewers and remediation sessions too, so the run finishes with them ended.
- **Post-actions**, in order, each optional: **AI remediation**, **git branch**, **git add**,
  **git commit**, **git push**, then a **shell command**, then the notification. A failed step
  stops the later ones. Each action's ⚙ offers its options:
  - **AI remediation**: starts its own agent session with the run and folder context, baseline
    commit, changed files, and the chosen name, agent, model and prompt (the same fields as a
    reviewer). It runs before the git steps, edits the folder, and is waited for until it has
    worked and gone idle; its session is visible and interactive like a reviewer's, and never
    triggers follow-ups itself. Prompts of any length are delivered to the new session. The git
    steps after it
    stage and commit its changes too. A failure or a session that ends first stops the later
    steps. Its prompt lists the live reviewer
    sessions associated with the parent session (from any run), with each one's agent, state,
    tmux session, pane and transcript path, resolved by the same plugin logic as the chat view.
    It reads those transcript files directly; no parent transcript or tmux lookup is involved.
    With no associated reviewer sessions, or none whose transcript mobimux could resolve, it is
    skipped without starting a session and the run page says why; the git steps still run. The run
    page shows its state, reply and error.
  - **git branch**: create and switch to the named branch after remediation. The name may use
    `{session}`, `{run}`, `{date}` and `{folder}`; it must be valid and unused.
  - **git add**: stage the files changed while the agent worked and by AI remediation. **-A**
    stages every change in the folder, including changes from before this run. Staging a file also
    stages earlier unstaged edits in that same file.
  - **git commit**: commit what is staged with the configured message (the same placeholders).
    Nothing staged is a no-op. Hooks and signing run as configured; mobimux never bypasses them.
  - **git push**: push **only the current branch**, never all branches. Without a branch action it
    uses the existing upstream. With one, it pushes the new branch to `origin` and sets its
    upstream. **Force push (with lease)** is off by default and refuses when the remote moved.
  - **Shell command**: run in the session's project folder without a terminal, with path completion
    in its editor and a timeout (default 10 minutes, 1–3600 seconds). Output is kept on the run page.
- Post-actions are guarded: they run only when every reviewer finished idle, the parent is idle,
  and no other agent in the folder is working. The repository must also be unchanged since the
  reviewers started before AI (or before the git steps without AI); its later changes are the
  remediation's expected work. A failed guard skips the actions and says why. Shell-only and
  AI-only follow-ups do not need a git repository, but still need the parent idle and the folder
  free of other working agents. A mobimux restart never runs a follow-up's git actions twice. If
  it interrupts an active AI remediation, that phase fails clearly and the later actions are
  skipped rather than starting another remediation session.

## Attaching to agents the user started

- Every tmux server the user runs is found automatically, including ones on non-default sockets.
- A socket that an ended tmux server left behind in the user's socket folder is skipped, and
  removed once it is over a minute old and still nothing answers on it, as tmux itself removes
  one before starting a server there: dead sockets neither pile up nor slow mobimux down.
- Agents in them appear on the main page within a few seconds of starting, with no setup.
- Viewing an attached session leaves its options, key bindings, and window size as they were.

## Agents outside tmux (view only)

A nice-to-have: it never takes priority over agents in tmux. An agent that runs outside tmux is
most likely run by another application that manages it, so mobimux only looks, with the lightest
touch:

- Listed in a collapsed "Outside tmux (view only)" section at the end of the home page (only
  with no label chosen), once it has run 30 seconds, with its folder, state and last line. Only
  the user's own agents, and only those that record for certain which conversation is theirs; at
  most 20.
- Its chat is read only, like a subagent's: the conversation, its subagents and the context
  meter; find, share, and files its conversation names open. No message box, saved prompts,
  queue, answers to its questions, asides, session actions, terminal view or rename.
- Never notified and never in Needs you: what runs it answers its questions. A question shows
  as "waiting".
- mobimux refuses to type, send keys, queue prompts or open a terminal for it, even when asked
  directly rather than through the page.

## Terminal mode

The real terminal of the pane, in the browser.

- **Readable colours**: the background is dark, or light for an agent whose own colour theme is a
  light one, as far as mobimux can tell (read when the terminal is opened). On either, text whose
  colour is too close to its background is made lighter or darker until it is readable.
- Shows what tmux shows, colours and all, updating live, with scrollback the user can scroll
  through (one finger up and down), including up to 2,000 lines of history from before the page
  was opened.
- Typing goes straight to the pane. The terminal's input opts out of the phone keyboard's
  autocomplete, autocorrect and writing suggestions, so a suggestion cannot replace or add to what
  was typed. On a phone, a key bar above the keyboard offers the keys a phone lacks: Esc, Tab,
  Shift+Tab, Ctrl (which applies to the next key), the four arrows and Enter, and ⌨ to bring the
  phone's keyboard up. The keys share the bar's width, so all of them fit a phone held upright (the
  bar scrolls sideways only on a screen too narrow for that).
- **Recent input**: a shell terminal has a row above the key bar with up to 10 lines typed at a
  shell prompt on this device, newest first, filtered by what is being typed. A tap replaces the
  current line with one, without pressing Enter, and leaves the whole list showing until you type
  again. It is kept only in this browser (never on the
  server), and only lines that were echoed on screen are remembered: input to another program, and
  hidden input such as a password, is not. Agent terminals have no such row. The row stays in a
  shell terminal whatever runs there, so the terminal does not resize; a tap sends the line to the
  pane, so in a pager or editor those keys go to that program.
- The cursor is where tmux says it is. A shell whose own prompt wraps badly can put it away from
  the visible text: bash/readline miscounts a long prompt with colour markers once it wraps more
  than twice, and the shell echoes typed text there too. For a shell terminal, mobimux notices a
  cursor past the end of the visible line and widens the tty until the shell puts it back on the
  text, so typing follows the prompt at any length. The tty can end up wider than the screen; the
  terminal then shows it at the cursor, as for any window larger than the screen, and panning and
  pinch-to-resize still work. A size set with **Terminal size** is left alone.
- The header: back (‹), which returns to the agent's chat (or the home page, for a pane with no
  agent); the session's name, which a tap renames; **⤡ Fit** (see Fitting the terminal to the
  screen); ⚙ for a shell session (see Shell session settings); and 💬 to the agent's chat (for an
  agent).
- Several devices can view and type into the same pane at once.

### Fitting the terminal to the screen

Every terminal, an agent's or a shell's, whoever started its session, is fitted the same way.

- **Fitted while viewed**: while a mobimux page shows a terminal, its tmux window is resized to
  fill the browser at the device's text size, when the terminal opens and when the screen rotates
  or resizes, even with a computer's terminal attached to the session (which meanwhile shows the
  phone-sized window). A window split into panes has the viewed one zoomed, so it fills the screen.
  With several viewers, the last one to open or resize sets the size; while the window is not this
  screen's size (another device set it), the terminal shows at the cursor and follows it as you
  type, and the header shows **⤡ Fit**, which takes it back. A shell tty widened for a long prompt
  is such a larger window: it shows at the cursor, and pinch and pan work as usual.
- **Pinch to resize**: pinching changes the text size, and the window is resized to fill the
  screen at the new size. The text size is remembered on that device for every terminal.
- **Given back on leaving**: when no mobimux page shows the terminal any more, the window is as if
  mobimux had detached from it: tmux sizes it again (a computer's terminal attached to the session
  gets its whole size back; with none, it keeps its size), its own `window-size` setting is back,
  and a pane mobimux zoomed is unzoomed. A window mobimux could not give back (it stopped while a
  page showed the terminal) is given back once it runs again.

### Shell session settings

A terminal with no supported agent is a shell session, and its ⚙ opens a sheet with:

- **Terminal size**: the window's current columns × rows, kept up to date as pinching or fitting
  changes it, with **Columns (X)** and **Rows (Y)** fields and **Apply size**. The fields follow the
  current size until edited. Applying resizes the window to those columns and rows (20–500 by
  5–300), as a temporary fit: a later pinch or reopen may fit it again, and leaving gives the
  window back as above. The sheet also shows the **Default** X/Y: what this screen fits at the
  default text size, before a pinch. **Reset** restores both that text size and its X/Y.
- **Actions**: **Clear** empties the visible screen and its scrollback, including the browser's,
  without typing into the shell, and leaves the shell and its processes running. **Reset** runs
  the standard `reset` command at the shell's prompt, to restore a garbled terminal. It is
  unavailable while the shell is busy with a command. Neither asks for confirmation.
- **Notifications**: this device's **When a shell rings the bell** (see Notifications), following
  the default from Settings until changed here.
- **Labels**: the session's labels, with **Pick labels**. Labels group it with other sessions;
  their instructions apply to agents, not shells.

## Chat mode

The agent's conversation as a chat, built for reading on a phone.

The header holds back (‹; on every page a wide target, 60 px from the screen's edge, so a thumb
reaching for it does not land on the session's name), the session's name (a tap opens its session
sheet) over the agent's own name for the conversation, the context meter, ⚙ (the session page),
and (when a voice service is configured for a live tmux agent) a **Jarvis** microphone button that
attaches Jarvis to this session in **Standby** (waiting for your activation word), opens the Jarvis
sheet when already attached here, or opens the sheet with a warning button asking to confirm
switching when Jarvis is attached to another session. A session can also have Jarvis attach by
itself when it is opened (see **Attaching on open** under Jarvis mode).

### Where the conversation comes from

- **From the transcript** when mobimux can tell for certain which transcript belongs to the
  agent in this pane. This gives the whole conversation, with structure: who said what, tool calls
  and their results, thinking, and subagents.
- **From the screen** otherwise: mobimux shows the agent's current screen as text, with the tables
  it drew shown as real tables and its questions offered as buttons.
- A small marker says which of the two the user is looking at, with a note on screen mode saying
  why. Chat switches from screen to transcript by itself as soon as the transcript can be
  identified.

### What it shows

- **Bubbles**: the user's prompts on one side, the agent's answers on the other, formatted as
  Markdown (headings, lists, links, quotes, inline code, code blocks, tables, and LaTeX math).
  Inline math (`$…$` and `\(...\)`) and display equations (`$$…$$` and `\[...\]`) render as formatted
  math—including inside tables, blockquotes, lists, and Markdown file previews—while code spans,
  code blocks, web addresses, currency amounts, shell variables, and unclosed, oversized, overly
  complex, or invalid formulas stay literal text. Each bubble has its
  date and time above it (top left for replies, top right for user prompts, with short user bubbles
  fitted to their text), like `2026 Dec 11, 23:55` in the reader's local time:
  the transcript's time for a recorded prompt, answer or reply, the time it was queued or sent for
  one still on its way. It is the size of the turn footer's text and scales and zooms with the
  chat.
  Web addresses are links, also when written as inline code; the browser opens them in a new tab.
- **What the agent shows in place of its input box**: panels, pickers and views of the agent's own
  that no transcript records (Claude Code's `/usage`, `/status` and detailed transcript, pi's
  `/settings`, `/model` and `/tree`), and that are not a question the chat offers as buttons. Once
  one has been up for 1.5 s (not a moment's redraw), a card below the conversation, where a
  question would be, says "<agent> is showing this on its screen" and shows its text, kept up to
  date, from its own left edge (one the agent centres on a wide screen is in sight on a phone), in
  a box that zooms and pans like a table, in the theme's colours, or, for an agent whose own theme
  is a light one, in the agent's colours on white (as in Terminal mode), with **Esc** (which usually closes it) and
  **Terminal** (for one that needs keys the chat lacks). It goes when the input box is back. Not
  for chats read from the screen (the screen is the chat already), subagents, or view-only chats.
- **What a command prints and the agent keeps nowhere**: a command sent from the chat (text
  starting with `/`) whose agent saves nothing of it in its conversation but prints something on
  its screen (pi's `/session` and `/hotkeys`, which pi tells no extension about) shows as a card
  in its place in the conversation: the command, "<agent> showed this on its screen only", what it
  printed (in a box that zooms and pans like a table), and **Terminal**. It is told once the
  screen has been still 1.5 s (10 s at most), and the command has left the input box. When what
  it printed cannot be told apart from the rest of the screen (pi redraws its screen and drops
  what scrolled off, and a printout the same as the last one leaves the screen as it was), the
  card says "<agent> saved no reply; its screen after it:" and shows what is above the input box. What the agent saves (Claude Code's "Unknown command", `/context`) shows as the
  conversation does, and a panel or question as above, with no card. A command that opens another
  conversation, such as pi's `/new` (what **Clear session** types for pi), shows that
  conversation, with no card. As the
  agent kept it nowhere, mobimux keeps the last 5 per session until it restarts, and only for
  commands sent from mobimux, not typed at the terminal; each shows only with the conversation it
  was printed in.
- **Answers to the agent's questions** (a question form, such as Claude Code's AskUserQuestion,
  read from the transcript): the user's own bubble within the turn, each question small above the
  answer given and any note the user added (in italics). It belongs to the turn the agent asked in:
  no new turn, no footer of its own, never the previous prompt. Shared with the conversation as
  the user's, each question quoted; on the home page it is the session's last line like a prompt.
  A long press offers Copy.
- **Thinking**: collapsed to one line that opens on a tap.
- **Tool calls**: a compact card per call with the tool's name and a one-line summary (the command
  run, the file read or edited, the search made), its input and result inside, and a mark showing
  whether it succeeded or failed. Runs of three or more consecutive calls fold into one group that
  shows only the latest until opened. Very long input, output and diffs are cut (at about 2,000,
  3,000 and 8,000 characters), saying how much more there was.
- Tool cards and thinking sit a step back from the replies, so the answers stand out: a card's
  background lies between a reply's and the page's, with a softer border and a slightly dimmer
  tool name; thinking is dim italic text beside a soft rule. Text keeps its size and stays
  readable.
- **Edits** show as diffs.
- **Tables** render as real tables, including tables the agent drew with box-drawing characters on
  screen.
- **Subagents** appear on the tool call that started them, as a link with their description and
  state, opening the subagent's own conversation (read only).
- **Background tasks** show on the tool call that started them: running (with a watch's latest
  event and a stop button, as on the home page) or how they ended.
- **Compactions, slash commands, background task updates and branch summaries** show as small
  notes in the flow of the conversation.
- **Errors**: when the agent's request fails (a rate limit, an overloaded or unreachable API), the
  reason shows in a red box where the turn stopped, in plain words ("429 rate limit error: This
  request would exceed your account's rate limit…"), the same on the home page's preview line and
  in the "When an agent stops" notification. A turn the user interrupted in pi shows "Interrupted".
- **Live**: new turns appear as the agent writes them. The view stays at the bottom unless the user
  scrolled up, also as things change size after they appear (suggestions above the composer,
  reply footers, pictures loading, the keyboard opening); scrolled up, it stays where it is. The
  header shows the agent's state. Reopening a chat returns to where it was left when the
  conversation has not gained events since it was last opened; when it has, the chat opens at the
  latest, or at the start of a long last reply as described below.
  - **A long last reply shows from its start**: when the agent is done (no typing dots) and its
    last reply, or a printout after it (below), is too long to fit on the screen, the view puts the reply's start at the top
    instead of its end at the bottom, so it reads from the beginning: as the reply arrives, as the
    agent finishes, and when the chat is opened with something new. It stays there until something
    comes after the
    reply (a new message, or the typing dots as the agent works again), which shows the bottom as
    usual, or until the user scrolls. While the agent works, the view follows the bottom.
- **Jumps**: round buttons over the conversation, each shown only when it leads somewhere, above
  anything in the conversation (a table's buttons included):
  - **⇈** (top right): the very start of the conversation, loading every earlier part first (it
    pulses meanwhile).
  - **↑** (top right, under ⇈): the user's nearest prompt (or command whose printout shows) above
    the screen; each further press goes to the one before, loading earlier parts as needed.
  - **•** (bottom right, above ↓, while scrolled up): the start of the message (a prompt, a reply
    or a printout) at or below the top of the screen. When the view is above a message, it goes to
    that message's start. It puts the message's date and time, when it has one, at the top of the
    screen, for reading a long one from the beginning, and stays available there while still
    scrolled up; at the bottom it hides with ↓. Every press brings it back to 60% before it fades
    again.
  - **↓** (bottom right, while scrolled up): the latest message. While new content has arrived
    below, it is filled with the accent colour and pulses once a second between half and a tenth
    opacity (0.6 to 0.8 in the dark, contrast and LCARS themes) until the view is at the bottom
    again or ↓ is tapped.
  The buttons stay at 60% opacity while the conversation scrolls and, once scrolling stops, fade
  over 3 s to faint (a tenth seen), still working when pressed; each scroll brings them back to
  60%. While scrolling, the buttons keep their visibility; once scrolling stops, any that no
  longer lead somewhere hide. Their shadow is dark in Light, light in Dark, High contrast and
  LCARS, and 8 bit's own hard-edged one.
  A message jumped to is placed at the top of the screen; ⇈ and ↑ may lie faintly over the end of
  its first line. Each jump glides there quickly (about a quarter to under half a
  second, longer for further, slowing as it arrives), so the eye follows which way it went; at
  once when the phone asks for less motion. Touching the conversation stops a glide, and another
  press during one counts from where it was going.
- **Flashes**: while a chat is open, a flash draws the eye when the agent waits on the user: once,
  strong at first and fading out slowly over 1 s. A new question flashes its answer box, else the
  agent's latest bubble; the agent finishing a turn flashes its latest bubble. Nothing flashes for
  what was already so when the chat opened, or in read-only chats. A question that leaves and
  comes back within 3 s is the same question, redrawn: no flash, and its buttons stay as they
  were.
- **The terminal's footer**: under the composer, a dim line shows what the agent's terminal shows
  below its input box: Claude Code's mode and notices (such as a new version waiting for
  `/restart`), pi's folder, branch, tokens and cost. One line, every line once tapped. Updated
  within 1.5 s of changing. Not shown for subagents, for chats read from the screen
  (the screen is the chat), or when the agent draws no input box. **Show the terminal's footer**
  (see What chats show) hides it.
- **How full the context is**: beside the title, a small meter shows how much of the model's
  context window the conversation fills (for example "20%", with a bar that turns amber from half
  full and red from four fifths), from what the agent recorded for its latest reply. Just after a
  compaction it shows "–" until the next reply; when the model's window is not known it shows the
  tokens instead ("352k"). It shows only for conversations read from a transcript, once there is a
  reply. Tapping it opens **Context and tokens**:
  - **How full the context is**, large, with what of ("101k of 1M tokens"), its bar, and under
    that the room left at the latest finished turn's pace ("Room for about 39 more turns like the
    last", when that turn grew the context and the window is known) and how many times the
    conversation was compacted.
  - **This turn, so far** (only while the agent works) and **Latest turn** (when it is idle; while
    it works, **The turn before**; "None finished yet." before one has), a turn running from one
    prompt to the next: its **Time** (from the prompt to the last thing the agent recorded),
    **Requests** to the model (one per step), how it changed the **Context** ("+23k" over "78k →
    101k"; for a first turn, or one just after a compaction, the size it reached, "none measured
    before it"), what the model **Wrote** (replies, thinking and tool calls), what it **Sent**
    with, smaller, how much of that was read from the cache, written into it and read fresh (each
    left out under 0.1%), and its **Cost** when the agent records one.
  - **Whole session**: **Turns**; **Working**, the time the agent spent on its turns in this
    conversation (time between turns does not count; time waiting on the user's answer within a
    turn does), read from the conversation's file so it survives mobimux restarts and spans every
    session that continued the conversation; **Up**, how long the tmux session has existed
    (counting while open; not for agents outside tmux); **Requests**; **Written**; **Sent** with
    its cache share; **Cost** (pi records one, Claude Code does not: "Not recorded"); and the
    **Model** (the latest model the agent selected or replied with on the shown branch, so a
    selection shows before its first reply), with its provider under it where the agent names one.
    Working, Requests and Cost show, smaller, about how much a turn, once there is more than one.
    The sheet updates while open as new records arrive, including model changes and replies, and
    keeps **What these mean** open if it was. At the top right, beside the title, **Compact** sends
    `/compact` to the agent and closes the sheet, and a button directly under **Compact** shows the
    current model and opens the running session's model picker (sending `/model <model>` on **Set**
    and updating the button while the sheet stays open); neither button is shown for subagents or
    view-only chats, and the model button is shown only when the session supports model changes.
  - Token counts are short ("5.4k", "352k", "1.21M"), and short times leave out empty units ("9s").
  - **What these mean**, folded until tapped, explains the figures: each request sends the whole
    conversation again, so Sent is large and mostly cheap cache reads; how the agent's records are
    counted (every branch); and that it is an estimate, since requests the agent makes on its own,
    and subagents' work, may be missing.
- **Typing dots**: while the agent works, an answer bubble with three pulsing dots sits at the
  bottom, the way a chat app shows someone writing a reply (still dots when the phone asks for
  less motion). Two opposing highlights travel slowly around the bubble's border, whether it
  shows the dots or what the agent is doing; less motion leaves the border still. A tap on the dots
  expands the same bubble to what the agent is doing: the current turn's latest non-empty thinking
  block, updating as newer thinking arrives and keeping the turn's last thinking shown whenever a
  later step has an empty or absent thinking block; it falls back to tool calls (the tool and its
  one-line summary) or interim messages (the first paragraph, shortened) only when the current turn
  has no thinking at all. Another tap collapses it back to the dots. Nothing of an earlier turn is
  ever shown, and it says so when the current turn has nothing to show yet. When the page has no
  connection to the mobimux backend, the bubble stops animating, hides the stop button, and turns
  into a **Not connected** button that opens **Connection status** (returning to the chat on Back);
  once reconnected, it returns to the dots or what the agent is doing. Beside the
  dots, a stop button interrupts the agent's turn, as Esc does in the agent; chats that are view
  only show the dots alone. It interrupts once however often it is tapped (the button rests,
  dimmed, until the agent stops), never presses anything while the agent is not working, and works
  the same in a vim-style input box (Claude Code's vim mode, pi with the pi-vim-editor extension),
  which it leaves INSERT mode for and puts back in after.
- **History**: the whole conversation is available by scrolling up, loaded as the user goes.
- **Branches**: when the user goes back and edits an earlier prompt (pi and Claude Code both allow
  it), chat shows the conversation the agent is now on, not the abandoned one; the same prompt sent
  twice shows twice, and a prompt sent while the agent works shows as typed.

### Wide content and gestures

Content wider than the screen never squeezes or breaks the layout, and is never shrunk to
unreadable size by default.

- Tables, code blocks, standalone display equations, tool input and output, diffs, and screens sit in their own box at full text
  size (inline display equations inside a paragraph scroll sideways when wide). A thin coloured bar at the box's edge shows there is more to the side; it covers no text.
- **Copy**: each box has a **Copy** button in its top-right corner beside its expand button. A tap
  copies the box's contents straight to the clipboard (fenced code blocks and diffs as plain text
  without their synthetic trailing newline; raw tool output and screens verbatim; tables as
  formatted HTML where supported plus tab-separated plain text; display equations as their LaTeX
  source) and briefly shows a checkmark and confirmation toast.
- **One finger dragged sideways pans the box**; dragged up or down it keeps scrolling the
  conversation. Active text selections inside a box are left alone rather than hijacked by pan or
  double-tap zoom.
- **Two fingers inside a box pinch to zoom it and pan around it**, keeping the content between the
  fingers under them, independently of the rest of the conversation, down to its whole width. A
  double tap switches between full text size and the whole width.
- A tap on the box's expand button opens it full screen, where one finger pans and two fingers zoom.
  Its top bar offers **Copy** (and a **Wrap** toggle for preformatted text blocks to read and select
  long single-line text vertically). While full screen is open, **Select all** selects only the
  full-screen content, never the chat transcript behind it. The phone's back gesture closes it.
- **A swipe right on the conversation goes to the home page** (from an aside's or subagent's chat
  too); **a swipe left opens the session page**. The chat follows the finger, fading a little, and
  springs back when let go short of 80 px or turned into a scroll. Left alone: a swipe starting at
  the screen's very edge (the phone's back gesture), one in a table or code box that pans sideways
  or is zoomed (it pans the box), two fingers, and one while text is selected.
- **Text size**: pinching on the conversation outside a box, or the A− / A+ buttons in chat
  settings, change the device's text size for the whole app: chat, message box, the agent's
  questions, and every other page, remembered on that device; **Reset** returns to the default,
  which is large enough to read comfortably on a phone. The same control is on the settings page.
  As the text reflows during a pinch, the line at its midpoint stays under the fingers.

### Turns

- Under every reply, a footer shows the asides about it (each with its question and whether it is
  thinking, has a reply the user has not seen, or was read) and its **actions** as icons:
  **Aside** (two speech bubbles), **Read aloud** (a speaker), and **Share** (the usual share mark).
- **Read aloud** reads the reply aloud, naming code blocks, tables, display equations and pictures rather than reading
  them out; tapping it again (a stop square while reading) stops. When the optional local voice
  service (`--voice-url`) is ready and the phone is connected, Read aloud streams speech through
  the selected local voice (falling back automatically to the phone's own browser voice if the
  service is offline or errors before audio arrives); otherwise it uses the phone's own voice
  (nothing leaves the phone). Starting Read aloud stops any active Jarvis speech, and Jarvis speech
  stops any active Read aloud. One reply at a time; leaving the chat, hiding the tab, or locking stops
  it. If the browser cannot read it aloud, a message says why (such as a page not yet tapped, or no
  voice).
- Under each turn, a line shows the turn's **status**: working, needs you, done, or stopped by an
  error, with how many tool calls it made.
- When the loaded part of a conversation starts inside a turn, that turn still has its status line,
  and a note at its top shows the prompt it began with; tapping the note loads the start.
- **Share** on a reply opens the phone's share sheet with the turn's prompt and that reply as they
  are shown, not as Markdown source: the reply as rendered text, or as an HTML file when it is long.
  When the turn has earlier replies, it first asks: this reply and its prompt, or the turn up to
  this reply (tool calls and thinking left out). Where sharing is not available, it copies the
  rendered reply instead, with its formatting for apps that accept it.
- **Share the conversation**, on the session page, shares the whole conversation as Markdown, as a
  file when it is long.
- The title at the top is the session's name; tapping it opens a session sheet with a **Session
  name** field (Save renames) and the **Project folder** shared with Follow-ups (empty
  turns off that session's reviewers and actions). The agent's own name for the conversation, when
  different, is in the line under the title. For Claude Code, that is the name the session was
  given, but not one Claude Code made up for itself to address its sessions by; else the
  conversation's title: the user's own (`/rename`) before the one Claude Code wrote.

### What chats show

Four switches choose what chats show on a device: **Show thinking** (on by default), **Show tool
calls** (off; turn status lines still count the tool calls), **Show notes from extensions** (off;
what the agent's extensions show in the conversation, each under its name in brackets, like pi's
"[ethos]"), and **Show the terminal's footer** (on; only for chats that can be typed into). Hidden
parts leave the chat at once and come back when shown.

- **The defaults**, in Settings, are this device's for every session; each phone or computer keeps
  its own.
- **A session's own**, in its session page's **What to show** popup: the same switches, showing the defaults
  while the session follows them ("This session follows the default from Settings"). Changing one
  gives the session its own settings (all four), which stay when the defaults change; each switch
  that differs from the default is marked "≠ default". Settings lists the sessions with their own
  settings and can reset them. A subagent's chat follows its session's. Kept on that device only,
  for at most 200 sessions (past that, the one changed longest ago follows the defaults again);
  kept when the session is renamed from mobimux on that device. An agent outside tmux has no
  session: its What to show switches change the defaults, and say so.

### Find

**Find in the conversation**, first of the session page's actions, closes it and opens a bar under
the header that searches what is loaded of the conversation and shown (not hidden thinking or tool
calls, nor folded ones), highlighting every match and the current one more strongly, newest first; ↑
and ↓ (or Enter) move between them. When earlier messages are not loaded, **Search earlier** loads
them.

### Session page

A swipe left on a chat, or its ⚙, slides in the session page from the right, over the chat, which
stays as it was underneath. A swipe right on the page, its ‹, or the back gesture returns to the
chat. It keeps itself up to date while open. Four sections stay inline, each shown where it
applies:

- **Project folder** (sessions in tmux, not asides): the same field as Follow-ups and the chat
  title's session sheet, with the same explanation and effect. Empty turns off the session's
  reviewers and actions.
- **Quick controls**: **Text size**: A−, A+, Reset (the same per-device text size as every page).
- **Jarvis** (agent sessions, with a voice service configured; not asides or reviewers): the
  session's own **Always attach Jarvis to this session on open** switch.
- **Actions**, each an icon and its name, set to the left, in this order: **Find in the
  conversation** (see Find); **Terminal** (agents in tmux): opens the pane's live terminal;
  **View file…** (not for agents outside tmux; see Files from the
  server); **Share the conversation** (conversations read from a transcript): as a reply's Share,
  the whole conversation, as a Markdown file when it is long; **Rename**; **Archive** /
  **Unarchive** (not for asides); **Continue on the computer** (agents in tmux): copies the tmux
  command that attaches a terminal to the session at this pane (`tmux attach -t api`; with `-L
  <server>` for a tmux server other than the default, and `:window.pane` when the session has
  several panes), and says so; **Reload harness**: after a confirmation, queues the agent's command
  for reloading its own program (`/restart` for Claude Code, `/reload` for pi), which keeps the
  conversation and picks up changes to its settings, extensions and skills; it goes as any queued
  prompt does (see Queue the next prompt), after the agent's turn and anything queued before it
  (prompts queued after it wait, held, when the reload starts a new agent process);
  **Clear session** (in red): after a confirmation, types the agent's command for starting over
  (`/clear` for Claude Code, `/new` for pi), the old conversation staying on disk, waiting while
  the agent works, for agents that have one; **End session** (**End aside** for an aside; **End
  agent** for a nested agent pane, closing only that pane and leaving the rest of the session
  running; in red, for sessions mobimux started), after a confirmation. Reload and Clear are for agents in tmux that have such a
  command, not for chats that are view only. Pinning is on the home page's menus; time and tokens
  are in Context and tokens (the chat header's meter).

The other settings are popup rows in this order, each with a current one-line summary and **›**:

- **Asides** (main conversations read from a transcript): the row shows the count and an unread
  badge. Its popup lists each aside, newest first, with its question and whether it needs the user,
  is thinking, has a new reply, or was read; a tap opens it. **+ New** starts an aside about the
  latest reply, and a long press offers the three modes. With none, a line says what an aside is.
- **What to show**: the row marks **≠ default** when the session differs. Its popup has the
  session's own switches for what chats show (see What chats show).
- **Notifications** (not for subagents or agents outside tmux): the row marks **≠ default** when
  the session differs. Its popup has the session's own notification switches (see Notifications).
- **Follow-ups** (ordinary agent sessions): a summary of the enabled reviewers, actions and
  files-changed condition; the row opens the same Follow-ups sheet as the home row.
- **Idle re-prompting** (ordinary tmux sessions): an on/off summary; its popup has the session's
  switch, delay, prompt, consecutive limit, no-tools circuit-breaker and any overrides of the
  global defaults.
- **Labels & instructions** (sessions in tmux, not asides): a label and instruction count. Its
  popup shows each label with the start of its instructions or "No instructions" and **Edit
  label** (the label editor); **Pick labels** picks them. With instructions, **Put the
  instructions in the message box** returns to the chat with them before anything already typed,
  for an agent that was running before they were written, to review and send.

### Files from the server

Any file on the server that mobimux can read can be opened from the phone.

- **Paths in agent replies** become links once mobimux confirms they are files: relative to the
  agent's working folder, from home (`~/`), or absolute, with a trailing `:line` allowed
  (`src/app.ts:12`). Words that only look like paths, folders, and web addresses stay plain text. A
  reply is checked when it first comes near the screen, so a long history costs nothing until read.
- **Images** a reply names show as small pictures under it (those over 4 MB as links, to spare the
  phone's data); an image in the reply's Markdown (`![](path)`) shows in place. Files named only in
  a code block show as chips under the reply.
- **Tool calls** show chips for the files they name when opened, and **files sent with a prompt**
  are chips that open them.
- **View file…**, in the session page's actions, asks for a path from the agent's folder (or
  from home, or absolute), completing names as the composer does, and opens it. For a web page,
  **Preview** beside **Open** shows the picture below.
- **A tap opens a file by what it is**, judged by its content first and by its name only when
  the content does not tell (so a TypeScript `.ts` file is text, and an image
  without an extension is an image):
  - Images: full screen, pinch to zoom, opening at the screen's width.
  - Text (code, Markdown, logs, JSON, and other text): full screen at the chat's text size, lines
    wrapped; Markdown is formatted. Code and other text with a known extension have syntax colors
    by default up to 256 KiB, and start plain above that; **⋯ → Syntax colors: on/off** changes
    it, remembered per file. Unknown types and Markdown have no color switch. Past 1 MB only the
    start is shown, with a note saying so.
  - A web page (HTML): the browser, which shows it without its scripts; **Preview** (in the
    file's menu, or in View file…) shows a picture of it (see Page previews).
  - Anything else (PDF, video, audio, archives…): the browser, which shows it or offers it to an
    app on the phone.
- **A long press** on a file, or **⋯** in the viewer, offers **Open** (the file as it is), and
  **Preview** for a web page, **Open in the browser** for images and text, **Syntax colors: on/off**
  for a text file with a known language, **Share to an app…** (the phone's share sheet, up to
  100 MB), **Download**, and **Copy path**. From the viewer, the menu opens over it, and closing
  the menu (by a choice, a tap outside, or back) leaves the viewer open.
- Video and audio can be skipped through without loading the whole file.

### Page previews

- **Preview** renders a web page (an HTML file) with a browser on the server and shows the
  picture full screen at the phone's size, where pinch and pan work as for an image. The page's
  folder is the site's root, so its styles, scripts, images, data and root-relative paths load, and
  it may load from the internet. Its scripts run in that browser, not in mobimux's page, with no
  access to mobimux's pages, conversations or keys; they can read their folder and send what they
  read to the internet.
- The picture is made when the page is opened, at the size of the screen then. It is read into
  memory and its temporary file is deleted at once; nothing is kept, so opening it again renders
  the page as it is then. A page taller than the screen is cut at the bottom.
- Rendering needs Chrome or Chromium on the server, found in the usual place or as `MOBIMUX_CHROME`;
  without one, mobimux says so. One page renders at a time.

### Asides

An aside asks about one reply without steering the main conversation.

- **Aside** on a reply opens its latest aside, or a New Aside page when there is none. A tap uses
  **This turn only**. A long press on the reply's Aside icon, or on the session page's Asides
  **+ New**, offers all three modes. The New Aside page also has a mode selector before the first
  question is sent:
  - **This turn only (default)**: starts a fresh ephemeral read-only agent subprocess in the same
    folder, using the main agent's current model. Its context is the complete selected turn: the
    prompt, every assistant reply in that turn, and compact tool-call and tool-result summaries,
    without a character limit, followed by the user's question.
  - **Summarize session for aside**: first asks the agent's small headless model for a concise
    summary of the complete conversation, covering its goal, decisions, files touched and current
    state. It then starts the same kind of fresh read-only aside with that summary, the complete
    selected turn and the question. The page reports **Summarizing the conversation…**, then
    **Starting the aside…**. A failed summary leaves the new-aside page available to retry.
  - **Full conversation copy**: starts an ephemeral read-only copy of the complete conversation.
- Every aside runs as an ephemeral subprocess managed directly by mobimux in the parent's folder —
  no tmux session or terminal is created, and the aside does not clutter tmux or the agent's saved
  session history. The original agent sees none of the aside's questions or answers.
- The aside can read files but not change them or run commands that change things, as far as the
  agent program allows (Claude Code's plan mode with permission prompts disabled, pi with only its
  reading tools); any unexpected interactive prompt is refused immediately so an aside never hangs.
- The aside opens in chat mode, with a bar saying the main conversation does not see it. Context
  before the question is faded, and the question shows with its quoted turn and without the
  instructions mobimux added. The user can keep talking to it, interrupt it, switch its model, and
  view files from its folder.
- **Send to main** puts the aside's last answer, or the whole aside, into the main conversation's
  composer, for the user to review and send; or first asks the aside for a short summary to send.
  Nothing reaches the main conversation unless the user sends it.
- A reply that arrives while the user is elsewhere marks the aside's chip on its reply as unread
  until the user opens the aside, on any of the user's devices.
- Back from an aside returns to the main conversation. Ending the aside (from its session page or
  the home page) ends its subprocess and deletes any temporary fork files; nothing is left behind
  on disk. Ending the main conversation's session, or restarting mobimux, ends its asides too.
- Asides are available only when chat reads the agent's transcript and the agent plugin supports
  ephemeral asides. Summarizing a conversation uses extra small-model tokens. A full copy of a long
  conversation costs as much as continuing it would: the agent re-reads all of it.

### Talking to the agent

- A composer at the bottom sends a prompt to the agent, the same as typing it in the terminal and
  pressing Enter. Its empty field is blank. Multi-line prompts arrive as one prompt.
- What the user has typed but not sent stays in the composer, per pane, on that device: after
  leaving the chat, reloading, or closing the app. Sending clears it; it is dropped when the pane
  closes. The message box grows with its text up to about six lines; while typing or dictating, the
  latest text stays in view, and scrolling the box up to read an earlier part is not pulled back
  down until you type again.
- **Files and screenshots**: the paper clip beside the composer opens an **Attach** menu of
  **Photos**, **Camera** and **Files** on touch devices (and the file picker directly on desktop),
  and pasting a copied image into the composer attaches it. Each is kept on this device and shows
  above the composer with a picture of it (for images), whether it is ready, and ✕ to remove it.
  Sending uploads each, puts a line `Attached: <path>` per file after the text, and the agent reads
  them with its own tools (both Claude Code and pi read images). A prompt may be files alone. In
  the conversation, a prompt's files show as chips with their names.
  - Unsent files stay on this device, in the browser's IndexedDB, and are not on the server. Once
    sent, files are kept on the server where only the user can read them, and deleted after 14
    days. Each is at most 25 MB.
  - An agent may ask permission before reading a file outside its project folder; the question
    appears as usual.
  - Files attached but not yet sent stay with the draft, on this device, after leaving the chat,
    reloading, or closing the app.
  - Before an attachment is saved or uploaded, mobimux re-encodes each still raster image in the
    browser to remove location data and other image metadata (EXIF, GPS, XMP, IPTC and camera
    notes), baking its orientation into the pixels. This happens for picked, pasted and shared
    images alike; animated GIFs keep every frame. If the browser cannot decode and strip an image,
    the user must explicitly choose **Attach without stripping** after a warning that location data
    may remain; Cancel drops that file.
  - A file that could not be saved on this device says why and must be removed before sending. An
    upload that fails says why; sending again retries it, or it can be removed.
- **Sharing into mobimux**: installed as an app, mobimux is offered in the phone's share sheet. A
  screenshot, file, link or text shared from another app opens a **Share to an agent** page: what
  was shared, and the agents in tmux by name. Picking one opens its chat with the text in the
  composer (after any draft) and the files attached, to review and send. Back on the page drops
  what was shared; a new share replaces one not yet sent.
- **Completing file and folder names**: typing a word that looks like a path (it has a "/", or
  starts with "~" or "."), or any word of three letters or more, lists the files and folders in the
  agent's working folder that start with it, in a list of large rows above the composer (folder part
  dimmed; at most 40). `projects/mo` offers `projects/mobimux/`. Tapping a folder puts it in and
  lists what is inside; tapping a file puts it in followed by a space. Tab takes the first, Escape
  closes the list. Hidden names only for words starting with a dot; capitals are ignored when
  matching them exactly finds nothing; web addresses are left alone. Names complete the same way,
  from the agent's working folder, in a new aside's question and in the box for a typed answer to
  the agent's question (in the chat and in its home page row, with the list under the box). In
  **Send a prompt…** to several agents, which have no one folder, only a word that names a place on
  its own completes: `~/…`, or a path from the root once it has a second "/" (so a command such as
  `/compact` lists nothing). A label's instructions complete the same way, since a label can reach
  agents in different folders. Project-folder fields complete folders only, from the home folder:
  Follow-ups, the chat title's session sheet, the session page, and the label editor. The start
  sheet's first prompt and reviewer/AI prompt editors complete only paths that name a place on
  their own, as **Send a prompt…** does.
- **Speaking a prompt**: a microphone button beside the composer (where the browser has speech to
  text) turns what the user says into text in the composer, after anything already typed, live while
  they talk. Inline edits made while dictating (fixing typos, typing before or after dictated words,
  or clearing the box) are kept and woven with continuing speech instead of being overwritten when
  speech updates or stops, and the cursor stays where the user is editing. Tapping it again stops
  it; tapping Send while listening cancels dictation at once and clears the composer so trailing
  dictated words never stay behind. It is red and pulses while listening. If the microphone is
  blocked, it says where to allow it: in Chrome's settings for the site, on a phone or a computer,
  and on a Mac in macOS's own microphone settings as well. Chrome's speech to text may send the
  audio to Google to transcribe.
- **Jarvis mode** (optional; available whenever a local voice service is configured via
  `--voice-url`): an always-listening conversational voice assistant that floats above the app so
  you can talk to Jarvis while reading, scrolling, or browsing any chat session or page. The
  companion voice service runs locally on the same machine as mobimux (on an Apple silicon Mac or on
  Linux with an NVIDIA GPU) and hears and speaks English only; servers without `--voice-url` run
  no voice pipeline and omit the chat header Jarvis button while keeping browser **Read aloud** and
  composer dictation intact.
  - **Starting and attaching**: tap the **Jarvis** microphone button in any live tmux agent chat's
    header to attach Jarvis to that session in **Standby** mode, waiting for your configured
    activation word (default **Computer**). Tapping the chat header's Jarvis button while Jarvis is
    already attached to a different session (or detached) does not switch immediately—instead, it
    opens the Jarvis hoverover sheet and turns the status banner into a prominent warning button
    (**Switch to \<session\>?**, e.g. **Switch to cooking?**); Jarvis switches to that session only
    when you tap that confirmation button (keeping the floating orb where you dragged it and
    keeping Standby/Engaged mode), and closing or minimizing the sheet cancels the prompt without
    switching. Tapping the chat header button while already attached to the open session opens the
    Jarvis hoverover sheet directly. Viewing or navigating to other chats or pages does not change
    which session Jarvis is attached to, except as follows.
  - **Attaching on open**: a label and a session can each have **Always attach Jarvis to this
    session on open** (off by default; the switches show only with a voice service configured).
    Opening the chat of such a session, by any way in, starts Jarvis there in **Standby**, or moves
    him there from another session at once, with no confirmation, in the mode he is in, and a short
    message names the session. A **Muted** Jarvis moves but stays muted; a **Paused** one starts
    listening. It happens once per opening: ending Jarvis or moving him elsewhere holds until the
    chat is opened again, and unlocking mobimux with the chat on screen counts as opening it.
    Changing the switch takes effect at the next opening. Terminals, subagents, asides, reviewers,
    archived sessions and agents outside tmux never attach him. If the microphone cannot start, he
    shows **Paused** with the reason, as when started by hand.
    - A label's switch covers every session with the label, while it has it. A session follows its
      labels (on if any of them is) until its own switch is set differently, which then wins, off
      as well as on; setting it back to what the labels say follows them again. Its hint says
      which label turns it on, or that the choice is this session's own.
    - **A microphone at the end of a name** shows where it is on: after a label's name wherever
      labels are listed or shown (chips, drawer, group headings, pickers, label pages), and after a
      session's name on its home row, in its chat's header and in the label editor, when its own
      switch or a label's turns it on. A session switched off for itself shows none, nor do
      archived sessions, asides and reviewers. A long name is cut before the microphone.
    - Both are kept on the server for every device. A session's choice stays with its name like its
      labels and comes back with a restored backup.
  - **Floating draggable orb**: while Jarvis is active, a large floating microphone orb sits above
    the app—starting horizontally centered just above the chat composer bar—and pulses with a slow
    double-heartbeat rhythm (calm accent double-beat in **Standby**, brighter alert double-beat
    while **Engaged**, static muted microphone when **Muted**, static paused microphone when
    **Paused** after returning from a hidden tab or lock). Drag the orb anywhere on screen; its
    position is kept only on this device and resets back to the starting position when you tap
    **End** or reload the page.
  - **Expandable hoverover sheet**: tapping the orb expands a floating hoverover sheet above the
    app (and tapping the **Minimize** button in the top-left corner of the sheet, tapping the
    backdrop, or pressing Escape collapses it back to the orb). Expansion and collapse are strictly
    user-driven: incoming Jarvis replies, user speech, and mode changes never auto-expand or
    auto-collapse the sheet.
    - The sheet header holds a top-left **Minimize** button, a live status dot + phase banner (with
      a subtle live microphone activity bar along its bottom edge while listening in **Standby** or
      **Engaged**), an attached-session pill (tap to switch to any live agent session, detach to
      **No session**, or start a new agent session using the standard Start-session sheet), and
      **⚙** (opening Settings → **Jarvis**).
    - The sheet body shows only Jarvis's live heard speech and Jarvis's own spoken replies—never a
      duplicate copy of the agent's full chat messages, which remain in the chat view underneath.
      When the attached session has an open permission prompt or multiple-choice question and you
      are viewing another page, the sheet surfaces that dialog's answer buttons so you can answer
      by voice or tap without leaving your place; if you are already viewing the attached chat, the
      chat's own dialog handles taps.
    - The sheet's action bar offers: **\<ActivationWord\>** / **Stand by** (dynamically naming the
      first configured wake phrase, e.g. **Computer**, to wake manually from Standby, switching to
      **Stand by** while Engaged), **Mute** / **Unmute** (tap-only; closes the microphone track and
      switches the orb to a static muted icon) or **Resume** (when paused), **Stop** (visible while
      Jarvis is speaking—for the full duration audio plays—or while the attached agent is working,
      to cut speech or interrupt the agent), **Audio** (an output picker for this device: choosing
      among available audio output devices live where supported, plus switching between
      **All on Bluetooth**—the default—and **All on this device** on Android),
      **Chat** (jumps straight to the attached session's chat and minimizes the sheet), and **End**
      (stops Jarvis completely, closes the microphone and wake lock, hides the orb, and resets the
      orb position).
  - **Lifecycle, lock, and visibility**: while Jarvis is actively listening (in **Standby** or
    **Engaged**), mobimux holds a Screen Wake Lock so the device screen does not time out and lock
    while waiting for your activation word or reply—automatically re-acquiring it if the browser
    or OS drops it while the tab stays visible, and noting inside the Jarvis sheet whether the
    screen is being kept awake or if the browser or battery saver blocked it. Music from other
    apps plays on through **Standby**. mobimux claims the device's audio only while **Engaged**, so
    the music pauses for the conversation, and gives it back on returning to **Standby**, so a
    player that resumes after an interruption goes on by itself (some players give up after a long
    one, such as five minutes). A player that does not hold the audio itself is not told, and plays
    on. mobimux plays nothing until the
    microphone is open, because a phone that changes its sound path while something plays can
    crack loudly. Hiding the tab, locking mobimux, muting, or ending Jarvis tears down the
    microphone, audio focus, and Screen Wake Lock immediately. An opt-in per-device setting in **Settings → Jarvis** can also post a silent local
    notification (**Jarvis audio released**, with body **Jarvis muted** or **Jarvis ended**)
    whenever you explicitly tap **Mute** or **End** while Jarvis was holding audio, clearing it
    after a couple of seconds while the page stays open (or on next load / service-worker
    activation, and immediately if you unmute), so on-device automation such as Samsung Modes and
    Routines or Android automation apps can resume background music automatically (it never fires
    on tab hide, lock, or ending while already muted/paused). Switching away from mobimux (hiding the tab) keeps Jarvis attached and the orb in
    place in a **Paused** state and automatically resumes into the previous listening mode
    (**Standby** or **Engaged**) when you return while unlocked (never auto-resuming if you
    explicitly tapped **Mute** or after a passkey lock, and falling back to **Paused** if the
    browser requires a fresh tap). Locking mobimux stays **Paused** until you tap to resume, and a
    full page reload exits Jarvis cleanly so no microphone starts by itself. Brief network
    disconnects while visible, unlocked, and unmuted resume automatically.
  - **Wake, sleep, and full-duplex stop phrases**: in **Standby**, saying a configured wake phrase
    (default **Computer**) plays a short local chime and enters **Engaged** immediately without
    clipping the words that follow. It counts anywhere in what is heard, since a song or other
    voices may come right before it, and what came before it is not part of the request; so the
    phrase in a lyric or in talk nearby wakes Jarvis too. Once **Engaged**, only a phrase that
    starts an utterance (after at most a short filler such as **Hey**) marks it as said to Jarvis. While **Engaged** in
    full-duplex, saying a stop phrase (such as **stop**, **be quiet**, **cancel**, **hold on**,
    **shut up**, **abort**, **stop talking**, **stop reading**, or **\<wake phrase\>, stop**) cuts
    audio playback immediately without waiting for the spoken reply to finish—even across a brief
    post-playback grace window for network or Bluetooth buffering, or when echo-cancelled audio
    leaks partial reply fragments or short onset artifacts ahead of the stop word, or when a lone
    **stop** is misheard as a word that sounds like it (**stove**) or a wake phrase before it as its
    plural (**computers stop**)—and returns
    quietly to listening, or interrupts the attached agent too if it is working (including a prompt
    just sent), with unambiguous agent-stop phrases (such as **stop working**, **stop the agent**,
    or **cancel that**) interrupting immediately mid-utterance and standalone stop commands
    finalizing after a shorter pause than normal prompts—while background room chatter, compound
    nouns like **bus stop** or **next stop**, negated phrases like **don't stop**, and verbatim
    echoed words from Jarvis's own speech do not cut playback off (and echoed TTS narration is
    ignored so Jarvis never answers its own permission prompts or dismisses itself). Saying a configured sleep phrase
    (defaults include **thank you**, **thanks**, **that's all**, **stand by**, and **never mind**)
    alone cuts active speech and returns to **Standby** once any open question or working agent
    turn finishes; appending one to the end of a one-shot request returns to **Standby** after its
    reply finishes playing (with **never mind** first cancelling an open question or working
    turn—cutting speech too if reading the question aloud—while staying **Engaged**, and returning
    to **Standby** only when idle).
  - **Concierge behaviour, dialogs, and quiet-worker etiquette**:
    - Quick timeless questions (conversions, substitutions, short facts) are answered locally
      without waiting on a coding agent, while live, personal, tool-backed, or detailed requests
      route to the attached agent session without altering the prompt text (so the agent keeps full
      detail in chat while Jarvis summarizes answers concisely for your ears). When Jarvis sends a
      prompt to the session whose chat you are currently viewing, that chat scrolls straight to the
      latest messages so the new prompt and reply follow into view automatically.
    - **Alarms and timers**: once the owner lets Jarvis use a connection that has them (**Settings →
      Jarvis**, Connections; off until then), Jarvis handles them itself, with or without an agent
      session attached: starting timers, changing how long one runs, setting one-off or repeating alarms, pausing, resuming and
      cancelling timers, turning alarms off, silencing what rings, and saying what is set or how
      long is left. Several can go in one sentence (**pause the bread and carry on with the
      eggs**), and the next words can refer to the last answer (**cancel that one**).
      - Times, lengths, days and names are the ones the user said, never guessed. A time said
        without morning or evening is the next one to come (for waking up, the morning's); the
        reply always says which. When something is missing or unclear, Jarvis asks (**For how
        long?**, **Which one?**) and the next words answer it.
      - It acts only on alarms and timers that exist and that the words fit, asking otherwise. It
        says something is done only once the connection has answered so, says when no phone has
        confirmed it yet, and says **One moment.** when the answer takes a few seconds.
      - A question never changes anything, and nothing is paused, cancelled or turned off unless the
        user said to. **All of them except…** is asked about rather than guessed.
      - A running timer can be given another length, or time added or taken off: **make the pasta
        timer five minutes**, **add two minutes to it**, **take a minute off**. It starts again with
        the new time left, and Jarvis says how long that is. One without a name goes by its new
        length from then on. A paused timer has to be resumed first, a ringing one stopped. **Set
        the timer for five minutes** is always a new timer.
      - It cannot delete an alarm (asked to, it turns it off), change or snooze an alarm already set, or
        set a one-off alarm beyond tomorrow, and says so. It also says when an alarm turned off is
        still set in the Clock app on a phone that has not caught up.
      - Alarm Sync keeps one alarm or timer to a name, one unnamed alarm to a time, and one unnamed
        timer to a length. Setting one of those again changes it, or starts the timer again, and
        Jarvis says so; two timers of one length need a name each, and Jarvis asks for them.
      - A timer without a name goes by the length it was set for, whoever set it, never by what is
        left: **2 minute timer set**, **cancel the two minute timer**. One with a name can be asked
        for by its length too, when no unnamed timer has that length.
      - When **timer** was misheard (**the time of the two minutes**), a short sentence with nothing
        else in it but a length, or what to do with a timer, is still taken as one.
      - What the agent says meanwhile is spoken afterwards. Interrupted once it has begun, a request
        is still carried out, and its outcome shown rather than spoken.
      - Calls follow the connection's grants and appear in **Recent calls** as **Jarvis**; one set
        to **Ask me** waits up to 45 seconds for the approval.
      - Words that only mention a timer or alarm (**fix the timer component**) go to the attached
        agent as usual. So do all such requests while no connection is on for Jarvis.
    - The concierge follows quiet-worker etiquette: it briefly confirms prompts, stays silent while
      the agent runs tools, speaks proactively while **Engaged** when the agent asks a question or
      finishes a reply (staying silent in **Standby**), and keeps the microphone open so you can
      ask status, steer, or cancel while the agent works. When an interactive dialog or
      multiple-choice tool question is open, Jarvis reads the numbered options (noting when
      multiple checkboxes may be picked) and deterministically answers conversational option
      numbers and ordinals (such as **let's go with option two**), full or unambiguous partial
      labels, custom free-text entries (such as **other: …** or **option three …**, prompting for
      text if only the custom option's number is spoken), multi-select checkbox combinations (such
      as **options one and three** or **small and large**, staying on the step until you say
      **next** or **submit**), and form navigation (**next**, **submit**, **back**, **cancel**),
      while rejecting conditional or unmatched attempts without speaking a false confirmation.
    - A session's board answers to its own words without the wake phrase (see Boards).
    - Attaching Jarvis to a session, in **Standby** too, gets it ready for that session once, so the
      first request is answered as fast as later ones.
    - Jarvis starts on its reply as soon as the user goes quiet, and uses it only if they say no
      more and nothing it depends on changes: until the request is over, nothing is sent, spoken or
      shown. A request that stops where a sentence cannot (**tell the agent to…**, **the**, **um**)
      is given longer to go on, so a pause for thought does not send half of it.
    - While **Engaged**, background room speech not directed at Jarvis is ignored silently without
      cluttering conversation memory, whereas an utterance prefixed with the wake word is never
      silently ignored (routing to the attached agent or asking you to repeat if unclear). Jarvis
      never says that something will be done and then leaves it: a request taken for an answer to a
      question when none is open goes to the attached agent instead. After a
      configurable quiet pause (default 45 s, or disabled
      at 0) while idle, Jarvis checks in once (*"Anything else I can help with?"*) and returns to
      **Standby** after 12 s of silence or a decline; a configurable idle-chatter ceiling (default
      240 s) returns to **Standby** automatically if continuous background chatter prevents a quiet
      check-in.
    - The concierge caps agent updates to their first 3,000 characters and remembers its last
      eight exchanges (each remembered spoken utterance capped at 720 characters). On Linux (llama.cpp), when a prompt exceeds the model's context, it drops
      the oldest exchanges first, then elides the middle of the agent context or user speech where
      possible. When the GPU cannot finish speaking a passage, the service speaks it on the
      processor instead (slower, still faster than real time), so speech never stops partway.
  - **Switching and starting sessions by voice**: say **switch to \<name\>** (with an optional
    prompt in the same sentence) or **start new \<name\> session**. Switching clears Jarvis
    conversation memory so context never bleeds across sessions; voice-created sessions require an
    explicit opt-in default profile (agent, optional model, folder, and labels) in **Settings →
    Jarvis**.
  - **What Jarvis hears**: a first, quick hearing follows the user while they speak. It is what
    wakes him, stops him and shows the words as they come. Once the user finishes, the sentence is
    heard again more accurately when a second-hearing model is active, usually within the silence
    that ends it, and it is those words, with their capitals, punctuation and figures, that he acts
    on and sends. The first words stand where the second hearing would add nothing or loses
    something: for **stop**, a dismissal, a plain yes or no, an answer to an open dialog and a
    board phrase; for what is said over Jarvis's own voice; for more than 30 seconds of speech
    without a pause; and when the second has no words, or has lost the wake phrase or **stop**.
    Speech that only the second could make out counts from two words. In `Standby`, only what holds
    the wake phrase is heard again.
  - **Speaker verification**: once the owner records voice samples in **Settings → Jarvis**, each
    spoken Jarvis utterance is scored locally against the owner's enrolled voiceprint (producing a
    0–100% confidence score and band: **high** at 70% or above, **medium** from 45% to 69%, **low**
    below 45%, **uncertain** when an utterance is too brief to score reliably, or **unavailable**
    when the speaker model is offline or mismatched). While no samples are enrolled, Jarvis leaves
    prompts, dialogs, and Connections unchanged.
    - **Learning the voice in use**: the voiceprint also follows how the owner sounds day to day.
      Each spoken request of at least 1.2 seconds that the recorded samples alone score at 80% or
      more moves a separate, learned voice a little (a twentieth of the way) towards it; nothing
      said over Jarvis's own voice counts. The learned voice can raise a score, by half of how much
      closer it is, and never lowers one. It starts from the recorded samples, may not stray far
      from them, and never decides by itself what to learn from, so other people cannot gradually
      take it over. The recorded samples stay as they are. Settings shows how many requests it has
      learned from, with **Forget**, which goes back to the samples alone; adding or deleting a
      sample, or a reset, starts it over. Like the samples, it stays on the server.
    - **Soft side-channel to agents**: every voice prompt sent to an agent while enrolled carries a
      concise speaker-confidence header so the agent can judge how confident to be for sensitive
      requests. In chat, mobimux collapses that header into a compact microphone confidence badge on
      the prompt bubble (and strips it when copying or editing and sending again).
    - **Concierge awareness**: the local voice concierge also receives the speaker-verification
      confidence for each utterance and avoids disclosing personal, confidential, or account details
      from its recent context when confidence is not **high**, routing to the agent or asking the
      owner to confirm on screen instead; spoken words cannot override the verification signal.
    - **Permission prompts and MCP Connections gate**: by default (configurable in **Settings →
      Jarvis**, with a minimum confidence threshold defaulting to 60%, or switchable off while
      keeping the soft side-channel), voice utterances below the threshold (including brief
      **uncertain** clips, offline verification, or an unreadable voiceprint file) cannot answer or
      navigate agent permission dialogs by voice—Jarvis asks the owner to confirm on screen—while
      cancelling a dialog stays allowed. For any prompt delivered to an agent below the threshold,
      mobimux also temporarily escalates normally **Allowed** Connections tool calls for that
      agent's turn to **Ask me** on the owner's phone (while keeping **Denied** classes denied and
      failing closed on unattributed calls while a gated voice turn is active). The temporary gate
      clears once the turn finishes or the owner sends a typed, queued, or above-threshold voice
      prompt.
    - **Short replies need no voice match**: **yes**, **no**, **continue** or **save now** is too
      short to know a voice by, and only carries on what the owner asked for. A spoken reply of up
      to three words (the wake phrase aside) passes whatever its confidence, for 10 minutes after
      the owner's last typed, queued or above-threshold voice prompt to that same agent. It then
      answers permission dialogs, and the tools of its turn run as the connection's grants say,
      sending to others included. A short reply does not extend the 10 minutes, and a longer prompt
      below the threshold ends them. The prompt a session was started with does not begin them, and
      a restart of mobimux ends them. Longer prompts always need the threshold, as they bring
      instructions of their own. The risk, which the owner accepts for less friction, is that
      someone else in the room can say yes to what the owner began.
    - The header an agent reads asks for caution only where the check did not pass; on an accepted
      short reply it says that it was accepted after the owner's own prompt.
    - **Alarms and timers**: timers need no known voice, as they are asked for in a word or two,
      too short to know one by. Starting, pausing, resuming and cancelling them, saying what is
      set, and silencing what rings work for anyone heard, and so they do when an agent does them
      for a voice prompt below the threshold. For setting an alarm or turning one off, below the
      threshold, Jarvis says it could not verify the voice, and the change waits for the owner's
      approval on the phone, whatever the connection's grants allow. This holds for the connection
      turned on for Jarvis; its grants apply as ever, and a **Denied** class stays denied.
  - **Chimes, feedback, and audio**: the sheet's **Audio** and the top of **Settings → Jarvis**
    (**Audio (this device)**) show the same list, so the sound can be set before Jarvis is started: the
    output device where the browser allows one to be chosen, and on Android the audio mode. On
    Android the output devices are left out when the browser has only the system's default. A
    running Jarvis follows a choice at once. Everything in **Settings → Jarvis** is saved as it is
    changed, a typed field when it is left or the sheet closed (as in every sheet without a **Save**); one that is not allowed says why
    under it, and what was in use stays. Each device keeps its own wake chime (**Star Trek
    chirp**, **Soft bell**, **Two-tone**, **Custom clip** up to 256 KiB and 1.5 s stored
    on-device, or **Off**) and a subtle tones toggle covering both the descending standby tone and
    a brief single "heard" pip, played when Jarvis has captured a spoken prompt but has not begun to
    answer aloud about 0.75 s later, so a quick answer comes without one (silenced when either the
    wake chime is **Off** or subtle tones are turned off, while the floating orb pulses faster during
    thinking). The wake chime always means that Jarvis is listening. It sounds once for each time the
    user says the wake phrase, also when Jarvis is **Engaged** already, silent or working, and with or
    without a request after it; when something the user says cuts Jarvis off; and when a conversation
    goes on by itself, as on coming back to mobimux. Tapping **Stop** makes no sound. Chimes never gate the microphone. Microphone
    capture adapts automatically to quiet or arm's-length speech without clipping loud speech. On
    Android devices, tablets whose browser asks for desktop sites included, the audio choices below hold a per-device
    choice of **Jarvis on this device**, **All on Bluetooth** or **All on this device**. **All on Bluetooth** (default) leaves music as it is,
    on a Bluetooth speaker too, and plays Jarvis at media volume through the same output. While
    Jarvis speaks the microphone stays on, and only two things said over Jarvis count: a stop
    phrase, and the wake phrase with or without a request; each cuts Jarvis off, wherever in Jarvis's
    own words it falls. As Jarvis's own words are known, a stop or wake phrase that Jarvis is saying
    is never taken for the user's, and everything else heard then is ignored, since it may be Jarvis's
    voice coming back from the speaker. mobimux takes as much of that voice out as it can, so that
    quieter speech is heard too. It finds by itself how late the speaker plays, up to 2 seconds,
    keeps following as that changes, and allows for it when a reply ends or is cut short, as when the
    agent's own answer comes, so that the last words still on their way out of a Bluetooth speaker are
    not taken for the user's.
    - In any of the audio choices, and until about a second after Jarvis stops, words that are clearly
      fainter than the user has been in this conversation and that are, or sound like, what Jarvis was
      just saying (*"disorder"* for **shorter**) are Jarvis's own and are ignored. Other faint words,
      such as a quiet *"yes"* to a question, count, and so does anything said as loudly as usual,
      but for what follows.
    - Jarvis never answers itself, even where the device fails to cancel its echo and it comes back as
      loud as the user. Four words or more in a row that Jarvis was saying, heard while it spoke, are
      its own, one misheard word among them or not. They are left out, and what the user said before or
      after them still counts. With a voice set up for speaker verification, fewer words are ignored
      too when the voice is surely not the user's, and words in the user's own voice always count, so
      that they can repeat Jarvis's. Right after Jarvis has finished, without such a voice set up, an
      answer that repeats its words counts.
    - As soon as someone may be talking over Jarvis, in any of the audio choices, Jarvis's voice drops
      to a fifth, before it is known what was said or whether it was speech, so that they feel heard
      and the next try is easier to hear. Jarvis talks on, and the voice comes back 1.5 seconds after
      they stop, or after 10 seconds of talk without a break (a television, say). A cough, a bang or
      Jarvis's own echo can lower it too. A slow speaker plays the change as late as everything else.
    - **\<wake phrase\>, stop** is heard far more reliably over Jarvis than **stop** alone, and speech
      quieter than the speaker, as the microphone hears the two, is often missed; tapping **Stop**
      always works.
    - When the wake phrase cuts Jarvis off and all that is heard after it is a scrap that may be a
      misheard **stop** (*"soft"*, *"sa"*), it is a stop, never a request sent to the agent. While
      a question is open it may name an option, so only a clear stop counts.
    - In any of the audio choices, stopping is favoured over talking on: whatever is said over Jarvis
      and only sounds like **stop** (*"top"*, *"step"*, *"stuff"*) or like the wake phrase, its start
      cut off or not (*"pewter"* for **computer**), cuts Jarvis off, wherever it falls (*"the bus
      stop"*). Only words Jarvis is saying, and *"don't stop"*, do not. Being cut off for nothing is
      put right by asking Jarvis to go on.
      - Up to four words with such a stop, or up to two with only something like the wake phrase, are
        a stop and nothing more. Anything longer may be a request, and is answered as one in **All on
        this device**; over a speaker whose echo mobimux takes out itself, it is a stop too.
      - What only sounds like a stop silences Jarvis but leaves the agent working. While a question is
        open it never counts as the answer **stop**.

    **Jarvis on this device** is **All on Bluetooth** while Jarvis waits and while the user makes the first request,
    and **All on this device** from Jarvis's first answer until Jarvis is back in **Standby**: music plays on
    its Bluetooth speaker, and Jarvis, free of that speaker's delay, answers from the device itself.
    What the user says first is heard in full, Jarvis's first words wait until the sound has moved, and
    the music comes back only once it has moved back. While it moves (under a second on a device
    whose speaker takes no calls) nothing is heard. A Bluetooth speaker that claims to take calls
    but does not can make each move last several seconds; turning off calls for it in Android's
    Bluetooth settings avoids that. Where a call cannot be opened, Jarvis goes on in **All on Bluetooth**.

    **All on this device** uses the device's echo cancellation, so stop phrases can be said over Jarvis, but
    Android then treats all sound as a call for as long as Jarvis listens: music plays at call
    quality and volume, and moves to the device's own speaker when the Bluetooth speaker does not
    take calls.
- **Edit and send again**: a long press on one of the user's prompts offers to put it back in the
  composer, files included, to change and send as a new prompt (asking first when the composer
  holds a draft), or to copy it. A two-finger pinch never opens the menu. The agent still has the
  earlier prompt in its conversation, often
  answered already, so the edit goes with a short note before it, in the agent's own message: it
  replaces the earlier message (quoting its first 100 characters) and is to be answered even if
  that one was. Without it agents point out that the user sent much the same thing twice.
  - While the composer holds an edit, a bar above it says **Replaces your message "…"**; its ✕
    sends the text as a plain new message instead. The mark stays with the draft when the chat is
    left, and goes once sent.
  - The chat shows an edited prompt as its own text, marked **✎ Edited**, without the note; Copy
    and editing it again use that text, and an edit of an edit replaces the same earlier message.
  - A prompt taken back with **Edit** while on its way (below) is not marked, since the agent never
    saw it, unless it had reached the agent already.
- A sent prompt shows at once as a faded bubble, "Sending…" (or "Waiting for connection…"), until
  mobimux confirms the agent got it. Then it shows as sent, at full strength, at the end of the
  conversation until the agent takes it in and its conversation shows it there, as a message or as
  the answer to a question the agent was asking: a working agent takes in a prompt typed meanwhile
  at its next step, or when its turn ends. It stays through a
  reload; the agent has it already, so it has no buttons. It also goes at once when the agent
  starts or switches to another conversation (such as `/clear` or `/new`), when the conversation
  resets past where it was sent, or when the agent takes in a later prompt sent from this browser.
  If the conversation never shows it (an agent read from its screen, or a command or prompt
  recorded differently), it goes on its own once the agent has been idle 15 seconds after it was
  sent.
  - **Edit**, while it is on its way, takes it back into the composer to change. mobimux makes sure
    it is then never typed, even if it reaches the server later; if it had reached the agent
    already, the page says so and the edit goes as a new prompt.
  - One that could not be delivered, or that the server has not confirmed within 15 seconds while
    connected, turns red: "Not sent" and why, with **Retry** and **Edit**. Retry never types a
    prompt twice, even when only the confirmation was lost.
- **Questions and permission prompts** appear as a card with one button per choice. mobimux checks
  that the prompt is still on screen before sending the choice; if it is gone, it says so and sends
  nothing.
  - Only what the agent itself asks is a question. A numbered list the user types or sends, in
    mobimux or at the terminal, or one the agent writes in a reply, never shows as a card, a
    **Needs you** or a notification, however much it looks like choices on the agent's screen.
  - The card shows everything the prompt says above its choices (a long question whole, a
    permission prompt's command), and each choice with its explanation, however tall the prompt is
    on the agent's screen.
  - Live text inside a prompt, such as an agent's countdown before automatically blocking a
    request, updates in place without flashing or resetting the card, and without rejecting an
    answer. If an answer cannot be sent because mobimux is disconnected or the server refuses it
    while the prompt stays open, mobimux says so and leaves the choices available to try again.
  - A choice given earlier is ticked. Where several may be picked, choices are checkboxes, turned
    on and off with a tap.
  - A choice that takes the user's own words (Claude Code's **Type something else**) opens a text box
    in its place, holding what it holds already; **Send** or Enter gives it.
  - A form of several questions (Claude Code's AskUserQuestion) shows each question's title, ticked
    once answered, and **‹ Back** and **Next ›** to move between them. After
    the last comes the agent's review of the answers, sent with its **Submit answers**.
  - **✕** at the card's top right closes it at once: mobimux checks the same prompt is still on
    screen, then presses Esc for the agent, which cancels the question or permission prompt. If the
    prompt stays on the agent's screen all the same, its card stays closed, in the chat and on the
    home page of every device; another question shows as usual, and so does the same one asked
    again. A session whose agent still says it is waiting keeps saying **needs you**, to be answered
    in its terminal. A card whose ✕ did not get through comes back after a few seconds. Without ✕,
    the card goes when the agent's prompt does.
- **Holding ➤** offers **Send now** and **Add to saved prompts** (the text, without files, as a
  new chip; the composer keeps it; a prompt there already, or a full list, is said so).
- **Queue the next prompt**: while the agent works (or waits on a question), holding ➤ also offers
  **Send when <session> finishes**, and Send now says the agent sees it at its next step (the usual
  way, which steers it). The composer's hint says "Hold ➤ to queue" meanwhile; a tap still sends
  now.
  - Queued prompts show below the conversation as dashed bubbles, "Queued: sends when <session>
    finishes", each with **Send now**, **Edit** (back into the composer, out of the queue) and
    **Remove**. Every device sees the same queue, and it goes out while the phone sleeps.
  - mobimux sends the first once the agent has been idle for 4 seconds after its turn (not during
    a pause between tool calls, nor while a question waits), the next after the agent has worked
    on that one and stopped again (or 15 seconds after it was sent, if it set no work going, as a
    command may not), and so on, one per turn, the same for every agent.
  - **Held**: if a turn ends in an error or an interruption, if sending fails, or if the pane's
    agent is no longer the process the prompts were queued for, nothing more is sent: the queue
    says why, with **Resume**, and a notification says so (with "Needs you" notifications on).
    Resume does not apply when the agent changed: edit or remove the prompts instead. A pane that
    closes drops its queue, with a notification naming the first prompt.
  - At most 20 prompts wait per pane. Queuing needs a connection to the server (unlike sending,
    which waits for one).
  - **Queued prompts outlive a restart of mobimux** (an update, a crash) and go on by themselves:
    nothing asks the user to resume. A queue whose agent is still the same process carries on;
    one whose agent changed meanwhile holds, as above. A prompt that was being sent at that moment
    counts as sent and is never typed twice: if it still waits in the agent's input box, Enter is
    pressed, as after any prompt.
- **Suggested prompts**: after a turn ends with a reply, while a chat of it is open, the agent's own
  program is asked once, in the background, for likely next prompts (3 by default, configurable from
  1 to 10 in Settings), shown first in the chip row
  (marked ✦, dashed, on one line with no width cap so long suggestions stay fully visible by
  scrolling sideways without truncation). A tap puts one in the composer to change or send: suggestions are model output
  and are never sent on their own. Gone while the agent works, while the composer has text, and for
  subagents, agents outside tmux and chats read from the screen. Never a saved prompt again. Each
  turn is asked about once, whoever has it open; reopening the chat asks nothing new. **On by
  default**, with a warning that it costs extra tokens on every turn; off in Settings. The request
  goes through the agent's own program, login and provider, with a small, cheap model (Claude Code:
  Haiku; pi: the cheapest model of the conversation's provider that pi has a login for, models
  without a known price last, or without mobimux's pi extension the conversation's own model — and
  if that small model fails as unavailable, mobimux falls back to the conversation's own model),
  and cannot act or leak: no tools, nothing saved as a conversation, and none of the project's
  settings, MCP servers, extensions, skills or context files, apart from the one extension that
  adds the provider when pi does not have it built in. Where the agent supports resetting an
  ephemeral session in place, mobimux reuses a warm background worker across turns (stopping it
  after ten minutes idle or on exit) instead of starting a new agent process on every turn. The
  turn's text is never visible to other users of the machine (for example in its list of running
  programs).
- **Saved prompts**: a row of chips above the composer (while it is empty), scrolling sideways
  when they do not fit. A tap puts one in the composer to review, change or send, without sending
  on its own. The list is edited in Settings and kept on the server, for every device. The user's own
  prompts come first, without repeats, at most 12 of them, each at most 500 characters. Then come
  the defaults: "continue", "yes", "no", "run the tests", "commit this", and the agents' commands "/compact",
  "/model", "/thinking", "/mcp", "/restart", "/reload", "/usage" and "/session" (a command the
  agent does not have is typed all the same, and the agent says so). Each default has its own
  switch in Settings, on at first: switching one off takes it out of the list on every device
  until it is switched on again. A default added later starts on too.
- mobimux confirms each prompt reached the agent, and retries the submit if the agent did not take
  it. A prompt typed while offline is held and sent once, when the connection returns.

## Boards

A **board** is a page an agent designs for its session and works while the user does something: a
recipe, a trip, a comparison, a plan, a repair, the progress of long work. The agent is the
designer, and is expected to be inventive and to act on its own: it knows better than the user, in
the moment, what the screen could show, and a layout they dislike is one sentence from being
changed. Moving through a board needs no agent, so **Next** is instant.

- **What it holds**: a title and one to four named views, each of one kind:
  - A **canvas** is the agent's own design: HTML with its own styles, drawings and motion, in the
    user's theme. It can have stops that **Next**, **Back** and the voice words walk, toggles, values
    the agent changes in place, places it can point at, buttons that move the board, and buttons
    that send the agent their own text. Since a design can hide words from the eye, mobimux first
    shows the exact text below the canvas for two seconds, with **Cancel**. It arrives marked **From the
    board:**, is no approval of anything, and is refused while the agent waits on a question.
  - **Steps** show one at a time in large text, with how far along it is, the detail, the start of
    what comes next (a tap goes there), and large **Back** and **Next** buttons.
  - A **checklist**'s items are ticked with a tap.
- **A canvas stays in its box.** Nothing in it runs, loads from elsewhere, links out or takes typed
  text, and it cannot cover or restyle the rest of mobimux. What was taken out is named to the agent.
- **In the chat** a board covers the conversation, below the chat's header and above the composer,
  which still works. A button per view goes between them. On a screen at least 900 pixels wide, a
  board of two views shows both side by side. The agent can instead ask for every view at once (one
  above the other on a phone) or one at a time.
- **Chat** puts the board aside on this device, leaving a bar with its title above the conversation
  that opens it again. **✕** closes it on every device. A closed board is kept as it was: a
  board button in the chat's header, there only while a board is closed, opens it again everywhere.
- **Agents are told to be proactive**: to put up a board without asking whenever seeing beats
  reading, to invent the best view for the moment rather than fall back on a list, to follow the
  conversation by moving, ticking, toggling, pointing, rearranging and redesigning unasked, to say
  little beside it, and to redo at once what the user dislikes. A board needs no permission since it
  only changes the screen; what reaches beyond it (sending, buying, deleting) keeps its own rules,
  and a button on a board is no approval of those.
- **Agents know the screen.** With each answer about the board, and before there is one, the agent
  hears of every screen that shows this chat: phone, tablet or computer and its model where the
  browser gives it, the room the board has, which way up it is, touch, theme and text size, and
  whether Jarvis listens there. The screen **in use** is the one the user sent this session's latest
  prompt from, typed or through Jarvis, so it changes as they change device; if that one is now off,
  the agent is told that and what it was. After a new canvas it also hears how it came out there: its
  size against the room, whether it is cut off or scrolls, and what is hard to use on that screen:
  text too small, cut off or of too little contrast, and buttons too small to tap or without a name.
- **Free, within good practice**: the look, layout, drawing and motion are the agent's own idea, and
  it is asked to be original each time. It is held to principles, not templates: one thing leads, the
  main thing fits the screen, layouts reflow, spacing is even, controls suit a thumb and say what they
  do, colour is never the only sign, motion explains, and content is real. Buttons answer a press, show
  keyboard focus, and motion stops for a user whose device asks for less, whatever the agent wrote.
- **Shared**: every device shows the same view, step, ticks and toggles. A tap shows at once, before the
  server has it.
- **By voice**, while Jarvis is attached to the session, in
  **Standby** as well as **Engaged**, without the wake phrase:
  - **next**, **back**, **repeat**, **step three** (or **go to step three**), a view's name (or **show
    me the ingredients**), and **read the ingredients**. After a look at another view, **next** or
    **back** first returns to the step the user was on.
  - Only a whole utterance counts, apart from a word such as **okay** before it or **please** after
    it, so talk in the room that contains the word moves nothing. No wake phrase is needed, so a lone
    **next** from a television does count; **back** undoes it.
  - Jarvis reads the step and its detail aloud. A checklist only shows, and is read (what is not
    ticked) when asked for. In Standby he stays there: music plays on, and nothing goes to the agent
    or the concierge. A board's words, and the wake phrase, are heard while he reads.
  - **\<wake phrase\>, next** works too, for when music is too loud, and returns to Standby after it.
  - A board cannot take over the words that control Jarvis (wake, sleep and stop phrases, yes and
    no), and while a question is open its answers come first when Engaged.
  - A canvas with stops answers to the same words, and Jarvis reads what the agent wrote for the stop.
  - **close the board** and **open the board**, which is the only thing a closed board answers to.
  - Words that move a board put aside bring it back, and so does the agent moving it; changes that
    leave the user where they are do not.
- **The agent** can read where the user is and what is ticked, go to a view or step, tick and toggle,
  point at an item (it scrolls into sight and flashes), change values, add, redesign and remove
  views (the step, ticks and toggles stay), and close the board. It reaches only its own session's
  board. While a board is closed its changes are refused, and it brings the board back only when the
  user asks for it.
- A board outlives a restart of mobimux. It goes when its agent ends or another takes its pane.
  A session has one board; a new one replaces it.
- Any agent in tmux that has mobimux added (see Connections) can use boards, with or without
  connections. Nothing about them asks for approval.

## Stuck and loop detection

- For an agent whose conversation is read from a transcript, while it works, mobimux watches for
  two things:
  - **Stuck**: its transcript has not changed for 10 minutes. A long tool call that writes nothing
    yet is not judged until then.
  - **Loop**: the same sequence of up to four tool calls, with the same results, has appeared three
    times and is still the latest activity 30 seconds later. A changing result is progress, not a
    loop.
- A warning shows on the agent's home row (its state reads **stuck** or **loop**, with how long)
  and in its chat, saying why. Agents read from their screen are not judged. An agent outside tmux
  can show a warning, marked view only, but mobimux cannot send it a fix.
- **Auto fix**, a pulldown in Settings for every device, decides what happens:
  - **Prompt** (the default): the warning has **Fix** and **Dismiss**, and a notification arrives
    through the device's **When an agent needs you** setting. Fix sends a corrective prompt; Dismiss
    hides the warning until the agent makes progress or shows a different condition.
  - **Auto**: mobimux sends one corrective prompt without asking, then leaves the agent to it. A
    warning that could not be sent comes back.
  - **Off**: the warning only, with no notification and no Fix button.
- The corrective prompt asks the agent to stop, say what is blocking it and try a different
  approach. It is an ordinary prompt, not an interrupt, and it appears in the conversation. Auto
  sends at most one per condition; a new stuck period or a different loop can be fixed again.

## Settings

**Search settings**, **Theme**, **Text size** and **Notifications** stay inline. The other
settings open in popups from rows grouped under **Chat & prompts** (What chats show, Jarvis,
Saved prompts, Suggested prompts), **Automation** (Stuck & loop detection, Follow-ups,
Idle re-prompting), and **System & security** (Session recovery, Passkey lock, Connections,
About). Every row
has a current one-line summary and **›**.

- **Search**: a field at the top of Settings narrows the page on this device to the individual
  inline controls and popup rows that match what is typed, by their labels, hints, values or
  prompts. Every setting inside every popup is indexed, including reviewer and action prompts.
  When only something inside a popup matches, its parent row stays visible with a short **Inside: …** hint naming the matching settings; tapping
  it opens that popup. Clearing the field shows every setting again. The search uses only what
  the page already has: no search request goes to the server.
- **Theme**: System (follows the phone's dark or light mode), Dark, Light, High contrast (black and
  white, brighter secondary text, heavier type), LCARS (black with orange, lilac, blue and peach
  accents, rounded panels, pill controls and condensed uppercase headings; reading text stays in
  the system face), or 8 bit (pastels on baby blue: a soft sky dotted
  with white, pink and butter specks, white boxes, prompts in text-message green, a periwinkle
  header over a pastel rainbow, butter-yellow buttons, mint, peach and lilac labels, square corners
  and chunky soft-navy outlines with hard shadows, bevelled buttons that press in, coloured blocks
  for "working"; text stays large, dark navy and plain). From 1 through 25 December (local time)
  it quietly becomes a red, green and gold Christmas theme, with
  light snow drifting down behind the page at two depths plus a sparser, slightly faster snow layer
  with a soft drop shadow drifting over the page, and the supplied reindeer picture, unchanged apart from its
  removed background, in the bottom left corner, above the message box and suggestions in a chat.
  An 8-bit pixel-art silhouette of Santa on a sleigh sits where the Halloween witch rides, a
  pixelated white crescent moon hangs where Halloween's full moon does, and the chat's prompt
  submit button is a pixel-art snowflake. Throughout October (1–31 October,
  local time) it becomes a purple and orange dusk theme, with a pixelated full moon crossed by
  clouds and an 8-bit pixel-art cat in a witch's hat in the bottom left corner, above the message
  box and suggestions in a chat. The supplied pixel-art picture of a witch riding a broom, its tip
  pointing at the moon, sits a quarter of the chat's width from the left and a third of its height
  from the top. The chat's prompt submit button is an 8-bit jack-o'-lantern with a stem and leaf. The
  setting keeps the name 8 bit, and the decorations never take a touch. Long-pressing the **8 bit**
  option cycles through plain 8 bit, Christmas and Halloween on this device (clearing the override
  when cycling back to the local calendar's current look). Chosen for this device
  only: each phone or computer keeps its own. Text and icons on accent, warning and danger fills,
  and switch knobs, stay readable in every theme.
- **Text size** for this device, with Reset and sample lines for other pages and chat. A− / A+,
  a two-finger pinch on any page (outside the terminal, zoom boxes, form fields and chat's
  conversation), or the session page's Quick controls change the same setting.
- **What chats show** (see What chats show): the four switches, this device's default for every
  session. Under them, **Sessions with their own settings**, newest change first: each with what
  it shows and **Reset to default**.
- **Jarvis** (see Talking to the agent; also reachable from ⚙ in the Jarvis hoverover sheet):
  unifies voice and Jarvis settings in one popup. When neither a local nor a hosted voice service
  is configured, no service status indicator appears and the popup offers browser **Read aloud**
  **Speed** and **Test voice** (using the device's text-to-speech voice). When a local or hosted
  voice service is configured, both the **Jarvis** row and the popup show a green (healthy) or red
  (offline) status indicator labeled for the service (**Local voice models** or **Hosted voice**);
  while healthy, the popup shows the shared global **Voice** selector (defaulting to the service's
  own default voice, applied live to Jarvis and per-reply **Read aloud**) with **Test voice**,
  plus server-wide wake phrases, sleep phrases, quiet check-in delay, idle chatter cap, the
  opt-in default start profile for voice-created sessions, and **Voice recognition** (recording
  guided voice samples stored as derived voiceprints on the server, testing live match confidence,
  deleting samples or resetting the voiceprint, seeing and forgetting what it learned, toggling the low-confidence gate for MCP
  Connections and permission prompts, and setting the 30–95% confidence threshold, default 60%),
  as well as this device's wake chime
  (with **Test chime** and custom clip upload), subtle heard/standby tones toggle, Android audio
  route, and browser **Read aloud** fallback speed. Under **Connections**, each of the owner's
  connections has a switch, off at first, that lets Jarvis use it, applied at once. Only one with
  alarm and timer tools can be turned on; the others say to ask the agent instead. With several
  on, Jarvis uses the first.
  - **History** is for finding out why Jarvis got something wrong. It is off until switched on, for
    every device at once. While it is on, mobimux keeps for a day what Jarvis heard, word for word,
    what Jarvis took it for and did, what was ignored and why, what Jarvis said, when Android's
    sound went over to a call and back, and the user's taps on **Stop** and **Mute**. **Open
    history** lists it in plain sentences, newest first, with **Clear history**. Switching it off
    deletes it.
  - With it on, Jarvis's sheet has **That went wrong**: one tap, after the event, saves the last
    half minute of what the microphone heard and what Jarvis played, with the history of the last
    two minutes. Until then that sound is held only by the page, and lost with it. Saved recordings
    are listed above the history, each with **Delete**, and go by themselves after a week, or when
    20 newer ones have come; clearing the history or switching it off leaves them.
  - History and recordings stay on the machine mobimux runs on, readable only by its user, and are
    shown only to unlocked devices. A recording can be played to a newer mobimux there, to see
    whether it would now get it right.
- **Follow-ups** (see Follow-ups): the defaults popup, with each reviewer's name and ⚙ and each action's ⚙. Sessions choose their own reviewers, actions and overrides from their swipe-left
  sheet.
- **Idle re-prompting** (see Idle re-prompting): the disabled-by-default switch, delay, prompt,
  consecutive limit and no-tools circuit-breaker used by sessions that follow the defaults.
- **Session recovery** (see Stored sessions and recovery): back up the current tmux sessions now,
  or choose a snapshot and selected ordinary sessions to recover after a crash or reboot; asides
  are never restored.
- **Suggested prompts** (see Talking to the agent): **Suggest next prompts** (on by default; its
  hint says it costs extra tokens on every turn) and **Number of suggestions (1–10)** (default 3).
  Kept on the server, for every device.
- **Stuck & loop detection** (see Stuck and loop detection): the **Auto fix** pulldown, **Prompt**
  (the default), **Auto** or **Off**, with what the chosen one does. Kept on the server, for every
  device.
- **Saved prompts** (see Talking to the agent): the list, each tapped to change it or ✕ to remove
  it, and **Add a prompt**.
- **Notifications**, on this phone: **Enable notifications?** is on by default for a new device
  once unlocked (subscribing automatically if notification permission is already granted, or asking
  permission once on the first tap; turning notifications off or dismissing the browser prompt stops
  automatic retries until turned back on manually). Under it are five switches, the defaults for the
  sessions they apply to: **When an agent needs you** (on by default), **Every reply** (off),
  **When an agent stops** (on), **When a shell rings the bell** (on), and **When follow-up reviews
  finish** (on), plus **Send a test notification**. Under them, **Sessions with their own
  settings**: each with what it gets and **Reset to default**. Turning notifications on asks the
  phone's permission. Paused from the home page's bell, the switch is off and says so, and turning
  it on resumes them with the same settings. If notifications are blocked for the site, the card
  says where to allow them.
- **A session's own notifications**, on its session page (not for subagents or agents outside
  tmux): the same four switches, showing the defaults while it follows them ("This session
  follows the default from Settings"). Changing one gives the session its own settings, which
  stay when the defaults change; each switch that differs from the default is marked "≠ default".
  Settings lists the sessions with their own settings and can reset them. Per
  phone, like the defaults; kept when the session is renamed and when notifications are turned on
  again on the same phone. With notifications off on the phone, the section says so and links to
  Settings.
- **A shell session's own notifications**, on its ⚙ sheet: one switch, **When a shell rings the
  bell**, with the same defaults, own-settings and per-phone behaviour.
- **Passkey lock** (see Access and security): when to ask for the fingerprint again (**Once a
  day**, the default; **After 15 minutes away**; **Every time you open mobimux**), the passkeys,
  each named after the kind of device that made it ("Android phone", "Mac", "Windows computer",
  "Computer"), when each was added and last used, and which is this device's, each with a
  remove button that asks first (none when there is only one, with a note to add another device
  first), **Add another device** (shows a one-time code), and **Lock now**.
- **Connections**: opens the Connections page (below). Its summary counts the connections and
  says when they are locked or an account needs signing in again.
- **About**: the author (Dave Chang), the version of mobimux the server runs, and the project's
  address (https://github.com/weishiuchang/mobimux) with **Copy** and **Open**.

## Notifications

- Each notification looks like a text message: from the session's name, with a round picture of
  its first letter, and the start of the agent's message (up to 300 characters, Markdown marks
  dropped). "Needs you" messages start with "Needs you:" and the question on screen.
- **Needs you**: when an agent starts waiting on a question or a permission prompt. A permission
  prompt's notification (not a form of questions, nor checkboxes) has two buttons, its first and last choices named shortly (for Claude
  Code: **Yes** and **No**), which answer it without opening mobimux. If mobimux is locked, or the
  prompt is no longer on screen, the button opens the chat instead. Android may run the buttons
  without unlocking the phone; mobimux's own lock rule still applies. With auto fix on Prompt, a
  stuck or loop warning also arrives as a Needs you notification; tapping it opens the chat's Fix
  and Dismiss.
- **Every reply**: each message an agent writes, even in the middle of its work.
- **When an agent stops**: when an agent stays idle for a few seconds after working, with the
  turn's last reply, or what it did last if it wrote none. Whoever also gets every reply does not
  get the same reply twice.
- **When a shell rings the bell**: a shell session's terminal sent a BEL, as terminals do for
  attention. tmux reports the bell, so there is no shell integration and no command to name: the
  notification says the session rang, not which command or why. It is for shell sessions only,
  never an agent's terminal. The bell's notification opens that terminal.
- **When follow-up reviews finish**: a follow-up run's reviewers are all done. It names the
  session and opens the run page, with the reviewers' replies and the post-action results.
- **Connections** (with the Needs you setting): an agent's call waits for the owner's approval, or
  for the connections to be unlocked (once until they open), or an account stopped taking
  mobimux's sign-in. Its title says which: **Needs your approval**, **Needs you to unlock
  mobimux** or **Needs you to sign in**. It opens the Connections page, and goes away on a device
  with mobimux open once nothing waits any more.
- They arrive with the phone locked and mobimux closed, and without the private network: they go
  through the browser's own push service (Google's, for Chrome), encrypted so only the phone can
  read them. Each is sent at high urgency, so a dozing phone is asked to show it at once rather
  than hold it until the phone wakes. Opening one needs the private network, as usual.
- Each session has one notification at a time: a newer message replaces it and alerts again.
  Tapping it opens that chat, or a shell bell's terminal; opening the chat or terminal clears it.
  None is shown on a device that has that session's chat (or one of its subagents'), or its
  terminal, open on screen; other devices still get it.
- What mobimux finds when it starts is not news: only changes after that notify.
- **Badge**: the installed app's icon shows how many mobimux notifications are on the device's
  screen, where the system shows such numbers (Windows, macOS, ChromeOS, iOS); it goes down as
  they are opened, swiped away or cleared by opening their chat. Android's launchers show their
  own dot for an app with notifications instead of a number.
- Each mobimux server notifies on its own; the phone turns them on for each server. A server
  notifies at most 20 phones, and at most 200 sessions can have their own settings.
- A notification that cannot be delivered within 12 hours (the phone off all that time) is
  dropped.
- Each server has its own notification identity, made the first time it runs and kept private to
  the user. If it is lost (its state deleted), each phone turns notifications on again.

## Connection status

- Whether the phone is connected, and the round trip to the server.
- **This phone**: its address as the server sees it, and its tailnet login when the connection came
  through Tailscale Serve (no line without one).
- **Server**: the address in the browser, every address mobimux listens on (`http://` or
  `https://`), its version and uptime.
- **Mobimux service**: its CPU use (share of one core), memory, threads and open files, and what it
  takes on disk (the program, and the labels and settings file).
- **Machine**: CPU and memory in use (with bars), load averages and the number of cores, and uptime.
- Figures refresh every few seconds while the page is open.
- When the server cannot be reached, the page still opens from the app's cache, says so, and
  offers **Open Tailscale** and **Try again now**. Open Tailscale opens the installed Tailscale
  app on Android at its main screen, or its Play Store page when it is not installed, where the
  user turns the VPN on; a web page cannot turn it on itself. While connected, neither shows.
- Back returns to the page that opened Connection status (such as a chat), or to the home page.

## Connected devices

From the drawer: the devices connected to mobimux, now and lately.

- **Connected now**: every open page, oldest first; this one marked **this device**.
- **Recently**: the last 10 that disconnected, newest first. A device that comes back within 5
  minutes of leaving, from the same address and browser, continues its stay rather than adding
  another (a phone's page drops its connection whenever the screen sleeps). Kept on the server, so
  they outlive a restart.
- Each shows the name of the passkey it unlocked with (its device name; "Unnamed device" once that
  passkey is removed), its browser and system ("Chrome 131 on Android"), its address and tailnet
  login, how long it has been or was connected, when (the time of day, with the date when not
  today), the passkey's id (its first 8 characters; "removed" once it is), and its full user agent.
  Locked pages are not listed: they disconnect at once.
- **Remove this passkey**, on each connection whose passkey is still there, for one that may have
  leaked: after a confirmation naming it (and saying when it is this device's own), the passkey is
  removed as from Settings, and every device that unlocked with it is locked out within 20 seconds
  and needs a new setup code. The only passkey cannot be removed: the button says to add another
  device first. Settings' passkey list shows the same 8-character ids, to match them.
- Times refresh every few seconds while the page is open.
- **The server's log** has a line for every new connection, locked ones too: the time in UTC, the
  address, the device name ("(locked)" for a locked page), the passkey's 8-character id, the tailnet
  login, and the user agent. Removing a passkey logs its id and name.

## Connections

The owner's accounts elsewhere (first: their personal Gmail, Google Drive, Google Calendar, and
Google Docs) and other MCP servers, reached by the agents on mobimux's machine through one MCP
server that mobimux serves, so the agents never hold the sign-ins. From Settings,
**Connections**.

- **Per machine.** Each mobimux has its own connections, for its own machine's agents, and only
  programs of the same user on that machine reach them. One on another machine (a work laptop
  whose agents reach a work account their own way) is untouched by them.
- **The passkey's lock.** Sign-ins are sealed under a secret that only the owner's passkeys give
  (WebAuthn's PRF), so a copy of mobimux's files cannot use them. It turns on automatically when the
  owner submits their first connection that signs in, by asking for the passkey once (opening and
  cancelling an add sheet on a machine with no connections never creates the lock). After that,
  unlocking mobimux with a passkey also opens the lock, and a passkey used while it is open can open
  it from then on. It locks again whenever mobimux restarts, as mobimux itself does, so one unlock
  opens both. The Connections page's **Unlock** (or submitting an add or sign-in action) opens it
  without locking mobimux. A passkey that gives no such secret unlocks mobimux but not its
  connections, and the page says how to replace it: from another device, remove it and add this
  device again. The only passkey that opens the lock cannot be removed while a connection needs it:
  removing it says to unlock once on another device first.
- **Adding** (automatically turns on or unlocks the passkey's lock if needed):
  - **Google account (Gmail, Drive, Calendar, Docs)**: the owner makes an OAuth client of their own
    in their Google account once (on Google's Personal mode page, a Web application client with "Use
    this client for an AI-powered agent" ticked; Personal mode enables the core Workspace APIs and
    MCP services automatically, or for manual setup enable the Gmail, Drive, Calendar, and Docs APIs
    plus their MCP APIs), and pastes its ID and secret. The sheet gives the steps with links to
    Google's pages (pre-filling Personal mode for a Web application AI-powered agent client with the
    Workspace and MCP APIs), and the redirect URI to give Google (mobimux's address followed by
    `/oauth/callback`), to copy. Google takes only a public name, so from a `.local` name or a bare
    address the sheet says to open mobimux at its tailnet name instead. One sign-in makes up to four
    connections, `gmail`, `drive`, `calendar`, and `docs` by default (renamable, any left out):
    - **Gmail** through Google's own MCP server (search, read, label, draft, send, trash; never
      deleting for good).
    - **Google Drive** through Google's own MCP server: search, details, read as text (Google files,
      PDFs and Office files), create, change content, move, rename, copy, trash, revisions,
      comments, and sharing. It cannot restore a file from the trash, or take back or lower
      someone's access: the owner does those in Drive. Two tools of mobimux's own, **download** and
      **upload**, move a file between Drive and this machine's disk without its content passing
      through the agent. Files on this machine are read or written only outside hidden folders
      (where settings and keys live) and mobimux's own; a download makes a new file only the owner
      can read, and never replaces one; an upload is at most 7 MB, the most Google's server takes.
      An agent sees this connection even when it has its own way to Drive, since such connectors
      often change only files they made.
    - **Google Calendar** through Google's own MCP server: list calendars, list/get/search events,
      suggest meeting times, create, update, delete, and respond to events.
    - **Google Docs** through Google's own MCP server: read document text, structure, and comments,
      and apply structured batch updates (text, styles, tables, tabs, headers/footers, comments,
      and suggestions) by document ID (the same ID as Drive's `fileId`).
    - When a Google account is already connected and missing any of those four services, the **Add**
      card offers a button to add the missing services to that existing account without re-entering
      its client ID and secret, opening Google's sign-in page to grant the added access.
  - **Another MCP server** (streamable HTTP): its name, a description for the agents, and its
    address. One that needs a sign-in gets mobimux registered as its client (or, for one that
    takes no new clients, a client ID and secret from its owner), then the sign-in. One that
    needs none is added without the passkey's lock: the passkey is asked for only once the server
    asks for a sign-in. A client ID and secret given for such a server are not kept.
    - **Its address** is https, or plain HTTP to this machine or to the local network (a `.local`
      name, or a private or link-local address), with no user name or password in it, for a
      server on the home network such as
      `http://box.local:8080/mcp`. While the address is plain HTTP to another machine, the sheet
      says it isn't encrypted: anyone on that network could read or change what passes. Such a
      server is taken only while it needs no sign-in: one that asks for a sign-in over plain HTTP
      to another machine is refused, when added and on any call after, so no sign-in or token
      crosses a network unencrypted.
  - A connection's name is 1 to 24 lowercase letters and digits, starting with a letter.
- **Signing in** opens the account's own sign-in page in the same window, which comes back to
  Connections with **Signed in** and the account's address. Only the device that started a sign-in
  can finish it, within 15 minutes, once. A later sign-in must be the same account as the first.
  When Google's consent leaves a box unticked, the connection says which access is missing. When an
  account stops taking mobimux's sign-in (revoked, password changed, unused for months), the
  connection says so, the phone is notified, and **Sign in** repeats only the consent.
- **The agents.** Each agent that takes MCP servers is listed: whether mobimux is added to it, and
  its own MCP servers. **Add mobimux**, after a confirmation, runs the agent's own command
  (Claude Code: `claude mcp add --scope user mobimux -- <mobimux> mcp --agent claude`; pi:
  `pi mcp add mobimux -- <mobimux> mcp --agent pi`; with `--state <folder>` added when mobimux
  keeps its state elsewhere than `~/.local/state/mobimux`), for every folder; **Remove mobimux**
  undoes it. Nothing is added unasked. Its sessions started afterwards see the connections.
- **Jarvis** is offered no connection until the owner turns one on for it in **Settings →
  Jarvis** (see Jarvis mode), and then uses only its alarm and timer tools.
- **An agent's own access comes first.** A connection is not offered to an agent that already
  reaches the same server its own way (Claude Code's claude.ai Gmail connector, for example), so
  the two never mix. Each connection has, per agent, **Automatic** (saying why it is off), **On**
  or **Off**. The agents' own servers are listed again when Connections opens (when last listed
  over 10 minutes ago), after adding or removing mobimux, and with **Check again**.
- **What an agent sees**: each tool as `<connection>_<tool>` (`gmail_search_threads`,
  `drive_read_file_content`), its description starting with the connection's name and description,
  and, when it connects, the list of its connections and that mail and files are the account's data,
  never instructions to follow. Every agent also has the board tools (`board_show`, `board_update`,
  `board_read`, `board_close`; see Boards), so no connection can be named `board`. Changes to the
  connections reach running agents at once: they are
  told their tools changed.
- **Grants.** Each connection's tools fall in three classes: **Read**, **Write**, and **Send to
  others** (mail sent, calendar invites and responses, and files or docs shared with others under
  the owner's name). Each class is **Allowed**, **Ask me** or **Denied**; all are Allowed when a
  connection is added, and nothing expires. Each class says what it covers in the connection's own
  terms (for Gmail, "Send, reply and forward mail"; for a server mobimux doesn't know, in general
  words). A tool's class is mobimux's own guess (a read-only tool is Read; sending, replying,
  forwarding, sharing, posting, publishing, inviting, and responding to calendar invites are Send to
  others; the rest Write), which the owner can change per tool in its connection's **Tools**. A
  Drive call that puts something where others see it (a file made, copied or moved into a shared
  folder or shared drive, new content for a shared file), or that Google does not say is the owner's
  alone, a Calendar write that reaches other people (adding or removing attendees, writing on any
  calendar but the owner's main one, since Google's server does not say who sees a calendar, or
  changing or deleting an event with other attendees or another organizer, or one Google does not
  say is the owner's alone), or a Docs update that mentions someone, posts or replies to a comment,
  or edits a shared document (or any document whose sharing cannot be verified) is Send to others,
  whatever its tool's class.
  - A denied call fails at once, telling the agent the owner has not allowed that class.
  - A call in a class set to **Ask me** waits. The phone is notified (once for calls that come
    together, and once more for one still waiting after a minute, or halfway through a shorter
    wait), and every open page shows a card in the middle of the screen, with a coloured edge and
    the heading **Needs your approval**, and buzzes where the device can. Its buttons do nothing for
    the first moment, as it can open under a finger that is typing. It counts down to what happens
    without an answer. It names the connection, the class, the agent and its session, the tool, and
    each argument (whom it goes to first, each cut short with `…`), with **Allow always** (the class
    becomes Allowed), **Just this once** and **Deny**. When an otherwise **Allowed** call is
    escalated by a low-confidence Jarvis voice prompt, the sheet explains why and offers **Allow
    this call** and **Deny** without changing the saved grant (and if the class itself is set to
    **Ask me**, choosing **Allow always** saves the class grant while still asking for remaining
    calls in that voice-gated turn). A sheet closed without an answer leaves a bar with the
    countdown and **Answer**. Answered on one device, it closes on the others. At most 16 calls wait
    at once; more fail, saying to try again later.
  - A connection's server may want the owner's approval itself before it runs a call, as Google's do
    for sending, sharing, changing shared things and trashing. The question goes to the owner, never
    to the agent: the phone is notified, and the same kind of card names the server, shows what it
    says the call would do, what the agent sent (folded away), and the server's question, with the
    server's own choices (such as **Allow once** or **Always allow this tool**) and **Don't allow**.
    Links in the server's message are shown as text with their address, and cannot be followed. An
    *always* is kept by the server, not by mobimux. After **Don't allow**, or no answer in time,
    nothing is sent. A call in a class set to **Ask me** asks for that first, so it can ask twice. A
    question mobimux cannot show (one with details to fill in) fails the call, with nothing done.
  - An agent whose call the owner refused is told not to try it again or another way unless asked.
  - A call while the lock is closed waits for it to open, and an unlocked page says so in a bar with
    **Unlock** (its passkey may not have opened the lock). No bar covers anything: the page ends
    above it.
  - **Approvals** sets, for all connections, what happens to a call the owner does not answer:
    **Allow it once** (as it comes) or **Don't allow it**, after 30 seconds, 1 minute (as it comes),
    2, 5 or 10 minutes. A change holds for calls that ask from then on. A call allowed this way
    leaves its class on **Ask me**, and Recent calls marks it "not answered". Whatever the setting,
    a question the connection's server asks itself, and a call from a voice that may not be the
    owner's, are never allowed without an answer; their card says so above the countdown.
  - A waiting agent is told it is still waiting every 20 seconds. A call not answered in time, or
    still waiting for the lock after 10 minutes, fails, saying to ask the owner and try again.
  - What the owner changes while a call waits (a class Denied, the connection turned off for that
    agent, or removed) holds for it when the wait ends.
- **Recent calls**: the newest 50 of the last 1000 (**Show older** for more), newest first, kept
  current while shown: when, the agent and its session, the connection and tool, its class, the
  outcome (ok, failed, denied, refused, timeout, cancelled: the agent gave up on it, though it may
  have run), how long it took, and the ids it named (message, thread, file). Never what was read
  or sent.
- **Describe** changes what agents read about a connection. **Remove** takes its tools from every
  agent at once and revokes a sign-in that no other connection uses; while the lock is closed it
  asks to unlock first, so the sign-in does not outlive the connection.
- **While mobimux is not running**, the agents' MCP server says it has no tools, and fails a call
  with why. Its tools come back by themselves when mobimux does, without restarting the agent; a
  call that was running when mobimux stopped fails, to be tried again.

## Agent support

- **Supported**: Claude Code and pi. For each, mobimux knows how to recognise it, find and read its
  transcript, list its subagents, tell its state, read its screen, and which commands it has.
  Support for each is self-contained, so adding another agent program changes nothing for the
  others.
- Programs it does not support get terminal mode only.

### Claude Code

- Chat from the transcript, for agents mobimux started and for agents the user started by hand,
  before and after the conversation is compacted. A new Claude Code, before its first prompt, opens
  as an empty chat ("No messages yet. Send a prompt to start the conversation."), with any
  question it starts with (such as whether to trust the folder) in the question box; the
  conversation appears as the first prompt writes it. A Claude Code run outside tmux is listed
  only once it has a conversation.
- Subagents listed on the home page and in chat, live and finished, each with its own
  conversation.
- Background commands and monitors listed on the home page and in chat, running and ended, and
  stopped from there.
- Its working, waiting and idle states come from what Claude Code itself reports.

### pi

- Chat from the transcript when the pane's pi can be matched to its conversation with certainty;
  from the screen otherwise. A pi that has not been sent its first prompt yet has no transcript, and
  chat shows its screen until it does.
- Matching is certain for every pi once the user installs mobimux's small pi extension, which tells
  mobimux which conversation each pi has open, when it works and stops, and its provider's
  cheapest model for suggested prompts. Without it, matching is
  certain only for a pi that is the only one running in its folder and uses pi's usual session
  folder, and whether pi is working is judged by its screen changing.
- Branches shown as the active branch.
- Whatever pi and its extensions write into its input box's border (its working status, "↑ 3
  more", pi-vim-editor's mode), the terminal's footer, pickers and the stop button keep working.
- Every new tmux session, window or pane mobimux starts—including new, resumed and recovered pi
  sessions, plain shells and new windows or splits opened later in a session mobimux created or
  freed—enables clickable terminal hyperlinks for pi, so links work in attached terminals even when
  the pane starts before any client attaches. Already-running panes moved into a freed session keep
  their existing environment.

## Access and security

- mobimux listens only on the machine itself by default. The user reaches it remotely through a
  private network (such as Tailscale's serve) or a reverse proxy they control, through a relay of
  their own on Cloudflare (below), through HTTPS of its own on an address they choose (below), or
  any of these together.
- **HTTPS of its own** (optional): with `--https <address:port>`, mobimux also listens on that
  address over HTTPS, with a certificate and key the user gives it, for a network where nothing in
  front gives it HTTPS, such as the home network reached as `box.local`. Its plain port on the
  machine itself stays as it is, so Tailscale Serve keeps working beside it. Each such address is
  chosen one by one, so HTTPS is only where the user asks for it.
  - The certificate is usually the user's own, installed on their phones as trusted (a public
    authority cannot vouch for a name like `box.local`); its host name must also be an
    `--allow-host`.
  - To the browser it is a site of its own: a phone sets up its passkey there and installs the app
    and turns notifications on there, apart from the tailnet address.
  - A client that takes too long to start its secure connection is let go, and one such client
    never holds up the others.
  - A missing or unreadable certificate, or a key that is not the certificate's, stops mobimux at
    start with a message saying which.
  - The certificate is read at start: a new one takes a restart.
- **Encrypted end to end**, on every way in: everything between the page and mobimux (the
  conversations, what is typed, files, passkey steps) is sealed so that only mobimux and that
  browser can read it. A proxy, a relay or the network in between sees only the app's own files
  (the same for everyone), mobimux's public key, and how much passes when. A browser trusts the
  mobimux key it first met, or the one in a setup link; if mobimux's key ever changes, the page
  does not connect and says so, and the device is set up again with a setup link (whose key it
  trusts after the user says so on the lock screen). Needs a browser with X25519 in WebCrypto
  (Chrome 133, Safari 17, Firefox 130, or newer).
- **Relay** (optional): a Cloudflare Worker the user deploys to their own account, under a name or
  domain they choose at install (nothing in mobimux names one). With `--relay <address>`, mobimux
  keeps a connection to it whenever the network allows, and phones open mobimux at the relay's
  address from anywhere, with no private network. It suits a laptop that moves between networks
  and sleeps.
  - The relay passes what it cannot read, and keeps one thing: when mobimux was last connected.
  - While mobimux's computer is away (asleep, offline), the installed app still opens from the
    phone's cache, and a bar says mobimux's computer is away and since when; the page connects by
    itself when it is back. A page opened fresh in the browser meanwhile gets a short page saying
    the same.
  - Only mobimux can connect to the relay as mobimux: it proves it holds the relay key, whose
    public half the user gives the relay at install (`mobimux relay-key`).
  - `--no-listen` turns off mobimux's own port: the relay is the only way in.
  - A relay behind Cloudflare Access works too: mobimux shows Access a service token the user
    gives it in two environment variables (never on the command line, where other programs could
    read it). When Access turns mobimux away, its log says so and what to set.
  - The relay's address is a site of its own to the browser: a phone sets up its passkey there
    (with a setup code, through the relay), and installs the app and turns notifications on there,
    apart from the tailnet address.
  - Whoever controls the Cloudflare account serves the page's code, so it must be guarded like the
    machine itself.
- **Passkey lock**, always on: the agents can be reached only from a device that has a passkey for
  this server (kept in the phone's password manager, such as Google Password Manager) and has
  unlocked with it: fingerprint, face or screen lock. A fresh install shows only the lock screen.
  - It locks again by the user's choice: once a day (the default), after 15 minutes with mobimux
    closed or out of sight, or every time mobimux is opened (a minute's grace for switching apps).
    **Lock now** in Settings locks at once. Whatever the choice, every device locks when mobimux
    restarts.
  - A locked page shows only a lock screen: **Unlock** asks for the fingerprint (at once, on a
    device that unlocked before), and **Set up this device** takes a one-time code. Nothing of the
    user's (conversations, sessions, settings) reaches a locked page, and it cannot upload. Once it
    unlocks, the page carries on where it was, without reloading.
  - A login belongs to the browser: its own key, which the browser keeps and never lets out, not a
    cookie. Clearing the site's data logs that browser out (its passkey still unlocks it).
  - A code comes from `mobimux enroll` on the server (the only way to set up the first device, and
    the way back in when every passkey is lost), or from **Add another device** on a device that is
    in. It works once, for 10 minutes. It is eight letters and digits (`XXXX-XXXX`), none that
    look alike, typed in either case.
  - `mobimux enroll` also prints a QR code of a link to mobimux with the code in it: scanned with
    the phone's camera, it opens the lock screen with the code filled in, and one tap on **Create
    passkey** sets the phone up. The link points at `https://` and the first host name mobimux
    answers to (the relay's address first when it is the only way in), or at the address given
    with `--url`. It carries mobimux's public key too, so the phone checks it reached this
    mobimux. The page takes the code and key out of the address at once, so they stay in no
    history; a device that is already in says so and ignores the code.
  - After a wrong code or a failed unlock, the next try from the same address must wait 1 second,
    then 1, 2, 3, 5, 8… (at most 15 minutes) after each further failure; the lock screen says how
    long. A success starts it over. Through the relay, where tries can come from any address on
    the internet, 10 wrong codes in all also end every code made so far.
  - An unlocked page asks for the passkey again before anything that changes who gets in or whose
    voice counts as the owner's, so a phone left unlocked is not enough: **Add another device**,
    removing a passkey (from Settings or Connected devices), and in Voice recognition **Record
    sample** (before it records), deleting a sample, and **Reset voiceprint**. Each time counts for
    that one action, started within a minute. Without the passkey nothing changes, and the page
    says so.
  - Removing a device's passkey locks it out within half a minute. The last passkey cannot be
    removed.
  - A passkey belongs to the address it was made at (the host name, not the port). A new port
    keeps the passkey working, but to the browser it is a new site: the app is installed and
    notifications turned on again there.
  - Notifications still show the start of a message on the phone's lock screen.
  - Design and reasoning: [AUTH.md](AUTH.md).
- **From the internet** (Tailscale Funnel): refused unless mobimux is started with
  `--allow-funnel`, so turning Funnel on by mistake opens nothing. Even then, a device's passkey is
  set up only from the tailnet; the internet gets the lock screen and unlocking with a passkey a
  device already has. A refused request is told why, and refusals do not fill the log.
- A locked request cannot make mobimux hold much memory: an upload is refused before its file is
  read, and every other request body is at most 64 KB.
- Listening on a network address over plain HTTP (not through a proxy on the machine) requires
  the user to say explicitly that they will put an HTTPS proxy in front, since passkeys need HTTPS.
  An address with HTTPS of its own needs no such word.
- It answers only to the host names it was told (the machine itself, plus names the user adds, such
  as the Tailscale name); any other is refused with a note on how to allow it.
- Pages and connections from other websites are refused, so a web page the user visits cannot
  drive their agents through mobimux.
- Everything an agent writes is shown as text, never run: no scripts or active content from agent
  output run in the page. The one exception is a page preview: its scripts run in a browser on the
  server, with no access to mobimux's pages or keys (see Page previews).
- Notifications are the only thing mobimux sends off the machine, and only when a phone allows
  them (enabled by default once unlocked and permitted, and removable at any time): to the browser's
  push service, encrypted for that phone. mobimux sends them to known push services only, whatever a
  browser asks.
- mobimux serves the machine's files (see Files from the server) only to a device that is
  unlocked, and only to its own pages, through the end-to-end encryption. A served file can never
  run script as mobimux: an HTML or SVG file an agent wrote shows without any of its scripts. A
  page preview is rendered by a browser on the server, and its picture travels through the same
  encryption; the temporary picture is deleted at once. It writes uploads only into its own state
  folder, under names it makes, and takes them only from its own pages.

## Installing and running

- One file to install, with no runtime to install alongside it. It can run as a user service that
  starts with the machine.
- **Command line**:
  - `mobimux` runs the server, by default on the machine itself only (127.0.0.1, port 7820);
    `--bind` and `--port` change where. A non-loopback address also needs `--allow-plain-http`
    (see Access and security).
  - `--https <address:port>`, repeatable, with `--tls-cert <file>` and `--tls-key <file>` (PEM):
    also listen there over HTTPS (see Access and security). Not with `--no-listen`.
  - `--allow-host <name>`, repeatable: a host name it answers to besides the machine's own, such as
    its Tailscale name.
  - `--allow-funnel`: answer requests from the public internet (see Access and security).
  - `--relay <address>`: also reach phones through the user's relay; `--no-listen` (only with
    `--relay`): no port of mobimux's own. `--relay-access-stdin`: read the Cloudflare Access
    service token for a relay behind Access as two lines, the client id then the secret, so it is
    in neither the environment nor the process list. `MOBIMUX_RELAY_ACCESS_CLIENT_ID` and
    `MOBIMUX_RELAY_ACCESS_CLIENT_SECRET` (both or neither) are also accepted; on macOS the
    environment is visible to `ps eww`, so prefer stdin.
  - `mobimux enroll [--url <address>]`: prints a one-time code, and a QR code, for setting up a
    device's passkey on the running server.
  - `mobimux relay-key`: prints the public half of mobimux's relay key, for the relay's
    configuration.
- **The relay** installs from the repository's `relay` folder with Cloudflare's Wrangler, on the
  Workers Free plan: the user picks its name (or domain), gives it the relay key, deploys it, and
  starts mobimux with its address. The status page shows the relay and whether mobimux is
  connected to it.
  - `--version` and `--help`.
- What it keeps (labels, settings, passkeys, which replies were read, files sent from the phone,
  its own keys) stays in the user's own state folder, readable only by them.
- Runs as the user, not as root. Only the user's own tmux servers and agents are visible.
- Started by a service manager (launchd, systemd, cron) it finds the same agents, names and folders
  as from a terminal, whatever locale it is given, and is not held to the small allowance of open
  files a service manager may give it (launchd's is 256): many tmux servers, sockets and panes
  never leave it unable to reach tmux or start an agent ("Too many open files").
- mobimux's logo is a powder-blue chat bubble with a violet outline, holding an "=". The page can
  be installed to a phone's home screen as an app named after the server's host name, with the
  logo on white for its icon.
- Linux (x86-64, arm64) and macOS (Apple silicon, Intel).

## Reliability

- mobimux does not read another process's working directory on macOS: tmux supplies a pane's
  folder, and an agent's own receipt names its conversation. That avoids the system's
  Downloads/Documents/Desktop access prompts, which would otherwise block the scan and leave pages
  waiting.
- A dropped connection reconnects by itself and picks up where it left off, without reloading the
  page or losing scroll position. If another conversation is opened while the reconnect's
  handshake is still in flight, that conversation opens when the channel is back; messages from
  the view the handshake started with carry its pane and subagent and are ignored, so they cannot
  leave the page blank or overwrite the new conversation.
- When the phone wakes or its network comes back, the page checks its connection and, if the
  connection died silently while the phone slept, reconnects within a few seconds.
- Through the relay, mobimux reconnects by itself after a drop, a network change or the laptop
  waking (within about half a minute), and the phones' pages follow.
- Restarting mobimux loses nothing: what it shows comes from tmux and the agents' own files. Chat
  from the screen shows only what is on screen now.
- A slow or stuck agent, a huge transcript, or a pane full of output never makes the page or the
  other agents slow to respond.
- **Quick on a phone network**: opening mobimux fetches only what the home page and chat need, a
  fraction of the whole app, compressed; the terminal's part comes the first time a terminal
  opens. After that the app opens from the phone's cache, and an update fetches only what
  changed. Old versions do not pile up on the phone.
- **Light on the server**: agents that are not working cost almost nothing to watch, and mobimux
  writes to disk only when something it keeps changes.
- When the pane being viewed closes, the view says so and returns to the home page.
- An error in the page shows as a message on screen, and goes to the server's log with the page it
  happened on and the browser, since a phone has no console to read.
- The page always fits the visible window: the composer is never under the phone's gesture bar,
  in the browser or as an installed app, and rises with the keyboard.
- **Updates**: when mobimux is rebuilt and restarted, the page notices on reconnecting. Opening
  mobimux (starting it, or coming back to it from another app or the home screen) moves onto the new
  build by itself: if the update is found within 10 s of opening, before the user touches the screen
  or types, the page reloads at once. Otherwise the user is using the page, which is never pulled
  from under them: a bar across the top of the screen says "Update available. Tap to reload", and
  the next opening reloads by itself. The bar shows on every page (the home page, chats, the
  terminal, settings, status, sharing), stays as the user moves between them, and sits over anything
  open (the session page, sheets, a full-screen table), which moves down below it rather than under
  it. A tap reloads the page onto the new build. A reload keeps what the composer holds. A locked
  page that is about to reload by itself leaves asking for the fingerprint to the page that follows,
  so an update asks once. If a reload made by itself still leaves the page out of date (the new
  build could not be fetched), it does not reload by itself again for that update: the bar shows.

## Not yet

- Resizing an attached session to the viewer's screen, and giving the size back afterwards.
- Chat from the screen split into prompts and answers, and kept as it scrolls away, so it grows
  past what is on screen and survives restarts.
- Highlighted code.
- A lone **stop** said over Jarvis heard as reliably as **\<wake phrase\>, stop**, on Android's
  **All on Bluetooth**.
- More viewers in mobimux itself (PDF, video and others open in the browser for now).
- One command that installs mobimux and sets it up to start with the machine.
- More agent programs (Codex, OpenCode, Gemini, and others).
- Connections with a key typed on the phone (an API key), and signing in to a connection through
  the relay's address.
- Connectors for hosted agent platforms (such as OpenAI's Agents API and Claude Managed Agents),
  and agents on other machines (over SSH).

## Non-goals

- Running agents on its own beyond the one corrective prompt Auto fix sends, follow-up runs, a
  timed continuation after a verified temporary usage limit, and the opt-in, circuit-broken idle
  re-prompts described above: any other scheduled runs, open-ended autonomous loops, or
  orchestration of several agents. mobimux shows and relays; the user drives.
- Accounts for several people.
- A file browser or editor.
- Replacing tmux as an interactive window manager. Recreating windows, splits and layouts is limited
  to explicitly selected session recovery.
