// Notifications on this phone: subscribing with the browser's push service against the server's
// key, and telling the server what to send. The server keeps the subscription; the phone keeps
// nothing but the browser's own.

import { conn } from "./conn";
import { h, toast } from "./dom";
import { bellIcon, bellOffIcon } from "./icons";
import type { PushPrefs } from "./types";

export const DEFAULT_PREFS: PushPrefs = { asking: true, replies: false, stopped: false, bell: true, followups: true };

/** The agent notifications: their switch's label and hint. */
export const PREF_ROWS: [keyof PushPrefs, string, string][] = [
  ["asking", "When an agent needs you", "A question or a permission prompt waits."],
  ["replies", "Every reply", "Each message an agent writes, even while it works on."],
  ["stopped", "When an agent stops", "It finished working, with its last message."],
  ["followups", "When follow-up reviews finish", "Every reviewer switched on for the session is done."],
];

/** The shell-only notification. Kept apart from the agent rows: an agent session's ⚙ does not
 * offer it, and a shell's does not offer the agent rows. */
export const BELL_PREF_ROW: [keyof PushPrefs, string, string] = [
  "bell",
  "When a shell rings the bell",
  "A shell session's terminal sent a bell (BEL).",
];

/** What a set of switches says, in a few words. A shell session only has the bell; an agent
 * session only the agent rows. */
export function prefsSummary(p: PushPrefs, kind: "agent" | "shell" | "all" = "all"): string {
  const on = [
    kind !== "shell" && p.asking ? "needs you" : "",
    kind !== "shell" && p.replies ? "every reply" : "",
    kind !== "shell" && p.stopped ? "stops" : "",
    kind !== "agent" && p.bell ? "bell" : "",
    kind !== "shell" && p.followups ? "follow-ups" : "",
  ].filter(Boolean);
  return on.length ? on.join(", ") : "none";
}

/** A session key (`server/session`) as shown: the session, and its tmux server unless the default. */
export function sessionLabel(key: string): string {
  const at = key.indexOf("/");
  const server = key.slice(0, at);
  const name = key.slice(at + 1);
  return server === "default" ? name : `${name} (tmux: ${server})`;
}

/** Why this browser cannot get notifications from mobimux, or null if it can. */
export function unsupported(): string | null {
  if (!window.isSecureContext) return "Notifications need the page to be opened over HTTPS.";
  if (!("serviceWorker" in navigator) || !("PushManager" in window) || !("Notification" in window)) {
    return "This browser cannot show notifications from a web page.";
  }
  if (conn.pushKey === null) return "Notifications are not available on this server.";
  return null;
}

export function blocked(): boolean {
  return "Notification" in window && Notification.permission === "denied";
}

function keyBytes(b64: string): Uint8Array<ArrayBuffer> {
  const s = atob(b64.replace(/-/g, "+").replace(/_/g, "/").padEnd(Math.ceil(b64.length / 4) * 4, "="));
  return Uint8Array.from(s, (c) => c.charCodeAt(0));
}

function sameKey(a: ArrayBuffer | null, b: Uint8Array): boolean {
  if (!a || a.byteLength !== b.length) return false;
  const x = new Uint8Array(a);
  return x.every((v, i) => v === b[i]);
}

/** This browser's push subscription for the server's current key, if it has one. */
export async function subscription(): Promise<PushSubscription | null> {
  if (unsupported() || !conn.pushKey) return null;
  const reg = await navigator.serviceWorker.ready;
  const sub = await reg.pushManager.getSubscription();
  return sub && sameKey(sub.options.applicationServerKey, keyBytes(conn.pushKey)) ? sub : null;
}

/** Asks for permission if needed, subscribes, and hands the subscription to the server. */
export async function enable(prefs: PushPrefs): Promise<void> {
  const key = conn.pushKey;
  if (!key) throw new Error("Notifications are not available on this server.");
  if ((await Notification.requestPermission()) !== "granted") {
    throw new Error("Notifications are blocked for mobimux in this browser.");
  }
  const reg = await navigator.serviceWorker.ready;
  // A subscription made against an older key of the server cannot be used: start again.
  const old = await reg.pushManager.getSubscription();
  if (old && !sameKey(old.options.applicationServerKey, keyBytes(key))) await old.unsubscribe();
  const sub = await reg.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: keyBytes(key) });
  const json = sub.toJSON();
  conn.send({ t: "push_subscribe", endpoint: sub.endpoint, p256dh: json.keys?.p256dh ?? "", auth: json.keys?.auth ?? "", prefs });
}

