// Messages exchanged with the mobimux server. Kept in step with the Rust side by hand:
// src/monitor.rs (tree), src/agents/mod.rs (events), src/screen.rs (blocks, dialogs),
// src/views.rs and src/server.rs (messages).

type State = "working" | "idle" | "asking";

export interface Subagent {
  id: string;
  kind: string;
  description: string;
  done: boolean;
  tool_use_id?: string;
}

/** Work an agent left running in the background: a shell command, or a watch on one. */
export interface Task {
  id: string;
  kind: "shell" | "monitor";
  description: string;
  tool_use_id: string;
  /** When it started: seconds since the epoch, by the server's clock. */
  started: number;
  /** How it ended (completed, failed, killed, stopped, expired, timed out, gone); null while it
   * runs. */
  ended: string | null;
  /** What it said last: a watch's latest event, or how it ended. */
  latest: string | null;
  events: number;
}

export type AutoFix = "off" | "prompt" | "auto";

/** A warning that an agent looks stuck or is repeating itself. */
export interface AgentAlert {
  kind: "stuck" | "loop";
  /** When the condition began, in seconds since the epoch by the server's clock. */
  since: number;
  detail: string;
}

/** What a session can do. The page uses this instead of knowing its connector. */
export interface Capabilities {
  start: boolean;
  prompt: boolean;
  steer: boolean;
  answer: boolean;
  interrupt: boolean;
  close: boolean;
  rename: boolean;
  archive: boolean;
  labels: boolean;
  terminal: boolean;
  screen: boolean;
  files: boolean;
  asides: boolean;
  tasks: boolean;
  model: boolean;
  followups: boolean;
  notify: boolean;
}

/** A place agents run, such as tmux or a hosted agent platform. */
export interface Connector {
  id: string;
  title: string;
  capabilities: Capabilities;
}

export interface UsageLimitView {
  /** Scheduled continuation time, milliseconds since the epoch by the server's clock. */
  reset_at: number;
  matched: string;
  attempt: number;
  max_attempts: number;
  timed_reset: boolean;
  /** True when the user explicitly chose this retry time. */
  custom: boolean;
  /** Originally detected automatic retry time (ms), when restorable. */
  default_reset_at: number | null;
  /** True while the agent currently reports its own built-in auto-continue timer. */
  agent_timer: boolean;
  /** When the agent's own timer is set to fire (ms), if known. */
  agent_timer_at: number | null;
  /** True when mobimux knows how to cancel the agent's own timer. */
  can_cancel_agent_timer: boolean;
}

export interface IdleView {
  enabled: boolean;
  armed: boolean;
  /** Scheduled re-prompt time, milliseconds since the epoch by the server's clock. */
  due_at: number;
  count: number;
  max: number;
  stopped: string | null;
}

export interface IdleDefaults {
  enabled: boolean;
  idle_secs: number;
  prompt: string;
  max_consecutive: number;
  stop_without_tools: boolean;
}

/** Optional per-session values; null follows the global default. */
export interface SessionIdle {
  enabled: boolean | null;
  idle_secs: number | null;
  prompt: string | null;
  max_consecutive: number | null;
  stop_without_tools: boolean | null;
}

export interface Agent {
  kind: string;
  title: string | null;
  state: State;
  source: "transcript" | "screen";
  /** Verified canonical transcript path; null for screen-only conversations. */
  transcript: string | null;
  subagents: Subagent[];
  /** Background tasks: those running, and the latest that ended, oldest first. */
  tasks: Task[];
  /** One line on what the agent did last. */
  preview: string | null;
  /** The newest thinking excerpt, for the chat's typing bubble. */
  thinking: string | null;
  /** The question or permission prompt it waits on. */
  dialog: Dialog | null;
  /** How full the model's context is, in percent. */
  context: number | null;
  /** The model in use on the shown branch, and its provider where the agent names one. */
  model: string | null;
  provider: string | null;
  /** When it entered its state, and when what it last did changed: seconds since the epoch, by
   * the server's clock. */
  since: number;
  active_since: number;
  /** Idle with a reply the user has not seen. */
  unread: boolean;
  /** The agent's command that reloads its program; null when it has none. */
  reload: string | null;
  /** Set when the agent looks stuck or looping. */
  alert: AgentAlert | null;
  /** Scheduled usage-limit continuation. */
  usage_limit: UsageLimitView | null;
  /** Opt-in idle re-prompting state. */
  idle: IdleView | null;
}

