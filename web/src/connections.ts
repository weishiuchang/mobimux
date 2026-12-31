// Connections, the part on every page: the sheet for a call that waits for the owner's approval,
// a bar while a call waits for an answer or for the connections to be unlocked, the sign-in's way back
// (`/oauth/callback`), and the requests the Connections page (connectionsPage.ts, loaded when it
// opens) makes. The owner's accounts elsewhere are reached by the agents on mobimux's machine
// through its MCP server (see MCP.md).

import { conn } from "./conn";
import { h, toast } from "./dom";
import { renderSharedMarkdown } from "./markdown";
import { clearNotifications } from "./notifications";
import { getPasskey } from "./passkey";
import { openSheetClass } from "./sheet";
import type { GatewayAnswer, GatewayBrief, GatewayPending, GatewayState, ServerMsg, ToolClass } from "./types";

/** The classes of tools, each with what it covers on a connection mobimux knows no better. */
export const CLASSES: { id: ToolClass; name: string; hint: string }[] = [
  { id: "read", name: "Read", hint: "Search, read and list." },
  { id: "write", name: "Write", hint: "Make, change or remove things." },
  { id: "outbound", name: "Send to others", hint: "Reach other people: send, share or invite." },
];
export const className = (c: ToolClass) => CLASSES.find((x) => x.id === c)?.name ?? c;

// ---- Requests ----

let nextId = 1;
const ANSWERS = new Set(["gateway", "gateway_error", "gateway_sign_in", "gateway_vault_options", "gateway_log", "gateway_unlock_first"]);
const isAnswer = (m: ServerMsg): m is GatewayAnswer => ANSWERS.has(m.t);

/** Sends one request of the Connections page and waits for its answer. `ms` for slow ones:
 * listing an agent's own servers checks each of them. */
export function ask(req: object, ms = 60_000): Promise<GatewayAnswer> {
  if (!conn.online) return Promise.reject(new Error("Not connected to mobimux: try again in a moment."));
  const id = nextId++;
  return new Promise((resolve, reject) => {
    const timer = window.setTimeout(() => {
      off();
      reject(new Error("mobimux did not answer."));
    }, ms);
    const off = conn.on((m) => {
      if (!isAnswer(m) || m.id !== id) return;
      clearTimeout(timer);
      off();
      if (m.t === "gateway_error") reject(new Error(m.text));
      else resolve(m);
    });
    conn.send({ t: "gateway", id, req });
  });
}

/** The state after a request, or an error when the answer was another. */
export async function askState(req: object, ms?: number): Promise<GatewayState> {
  const r = await ask(req, ms);
  if (r.t !== "gateway") throw new Error("mobimux answered out of turn.");
  return r;
}

/** Opens (or makes) the connections' vault with this device's passkey, returning the new state. */
export async function unlockConnections(): Promise<GatewayState> {
  const r = await ask({ op: "vault_start" });
  if (r.t !== "gateway_vault_options") throw new Error("mobimux answered out of turn.");
  const { credential, prf } = await getPasskey(r.options, r.prf);
  if (!prf) throw new Error("This passkey cannot lock connections: it gives no WebAuthn PRF secret. Use a device whose passkey can, or replace this one: on another device, open Settings, Passkey lock, remove this device's passkey and choose Add another device, then set this device up with the code.");
  const next = await askState({ op: "vault_finish", step: r.step, credential, prf });
  toast("Connections unlocked");
  return next;
}

/** Goes to an authorization server's sign-in page; it sends the browser back to the callback. */
export function signInAt(r: GatewayAnswer) {
  if (r.t !== "gateway_sign_in") throw new Error("mobimux answered out of turn.");
  location.assign(r.url);
}

// ---- The way back from a sign-in ----

/** A sign-in's answer from the address, until an unlocked page hands it to mobimux. */
let callback: { state: string; code: string | null; iss: string | null; error: string | null } | null = null;
if (location.pathname === "/oauth/callback") {
  const q = new URLSearchParams(location.search);
  const state = q.get("state");
  if (state) callback = { state, code: q.get("code"), iss: q.get("iss"), error: q.get("error_description") ?? q.get("error") };
  // The code leaves the address (and the history) at once.
  history.replaceState(null, "", "/#/connections");
}