export async function disable(): Promise<void> {
  const reg = await navigator.serviceWorker.ready;
  const sub = await reg.pushManager.getSubscription();
  if (!sub) return;
  conn.send({ t: "push_unsubscribe", endpoint: sub.endpoint });
  await sub.unsubscribe();
}

/** The home page's bell: this device's notifications at a tap, without a question. On, a tap
 * pauses them (its settings are kept); paused, a tap resumes them; off, a tap turns them on with
 * the usual settings (the browser asks its permission the first time). Hidden where notifications
 * cannot work. */
export function notifyBell(): { el: HTMLElement; stop: () => void } {
  const el = h("button", { class: "icon bell", hidden: true }) as HTMLButtonElement;
  let endpoint: string | null = null;
  let state: "off" | "on" | "paused" | "unknown" = "unknown";
  let busy = false;
  let lookSeq = 0;
  const LABELS = {
    on: "Notifications on: tap to pause them on this device",
    paused: "Notifications paused on this device: tap to resume",
    off: "Notifications off on this device: tap to turn them on",
    unknown: "Checking this device's notifications",
  };
  function draw() {
    el.hidden = state === "unknown" || conn.pushKey === undefined || unsupported() !== null;
    el.replaceChildren(state === "on" ? bellIcon() : bellOffIcon());
    el.title = LABELS[state];
    el.setAttribute("aria-label", LABELS[state]);
    el.classList.toggle("muted", state !== "on");
    el.classList.toggle("on", state === "on");
    el.disabled = busy;
  }
  /** Finds this browser's subscription and asks the server what it gets. */
  async function look() {
    const seq = ++lookSeq;
    const sub = await subscription().catch(() => null);
    if (seq !== lookSeq) return;
    // hello has not arrived yet: wait for it rather than calling the bell off.
    if (conn.pushKey === undefined) return;
    endpoint = sub?.endpoint ?? null;
    if (endpoint) conn.send({ t: "push_get", endpoint });
    else state = "off";
    draw();
  }
  el.onclick = async () => {
    if (busy) return;
    if (state === "off" || !endpoint) {
      busy = true;
      draw();
      try {
        await enable(DEFAULT_PREFS);
        toast("Notifications on for this device");
      } catch (e) {
        toast(e instanceof Error ? e.message : String(e), "error");
      }
      busy = false;
      await look();
      return;
    }
    const pause = state === "on";
    conn.send({ t: "push_pause", endpoint, paused: pause });
    toast(pause ? "Notifications paused on this device" : "Notifications on again");
  };
  const off = conn.on((m) => {
    if (m.t === "push_state" && m.endpoint === endpoint) {
      state = !m.prefs ? "off" : m.paused ? "paused" : "on";
      draw();
    }
    // hello's push key is stored before listeners run, so this lookup uses the new server.
    if (m.t === "hello") void look();
  });
  const offStatus = conn.onStatus((online) => {
    if (online) void look();
  });
  void look();
  return {
    el,
    stop: () => {
      off();
      offStatus();
    },
  };
}

/** Closes the notifications from a pane, as reading a conversation clears its messages. */
export function clearNotifications(pane: string) {
  if (!("serviceWorker" in navigator)) return;
  navigator.serviceWorker.ready
    .then((reg) => reg.getNotifications({ tag: pane }))
    .then((list) => list.forEach((n) => n.close()))
    .then(syncBadge)
    .catch(() => {});
}

/** Puts the number of mobimux notifications on screen on the installed app's icon, where the
 * system shows such numbers (not Android, whose launcher shows a dot of its own). The service
 * worker does the same as they come and go; the page does it for those it closes, and when it
 * comes into view, for those the system cleared. */
export async function syncBadge() {
  if (!("setAppBadge" in navigator) || !("serviceWorker" in navigator)) return;
  try {
    const n = (await (await navigator.serviceWorker.ready).getNotifications()).length;
    await (n ? navigator.setAppBadge(n) : navigator.clearAppBadge());
  } catch {
    // A badge is a nicety: one that cannot be set is left as it was.
  }
}