/** One OS process below a pane, for its subprocess tree. */
export interface Subprocess {
  pid: number;
  ppid: number;
  /** Levels below the pane's direct children, which are depth 0. */
  depth: number;
  /** The process's own name (`comm`). */
  name: string;
  kind: "agent" | "subagent" | "tool" | "task" | "process";
  /** A subagent's agent id, or a background task's description. */
  label: string | null;
}

/** A subprocess's full details, read on demand when its row is expanded. */
export interface ProcessInfo {
  pid: number;
  ppid: number;
  name: string;
  /** The parent's executable, when it was in the same scan. */
  parent_name: string | null;
  /** Seconds since the epoch, by the server's clock. */
  started: number;
  /** Descendants in the same bounded walk as the subprocess list. */
  descendants: number;
  descendants_truncated: boolean;
  /** The complete argument vector, including argv[0], when boundaries are reliable. */
  args: string[];
  /** False when the platform cannot prove the argument boundaries. */
  args_available: boolean;
}

export interface Pane {
  key: string;
  /** The connector that owns the session. */
  connector: string;
  /** What this session can do; a read-only session narrows its connector's defaults. */
  caps: Capabilities;
  index: number;
  cmd: string;
  cwd: string;
  /** A shell waiting at its prompt: Reset can reach it. */
  at_prompt: boolean;
  agent?: Agent;
  /** Asides forked from this pane's conversation. */
  asides?: AsideRef[];
  /** The pane process's descendants, for its collapsed subprocess tree. */
  subprocesses: Subprocess[];
  /** The process walk hit its bounds, so the list is partial. */
  subprocesses_truncated: boolean;
}

interface Win {
  index: number;
  name: string;
  panes: Pane[];
}

export interface FollowupReviewer {
  id: string;
  name: string;
  agent: string;
  /** Empty for the agent's own model. */
  model: string;
  prompt: string;
}

export interface FollowupActions {
  branch: { name: string } | null;
  ai: { name: string; agent: string; model: string; prompt: string } | null;
  add: { all: boolean } | null;
  commit: { message: string } | null;
  push: { force: boolean } | null;
  shell: { command: string; timeout_secs: number } | null;
}

export interface FollowupReviewerView {
  id: string;
  name: string;
  agent: string;
  state: "starting" | "working" | "asking" | "idle" | "ended" | "failed";
  pane: string | null;
  reply: string | null;
  error: string | null;
}

export interface FollowupActionResult {
  action: string;
  ok: boolean;
  detail: string;
}

export interface FollowupConfig {
  /** The reviewer prompts every session starts from. */
  reviewers: FollowupReviewer[];
  /** The action options every session starts from. */
  actions: FollowupActions;
}

export interface ReviewerOverride {
  enabled: boolean;
  agent: string | null;
  model: string | null;
  prompt: string | null;
}

export interface ActionToggle<T> {
  enabled: boolean;
  options: T | null;
}

export interface SessionActions {
  branch: ActionToggle<{ name: string }>;
  ai: ActionToggle<{ name: string; agent: string; model: string; prompt: string }>;
  add: ActionToggle<{ all: boolean }>;
  commit: ActionToggle<{ message: string }>;
  push: ActionToggle<{ force: boolean }>;
  shell: ActionToggle<{ command: string; timeout_secs: number }>;
}

/** A session's own follow-up choices: on/off and overrides of the defaults. */
export interface SessionFollowups {
  reviewers: Record<string, ReviewerOverride>;
  actions: SessionActions;
  files_changed: boolean;
  /** Where reviewers and actions run; empty means the session's current folder. */
  project_dir: string;
}

export interface FollowupRun {
  id: string;
  parent: string;
  parent_name: string;
  created: number;
  state: "running" | "done";
  reviewers: FollowupReviewerView[];
  ai: FollowupReviewerView | null;
  actions: FollowupActionResult[];
}