async function finishSignIn() {
  const c = callback;
  if (!c) return;
  callback = null;
  try {
    if (c.code) {
      await askState({ op: "signed_in", state: c.state, code: c.code, iss: c.iss }, 120_000);
      toast("Signed in");
    } else {
      await ask({ op: "sign_in_failed", state: c.state, error: c.error ?? "" });
    }
  } catch (e) {
    toast(e instanceof Error ? e.message : String(e), "error");
  }
}

// ---- On every page: what waits for the owner ----

let brief: GatewayBrief | null = null;
/** When it came (ms): what is left of a call's wait counts from here. */
let briefAt = 0;
const briefListeners = new Set<() => void>();

/** What the gateway needs of the owner, as the server last said; null while locked out. */
export function gatewayBrief(): GatewayBrief | null {
  return brief;
}

/** Calls `l` whenever the brief changes. */
export function onGatewayBrief(l: () => void): () => void {
  briefListeners.add(l);
  return () => briefListeners.delete(l);
}

const bar = h("div", { class: "gateway-bar", role: "status", hidden: true });
document.body.append(bar);
// The page ends where the bar starts, so that it covers nothing.
new ResizeObserver(() => {
  document.documentElement.style.setProperty("--gateway-h", `${bar.offsetHeight}px`);
  document.body.classList.toggle("has-gateway-bar", !bar.hidden);
}).observe(bar);
/** Calls the owner put off answering (the sheet closed without an answer). */
const putOff = new Set<string>();
let sheetFor: string | null = null;
/** For this long after the approval sheet opens its buttons do nothing (ms): it can open under a
 * finger that is typing. */
const TAP_GUARD_MS = 700;
/** The last call the device buzzed for. */
let buzzedFor: string | null = null;
let closeSheet: (() => Promise<void>) | null = null;

/** A server's message. It can quote what an agent wrote, so no link in it can be followed, and
 * each shows where it leads. */
function serverMessage(text: string): HTMLElement {
  const div = renderSharedMarkdown(text);
  div.classList.add("gateway-message");
  for (const a of div.querySelectorAll("a")) {
    const shown = a.textContent ?? "";
    const to = a.getAttribute("href") ?? "";
    // An address written out was only made a link here: `mailto:` or `http://` put before it.
    a.replaceWith(to.replace(/^(mailto:|https?:\/\/)/, "") === shown || to === shown ? shown : `${shown} (${to})`);
  }
  return div;
}

/** What happens to a call left unanswered, counting down while it is on the page. */
function countdown(p: GatewayPending): HTMLElement {
  const ends = briefAt + p.left_ms;
  const line = h("span", { class: "gateway-countdown" });
  const draw = () => {
    const s = Math.max(0, Math.ceil((ends - Date.now()) / 1000));
    line.textContent = `${p.then === "once" ? "Runs this once" : "Refused"} in ${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")} if you don't answer.`;
  };
  draw();
  const timer = window.setInterval(() => (line.isConnected ? draw() : clearInterval(timer)), 1000);
  return line;
}

/** Why a call is refused when its time is up, whatever the owner's setting for unanswered calls. */
function ownAnswerOnly(p: GatewayPending): HTMLElement | null {
  const why = p.question ? `${p.question.from} accepts only your own answer` : p.voice_gate_reason ? "This may not be your voice" : null;
  return why ? h("p", { class: "hint" }, `${why}, so your "If I don't answer" setting is not used here.`) : null;
}

function showApproval(p: GatewayPending) {
  sheetFor = p.id;
  if (buzzedFor !== p.id && document.visibilityState === "visible") {
    buzzedFor = p.id;
    navigator.vibrate?.([150, 100, 150]);
  }
  const who = p.session ? `${p.agent} in ${p.session}` : p.agent;
  const openedAt = performance.now();
  const answer = (a: "allow" | "once" | "deny" | { choice: number }) => {
    if (performance.now() - openedAt < TAP_GUARD_MS) return;
    void close().then(() =>
      ask({ op: "answer", id: p.id, answer: a }).catch((e: Error) => toast(e.message, "error")),
    );
  };
  const args = p.args.length
    ? h(
        "dl",
        { class: "gateway-args" },
        ...p.args.flatMap((a) => [h("dt", null, a.name), h("dd", null, a.cut ? `${a.value}…` : a.value)]),
      )
    : h("p", { class: "hint" }, "No arguments.");
  const q = p.question;
  const close = openSheetClass(
    "approval-sheet",
    h("h2", { role: "alert" }, "Needs your approval"),
    h("p", { class: "sheet-sub" }, `${p.connection}: ${className(p.class)}`),
    h("p", { class: "sheet-text" }, `${who} wants to run ${p.tool}.${q ? ` ${q.from} asks you first:` : ""}`),
    ...(q ? questionParts(q, args, answer) : approvalParts(p, args, answer)),
    ownAnswerOnly(p),
    countdown(p),
  );
  closeSheet = close;
  void close.done.then(() => {
    // Closed without an answer: the bar offers it again.
    if (brief?.pending.some((x) => x.id === p.id)) putOff.add(p.id);
    sheetFor = null;
    closeSheet = null;
    showBrief();
  });
}