export interface Session {
  name: string;
  /** The connector that owns the session. */
  connector: string;
  /** The key its labels, pins and per-device settings are kept under. */
  key: string;
  owned: boolean;
  /** An aside: shown with the conversation it was forked from, not in the tree. */
  aside: boolean;
  labels: string[];
  /** Pinned to the top of the home page. */
  pinned: boolean;
  /** Its own choice about Jarvis attaching when it is opened; null follows its labels. */
  jarvis_open: boolean | null;
  /** Archived: off the home page's list, under Archived, until unarchived. */
  archived: boolean;
  /** When its tmux session was created, in seconds since the epoch by the server's clock. */
  created: number;
  /** For a reviewer: the parent session's key, when it is still running. */
  parent: string | null;
  /** For a reviewer: the parent pane it belongs under. */
  parent_pane: string | null;
  /** For a reviewer: its run and reviewer name. */
  reviewer: { run: string; name: string } | null;
  /** This session's follow-up choices: reviewers and actions on, and their overrides. */
  followups: SessionFollowups;
  /** Session-local idle re-prompt settings. */
  idle: SessionIdle;
  /** Its project folder is a git work tree with uncommitted changes. */
  git_dirty: boolean;
  windows: Win[];
}

interface Server {
  name: string;
  connector: string;
  sessions: Session[];
}

export type SpeakerStatus = "high" | "medium" | "low" | "uncertain" | "unavailable";

export interface VoiceSampleSummary {
  id: string;
  label: string;
  created_at: number;
  duration_ms: number;
}

export interface TreeSpeaker {
  ready: boolean;
  model: string;
  enrolled: boolean;
  model_mismatch: boolean;
  corrupt: boolean;
  samples: VoiceSampleSummary[];
  learned: number;
}

export interface TreeVoice {
  kind?: "local" | "hosted";
  ready: boolean;
  voices: string[];
  default_voice: string;
  speaker?: TreeSpeaker;
}

export interface Tree {
  t: "tree";
  host: string;
  home: string;
  servers: Server[];
  folders: string[];
  agents: string[];
  /** The saved prompts every list includes, after the user's own. */
  default_prompts: string[];
  labels: string[];
  /** What each label tells the agents started with it, for labels that have instructions. */
  instructions: Record<string, string>;
  /** The project folder each label gives sessions when applied, by label. */
  label_projects: Record<string, string>;
  /** The labels whose sessions Jarvis attaches to when the user opens them. */
  label_jarvis: string[];
  settings: Settings;
  /** Optional local voice concierge status (absent when `--voice-url` is not configured). */
  voice?: TreeVoice;
  /** Where agents run, and what each can do. */
  connectors: Connector[];
  /** Agents outside tmux, which another application runs: mobimux only reads them. */
  outside: OutsideAgent[];
  /** Follow-up runs, newest first. */
  followups: FollowupRun[];
  /** A recent recovery snapshot may belong to a host/tmux restart. */
  recovery_offer: boolean;
}

export interface OutsideAgent {
  /** `proc:<pid>-<start time>`. */
  key: string;
  name: string;
  cwd: string;
  agent: Agent;
}

export type Theme = "system" | "dark" | "light" | "contrast" | "lcars" | "8bit";

export interface JarvisStartProfile {
  agent: string;
  model: string;
  dir: string;
  labels: string[];
}

/** One thing Jarvis heard, decided, said or was told, at `at` (milliseconds since 1970). */
export interface JarvisNote {
  at: number;
  kind: string;
  text?: string;
  why?: string;
}

/** Sound the user saved when Jarvis went wrong. Its id is when, in milliseconds since 1970. */
export interface JarvisClip {
  id: number;
  secs: number;
}

export interface JarvisSettings {
  wake_phrases: string[];
  sleep_phrases: string[];
  checkin_secs: number;
  chatter_cap_secs: number;
  start: JarvisStartProfile | null;
  /** Whether what Jarvis hears and does is kept for a day. */
  history?: boolean;
  speaker_gate_enabled?: boolean;
  speaker_gate_threshold?: number;
}

export interface Settings {
  /** The user's own prompts first, then the default prompts that are switched on. */
  prompts: string[];
  /** Default prompts switched off by name; empty means all on. */
  prompts_off: string[];
  /** Suggested next prompts: on or off, and how many per turn. */
  suggest: { on: boolean; count: number };
  /** What to do when an agent looks stuck or looping. */
  auto_fix: AutoFix;
  /** What the user starts often, each with one tap. */
  templates: Template[];
  /** Follow-up defaults: reviewer prompts and action options for every session. */
  followup_defaults: FollowupConfig;
  /** Defaults for opt-in idle re-prompting. */
  idle_defaults: IdleDefaults;
  /** Global preferred speaker voice for the optional local voice concierge. */
  voice: string;
  /** Server-wide settings for always-listening Jarvis mode. */
  jarvis?: JarvisSettings;
}

/** A stored conversation discovered on disk by an agent plugin. */
export interface SessionSummary {
  transcript: string;
  session_id: string;
  agent: string;
  cwd: string;
  title: string | null;
  last_prompt: string | null;
  modified: number;
}

export interface PastSession extends SessionSummary {
  session_name: string | null;
}

export interface RecoveryAgent {
  agent_id: string;
  transcript: string;
  model: string | null;
}

export interface RecoveryPane {
  index: number;
  cwd: string;
  agent: RecoveryAgent | null;
  already_running?: boolean;
}

export interface RecoveryWindow {
  index: number;
  name: string;
  layout: string;
  panes: RecoveryPane[];
}

export interface RecoverySession {
  name: string;
  owned: boolean;
  archived: boolean;
  labels: string[];
  pinned: boolean;
  followups: SessionFollowups;
  reviewer: boolean;
  aside: boolean;
  windows: RecoveryWindow[];
}

export interface RecoveryServer {
  name: string;
  sessions: RecoverySession[];
}

export interface RecoverySnapshot {
  at: number;
  servers: RecoveryServer[];
}

export interface RecoveryOutcome {
  server: string;
  name: string;
  pane: string | null;
  terminal: boolean;
  error: string | null;
}

/** A start the user saved. `session`, `prompt` and `model` are empty for none. */
/** A `create` request: an agent or a shell to start, as the server takes it. */
export interface CreateReq {
  agent: string;
  dir: string;
  name: string;
  labels: string[];
  prompt: string;
  model: string;
  in_pane?: string | null;
}

export interface Template {
  name: string;
  /** An agent's id, or `shell`. */
  agent: string;
  dir: string;
  session: string;
  labels: string[];
  prompt: string;
  /** The model, as the agent's command line names it; empty for the agent's own. */
  model: string;
}

/** An aside forked from the open conversation. */
export interface AsideRef {
  pane: string;
  /** The index of the reply it is about among the conversation's events. */
  at: number;
  question: string;
  state: State;
  unread: boolean;
}

interface SystemStatus {
  cpu: number | null;
  cores: number;
  memory: number | null;
  memory_total_mb: number | null;
  load: [number, number, number] | null;
  uptime_s: number | null;
}

/** What mobimux itself uses. */
interface ProcessStatus {
  cpu: number | null;
  rss_mb: number | null;
  threads: number | null;
  open_files: number | null;
  binary_mb: number | null;
  state_kb: number | null;
}

export interface Status {
  t: "status";
  client: string;
  user: string | null;
  /** Every address mobimux listens on, as `http://` and `https://` URLs; empty when it has no port of its own. */
  listen: string[];
  relay: { url: string; online: boolean } | null;
  version: string;
  uptime_s: number;
  system: SystemStatus;
  process: ProcessStatus;
}

interface Diff {
  path: string;
  old: string;
  new: string;
}

/** One question the agent asked, what the user answered, and any note they added to it. */
export interface Answered {
  question: string;
  answer: string;
  note?: string;
}

export type Ev =
  /** When the transcript recorded it, in milliseconds since the Unix epoch. */
  | { k: "user"; text: string; at?: number }
  /** The user's answers to the agent's questions, within the turn. */
  | { k: "answer"; answers: Answered[]; at?: number }
  | { k: "assistant"; text: string; at?: number }
  | { k: "thinking"; text: string }
  | { k: "tool"; id: string; name: string; summary: string; input?: string; diff?: Diff }
  | { k: "result"; id: string; text: string; error: boolean }
  | { k: "status"; text: string }
  /** What one of the agent's extensions showed, under its name. */
  | { k: "note"; from: string; text: string }
  /** The agent's request failed; the turn stopped there. */
  | { k: "error"; text: string };

export type Block = { k: "text"; text: string } | { k: "table"; rows: string[][] };

export interface Dialog {
  /** Everything the dialog says above its options; paragraphs apart. */
  question: string;
  options: DialogOption[];
  sig: string;
  /** The questions of a form, when this is one of several. */
  steps: { title: string; done: boolean }[];
  /** Back and Next move between the steps. */
  nav: boolean;
}

export interface DialogOption {
  n: number;
  label: string;
  description: string;
  picked: boolean;
  /** A checkbox: picking it turns it on or off. */
  check: boolean;
  /** Takes text the user types. */
  free: boolean;
}