/** What a server's own question shows: its message and its choices. */
function questionParts(q: NonNullable<GatewayPending["question"]>, args: HTMLElement, answer: (a: "deny" | { choice: number }) => void) {
  return [
    q.message ? serverMessage(q.cut ? `${q.message}…` : q.message) : null,
    h("details", { class: "gateway-tools", open: !q.message }, h("summary", null, "What the agent sent"), args),
    q.title ? h("p", { class: "sheet-text" }, q.title) : null,
    q.choices.length > 1 ? h("p", { class: "hint" }, `Your choice goes to ${q.from}, which keeps any "always" itself.`) : null,
    h(
      "div",
      { class: "sheet-actions" },
      h("button", { class: "danger-btn", onclick: () => answer("deny") }, "Don't allow"),
      ...q.choices.map((c, i) => h("button", { class: i ? undefined : "primary", onclick: () => answer({ choice: i }) }, c)),
    ),
  ];
}

/** What a call in a class that asks shows: its arguments, and whether to allow it. */
function approvalParts(p: GatewayPending, args: HTMLElement, answer: (a: "allow" | "once" | "deny") => void) {
  const allowAlways = p.allow_always !== false;
  return [
    p.voice_gate_reason ? h("p", { class: "gateway-voice-gate", role: "alert" }, p.voice_gate_reason) : null,
    args,
    allowAlways
      ? h(
          "p",
          { class: "hint" },
          `Allow always lets every ${className(p.class).toLowerCase()} call on ${p.connection} run from now on.${
            p.voice_gate_reason ? " During this voice-gated turn, Allow always still requires approval for the rest of this turn." : ""
          }`,
        )
      : null,
    h(
      "div",
      { class: "sheet-actions" },
      h("button", { class: "danger-btn", onclick: () => answer("deny") }, "Deny"),
      h("button", { class: allowAlways ? undefined : "primary", onclick: () => answer("once") }, allowAlways ? "Just this once" : "Allow this call"),
      allowAlways ? h("button", { class: "primary", onclick: () => answer("allow") }, "Allow always") : null,
    ),
  ];
}

function showBrief() {
  const pending = brief?.pending ?? [];
  for (const id of [...putOff]) if (!pending.some((p) => p.id === id)) putOff.delete(id);
  if (sheetFor && !pending.some((p) => p.id === sheetFor)) void closeSheet?.();
  const next = pending.find((p) => !putOff.has(p.id));
  if (!sheetFor && next) showApproval(next);
  const waiting = pending.filter((p) => putOff.has(p.id));
  const locked = (brief?.waiting_unlock ?? 0) > 0 && brief?.vault !== "open";
  bar.replaceChildren();
  bar.hidden = !waiting.length && !locked;
  if (waiting.length) {
    bar.append(
      h("span", null, waiting.length === 1 ? "An agent waits for your answer." : `${waiting.length} calls wait for your answer.`, " ", countdown(waiting[0])),
      h("button", { class: "primary", onclick: () => (putOff.delete(waiting[0].id), showBrief()) }, "Answer"),
    );
  } else if (locked) {
    bar.append(
      h("span", null, "An agent waits for your connections to be unlocked."),
      h("button", { class: "primary", onclick: () => void unlockConnections().catch((e: Error) => toast(e.message, "error")) }, "Unlock"),
    );
  }
}

conn.on((m: ServerMsg) => {
  if (m.t !== "gateway_brief") return;
  const waited = (b: GatewayBrief | null) => !!b && b.pending.length + b.waiting_unlock > 0;
  if (waited(brief) && !waited(m)) clearNotifications("gateway");
  brief = m;
  briefAt = Date.now();
  showBrief();
  for (const l of briefListeners) l();
  void finishSignIn();
});
conn.onLocked(() => {
  brief = null;
  showBrief();
  for (const l of briefListeners) l();
});