export interface ChatMeta {
  t: "chat.meta";
  pane: string;
  /** The connector that owns the session; null when it is gone. */
  connector: string | null;
  /** What the session can do; null when it is gone. */
  caps: Capabilities | null;
  sub: string | null;
  session: string;
  owned: boolean;
  /** When its tmux session was created, in seconds since the epoch by the server's clock; null
   * for an agent outside tmux. */
  created: number | null;
  cwd: string;
  /** An agent outside tmux: read only. */
  outside: boolean;
  /** The key its session's own settings are kept under (a subagent's is its session's); null
   * for agents outside tmux. */
  session_key: string | null;
  agent: Agent | null;
  state: State;
  dialog: Dialog | null;
  source: "transcript" | "screen";
  conversation: string | null;
  asides: AsideRef[];
  /** Set when this pane is an aside: the pane it was forked from (if open), and what about. */
  aside: { main: string | null; at: number; question: string } | null;
  /** Where the agent's token figures come from, for the context and tokens sheet. */
  usage_note: string | null;
  /** The agent's own commands the session page can type: starting over, and reloading the
   * agent program. */
  commands: { clear: string | null; reload: string | null };
  /** Prompts waiting for the agent to finish its turn, and why they are held, if they are. */
  queue: { items: Queued[]; held: string | null } | null;
  /** This session's follow-up choices, including the project folder the chat's session sheet
   * shares with Follow-ups. Null for agents outside tmux. */
  followups: SessionFollowups | null;
  /** What the agent's terminal shows below its input box: its mode, notices, model and tokens. */
  footer: string[];
  /** What the agent shows on its screen in place of its input box (a panel, a picker), when it
   * does: its text, and the same with colours (SGR) when they are meant for a light background. */
  panel: { lines: string[]; light: string[] | null } | null;
  /** What it printed on its screen for commands from a chat and kept nowhere, oldest first. */
  printed: Printed[];
}

export interface Queued {
  id: number;
  text: string;
  /** When it was queued, in milliseconds since the epoch; 0 for a queue saved before. */
  at?: number;
}

/** What an agent printed on its screen for a command and kept in no conversation file. */
export interface Printed {
  id: number;
  command: string;
  /** What it printed, or with `screen`, what its screen showed above its input box after. */
  lines: string[];
  /** What it printed could not be told apart from the rest of its screen. */
  screen: boolean;
  /** How many events its conversation had: the printout comes after them. */
  after: number;
}

export interface TermMeta {
  t: "term.meta";
  pane: string;
  session: string;
  agent: Agent | null;
  /** The agent draws for a light background. */
  light: boolean;
  history: string;
}

/** A whole screen (`rows`), or the rows that changed since the last frame (`changed`). */
export interface TermFrame {
  t: "term.frame";
  rows?: string[];
  changed?: [number, string][];
  cx: number;
  cy: number;
  w: number;
  h: number;
  cursor: boolean;
  /** tmux is in one of its own modes (copy, choose, clock), so the cursor is tmux's. */
  mode: boolean;
}

/** The tokens of requests to the model, as the agent recorded them. */
export interface Tokens {
  input: number;
  cache_read: number;
  cache_write: number;
  output: number;
}

/** What a conversation has used of its model; see the server's `Usage`. */
/** One connection to mobimux; see the server's `devices::Conn`. Times are seconds since the
 * epoch by the server's clock. */
export interface DeviceConn {
  id: number;
  /** The name of the passkey it unlocked with; null once that passkey is removed. */
  device: string | null;
  /** That passkey's id. */
  key: string | null;
  ip: string;
  /** The tailnet login, through tailscale serve. */
  user: string | null;
  user_agent: string;
  since: number;
  /** When it ended; null while open. */
  until: number | null;
}

export interface Usage {
  model: string | null;
  /** How full the context is; null just after a compaction. */
  context: number | null;
  window: number | null;
  requests: number;
  total: Tokens;
  /** US dollars, when the agent records it. */
  cost: number | null;
  /** The provider of `model`, where the agent names one. */
  provider: string | null;
  /** Compactions so far, which replaced the conversation with a summary. */
  compactions: number;
  /** Prompts so far: the turns, the one under way included. */
  turns: number;
  /** How long the agent has spent on its turns in this conversation, from its transcript. */
  working_secs: number;
  /** The latest turn, the one under way included, and the turn before it. */
  turn: TurnUsage | null;
  previous_turn: TurnUsage | null;
}

/** One turn: from its prompt to the next prompt. */
export interface TurnUsage {
  /** One per step, each sending the whole conversation again. */
  requests: number;
  tokens: Tokens;
  /** How full the context was as the turn began, and at its latest reply; null when not known
   * (before the first reply, and just after a compaction). */
  context_from: number | null;
  context_to: number | null;
  /** How long the agent spent on it: from its prompt to the last thing it recorded. */
  secs: number;
  /** US dollars, when the agent records it. */
  cost: number | null;
}

/** A page an agent filled for its session: plain text only. */
export interface Board {
  id: number;
  title: string;
  views: BoardView[];
  /** auto: two views side by side where they fit; split: every view at once; single: one. */
  layout: "auto" | "single" | "split";
  /** The view shown. */
  view: number;
  /** Where the agent last pointed: an item's number, or a `data-id`; `n` grows each time. */
  focus: { view: number; target: string; n: number } | null;
  /** Grows each time the agent or the user's words move it. */
  opened: number;
  /** Off every screen until opened again. */
  closed: boolean;
}

export interface BoardView {
  name: string;
  type: "checklist" | "steps" | "canvas";
  items: { text: string; detail?: string; done?: boolean }[];
  /** The step or stop the user is at. */
  at: number;
  /** The agent's own design; `html`, only sent once for a `rev`, is untrusted: boardCanvas alone
   * may draw it. */
  canvas?: { html: string | null; rev: number; on: string[]; values: Record<string, string> };
}

export type ServerMsg =
  | Tree
  | ChatMeta
  | { t: "chat.dialog"; pane: string; sub: string | null; sig: string; question: string }
  | { t: "chat.reset"; pane: string; sub: string | null; start: number; events: Ev[]; lead: { index: number; text: string } | null; next?: string | null }
  | { t: "chat.append"; pane: string; sub: string | null; events: Ev[] }
  | { t: "chat.older"; pane: string; sub: string | null; start: number; events: Ev[] }
  | { t: "chat.screen"; pane: string; sub: string | null; blocks: Block[] }
  | { t: "chat.export"; pane: string; sub: string | null; text: string }
  | { t: "chat.usage"; pane: string; sub: string | null; usage: Usage }
  /** The devices connected now (oldest first) and the last that were (newest first). */
  | { t: "devices"; this: number; live: DeviceConn[]; past: DeviceConn[]; keys: string[] }
  /** Suggested next prompts for the latest turn; empty while none. */
  | { t: "chat.suggest"; pane: string; sub: string | null; items: string[] }
  /** The session's board; null when it has none. */
  | { t: "chat.board"; pane: string; sub: string | null; board: Board | null }
  /** A prompt not queued, or a queued one not sent: its text goes back to the composer. */
  | { t: "queue.failed"; pane: string; text: string | null; error: string }
  /** A queued prompt taken back. */
  | { t: "queue.taken"; pane: string; id: number; text: string }
  | Status
  | TermMeta
  | TermFrame
  /** Clear this terminal view's local screen and scrollback (a shell's Clear). */
  | { t: "term.clear"; pane: string }
  | { t: "ack"; client: string; seq: number; ok: boolean; error: string | null; conversation?: string | null }
  /** A prompt taken back; `typed` when it had reached the agent already. */
  | { t: "withdrawn"; client: string; seq: number; typed: boolean }
  | { t: "created"; pane: string; agent: string; model: string }
  /** A start refused because its folder `dir` (resolved) does not exist; `create` is the request,
   * to send again with `make_dir` once the owner agrees to create the folder. */
  | { t: "no_folder"; dir: string; create: CreateReq }
  | { t: "past_sessions"; req: number; sessions: PastSession[] }
  | { t: "resumed"; pane: string; read_only: boolean }
  | { t: "session_deleted"; transcript: string; requested: string }
  | { t: "recovery_list"; snapshots: RecoverySnapshot[] }
  | { t: "recovery_backed_up"; saved: boolean; snapshots: RecoverySnapshot[]; error?: string }
  | { t: "recovered"; outcomes: RecoveryOutcome[] }
  | { t: "aside_progress"; pane: string; stage: "summarizing" | "starting" }
  /** The models an agent offers for a new session, as its command line names them; empty when it
   * cannot list them. Answers a request with the same `req`. */
  | { t: "models"; agent: string; req: number; models: string[] }
  | { t: "gone"; pane: string }
  | { t: "error"; text: string; pane?: string; sig?: string }
  | { t: "pong" }
  /** mobimux's answer to the handshake: its build, and whether this page's login is locked. */
  | { t: "hello"; build: string; script: string | null; version: string; push_key: string | null; now: number; locked: boolean }
  /** This phone's notification settings: its defaults, and the sessions with their own (by
   * session key); both null when notifications are off on it. */
  | { t: "push_state"; endpoint: string; prefs: PushPrefs | null; sessions: Record<string, PushPrefs> | null; paused: boolean }
  | { t: "push_tested" }
  /** This page's login is locked: unlock with a passkey. */
  | { t: "locked" }
  | { t: "unlocked" }
  /** A passkey step's options for the browser, and the step's id; for an unlock, the PRF input
   * whose output opens the connections' vault. */
  | { t: "auth_options"; id: string; options: { publicKey: unknown }; prf?: string }
  | GatewayBrief
  | GatewayAnswer
  /** A passkey step refused; `wait` when this address must wait before trying again. */
  | { t: "auth_error"; text: string; wait: boolean }
  | { t: "auth_state"; keys: PasskeyInfo[]; rule: LockRule }
  | { t: "auth_code"; code: string }
  | { t: "auth_confirmed" }
  /** Files and folders completing `text`, a word typed in `pane`'s composer. */
  | { t: "completions"; pane: string | null; text: string; items: { text: string; dir: boolean }[] }
  /** Full details for an expanded subprocess row, or why they could not be read. */
  | { t: "process_info"; pane: string; pid: number; info?: ProcessInfo; error?: string }
  /** Which paths asked about with `look` are files (null: not a file, or not readable). */
  | { t: "found"; pane: string; files: Record<string, FileInfo | null> }
  /** Optional local Jarvis voice stream messages. */
  | { t: "voice.ready"; sid?: number }
  | { t: "voice.audio"; sid?: number; sample_rate: number; pcm16: string }
  | { t: "voice.audio_end"; sid?: number }
  | { t: "voice.interrupt_audio"; sid?: number; by_voice: boolean }
  /** Someone may be talking over Jarvis. Sent again while they go on. */
  | { t: "voice.talk_over"; sid?: number }
  | { t: "voice.exit"; sid?: number }
  | { t: "voice.error"; sid?: number; text: string }
  | { t: "voice.test_audio"; sample_rate: number; pcm16: string }
  | { t: "voice.test_error"; text: string }
  | { t: "voice.speaker_enrolled"; sample: VoiceSampleSummary }
  | { t: "voice.speaker_tested"; status: SpeakerStatus; confidence: number | null; duration_ms: number; reason: string | null }
  | { t: "voice.speaker_error"; text: string }
  | { t: "voice.read_audio"; id: number; sample_rate: number; pcm16: string }
  | { t: "voice.read_end"; id: number }
  | { t: "voice.read_error"; id: number; text: string }
  /** Always-listening Jarvis mode stream messages. */
  | {
      t: "jarvis.state";
      sid?: number;
      mode: "standby" | "engaged";
      phase: string;
      heard?: string | null;
      spoken?: string | null;
      awaiting_sleep?: boolean;
    }
  | { t: "jarvis.wake"; sid?: number }
  /** The wake phrase was heard while Jarvis was listening already. */
  | { t: "jarvis.acknowledge"; sid?: number }
  | { t: "jarvis.sleep"; sid?: number }
  | {
      t: "jarvis.attached";
      sid?: number;
      pane: string | null;
      session_name: string | null;
      dialog?: Dialog | null;
    }
  | { t: "jarvis.reply"; sid?: number; text: string }
  | { t: "jarvis.history"; notes: JarvisNote[]; clips: JarvisClip[] }
  | { t: "jarvis.clip_saved"; id: number }
  | { t: "jarvis.prompted"; sid?: number; pane: string };

/** A file on the server: its kind, read from its content, and its size in bytes. */
export interface FileInfo {
  mime: string;
  size: number;
}

/** When a login locks again. */
export type LockRule = "daily" | "away" | "open";

/** A passkey set up for this server. */
export interface PasskeyInfo {
  id: string;
  name: string;
  created: number;
  last_used: number;
  /** This page's login was made with it. */
  this: boolean;
}

/** What this phone wants to be notified about. */
export interface PushPrefs {
  /** An agent waits on a question or a permission prompt. */
  asking: boolean;
  /** Every reply an agent writes. */
  replies: boolean;
  /** An agent stopped working. */
  stopped: boolean;
  /** A shell session's terminal rang the bell. */
  bell: boolean;
  /** A follow-up run's reviewers all finished. */
  followups: boolean;
}

/** The connections' vault: never made, locked (after a restart, until a passkey opens it), or open. */
export type VaultStatus = "missing" | "locked" | "open";

/** A class of tools, granted as one. */
export type ToolClass = "read" | "write" | "outbound";

/** Whether a class of tools runs. */
export type Grant = "allowed" | "ask" | "denied";

/** A call waiting for the owner's answer. */
/** What becomes of a call the owner does not answer: refused, or run this once. */
export type Silence = "deny" | "once";

export interface GatewayPending {
  id: string;
  at: number;
  agent: string;
  session: string | null;
  connection: string;
  tool: string;
  class: ToolClass;
  voice_gate_reason?: string | null;
  allow_always?: boolean;
  /** Its arguments, whom it reaches first, each cut short (`cut`). */
  args: { name: string; value: string; cut: boolean }[];
  /** Set when the connection's server (`from`) asks, not mobimux: `choices` are the answers, and
   * `message` (Markdown) says what the call would do. */
  question?: { from: string; message: string; cut: boolean; title: string | null; choices: string[] };
  /** What happens if nobody answers within `left_ms` of this message. */
  then: Silence;
  left_ms: number;
}

/** What every page hears of the gateway: whether it needs the owner. */
export interface GatewayBrief {
  t: "gateway_brief";
  /** Counts changes to what the Connections page shows (other than the log). */
  generation: number;
  /** Calls logged since mobimux started. */
  calls: number;
  vault: VaultStatus;
  connections: number;
  pending: GatewayPending[];
  /** Calls waiting for the vault to open. */
  waiting_unlock: number;
  /** Accounts that need a sign-in again. */
  problems: number;
}

export interface GatewayAccount {
  id: string;
  kind: "google" | "oauth";
  email: string | null;
  signed_in: boolean;
  problem: string | null;
}

export interface GatewayTool {
  name: string;
  title: string | null;
  class: ToolClass;
  /** The class is mobimux's own guess, not the owner's. */
  auto: boolean;
}

/** Whether one agent sees a connection: `chosen` is the owner's choice (else automatic), `own`
 * the agent's own server for the same upstream, which hides it automatically. */
export interface GatewayOffer {
  agent: string;
  own: string | null;
  chosen: boolean | null;
}

export interface GatewayConnection {
  name: string;
  description: string;
  account: string | null;
  upstream: { kind: "remote"; url: string } | { kind: "google_drive" };
  tools: GatewayTool[];
  tools_error: string | null;
  grants: Record<ToolClass, Grant>;
  agents: GatewayOffer[];
  /** Whether Jarvis knows how to use it, and whether the owner lets it. */
  jarvis: { fits: boolean; on: boolean };
}

/** An agent that takes MCP servers, and whether mobimux's is among them. */
export interface GatewayAgent {
  id: string;
  installed: boolean;
  registered: boolean;
  /** When its own servers were last listed (seconds). */
  checked: number | null;
  error: string | null;
  /** Its own servers' names, mobimux's aside. */
  servers: string[] | null;
}

/** The Connections page's whole state. */
export interface GatewayState {
  t: "gateway";
  id: number;
  generation: number;
  vault: VaultStatus;
  /** This page's passkey opens the vault. */
  unlocks_here: boolean;
  accounts: GatewayAccount[];
  connections: GatewayConnection[];
  agents: GatewayAgent[];
  /** The path the authorization servers send the browser back to. */
  callback: string;
  unanswered: { then: Silence; secs: number };
}

/** One call in the log. */
export interface GatewayEntry {
  at: number;
  agent: string;
  session: string | null;
  connection: string;
  tool: string;
  class: ToolClass | null;
  outcome: "ok" | "failed" | "denied" | "refused" | "timeout" | "cancelled";
  /** It ran because the owner did not answer in time. */
  unanswered?: boolean;
  ids: string[];
  ms: number;
}

/** The answer to one request of the Connections page, by its `id`. */
export type GatewayAnswer =
  | GatewayState
  | { t: "gateway_error"; id: number; text: string }
  /** Open this address to sign in. */
  | { t: "gateway_sign_in"; id: number; url: string }
  | { t: "gateway_vault_options"; id: number; step: string; options: { publicKey: unknown }; prf: string }
  /** The newest calls asked for, newest first, and how many the log holds. */
  | { t: "gateway_log"; id: number; entries: GatewayEntry[]; total: number }
  /** The server asks for a sign-in, and the connections are locked: unlock them, then ask again. */
  | { t: "gateway_unlock_first"; id: number };
