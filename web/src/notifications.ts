// Notifications on this phone: subscribing with the browser's push service against the server's
// key, and telling the server what to send. The server keeps the subscription; the phone keeps
// only whether the user explicitly turned notifications off or dismissed the initial prompt.

import { conn } from "./conn";
import { h, toast } from "./dom";
import { bellIcon, bellOffIcon } from "./icons";
import { JARVIS_RELEASE_NOTIFY_TAG, jarvisReleaseNotifyEnabled } from "./jarvisstate";
import { autoEnableAction, DEFAULT_PREFS, type AutoNotifyState } from "./notifydefaults";
import type { PushPrefs } from "./types";

export { DEFAULT_PREFS };

const AUTO_KEY = "mobimux.notifyAuto";

function readAutoState(): AutoNotifyState {
  try {
    const v = localStorage.getItem(AUTO_KEY);
    return v === "off" || v === "dismissed" ? v : null;
  } catch {
    return null;
  }
}

function writeAutoState(v: AutoNotifyState) {
  try {
    if (v === null) localStorage.removeItem(AUTO_KEY);
    else localStorage.setItem(AUTO_KEY, v);
  } catch {
    // Storage unavailable (private mode); the in-memory guard still prevents repeat prompts.
  }
}

const subListeners = new Set<(endpoint: string | null) => void>();

/** Runs whenever this page subscribes or unsubscribes push notifications, so open controls
 * (the home bell, Settings, and session sheets) update immediately without a reload. */
export function onSubscriptionChange(fn: (endpoint: string | null) => void): () => void {
  subListeners.add(fn);
  return () => subListeners.delete(fn);
}

function notifySubListeners(endpoint: string | null) {
  for (const fn of subListeners) fn(endpoint);
}

let enabling: Promise<string> | null = null;
let disarmGesture: (() => void) | null = null;

function clearGesture() {
  disarmGesture?.();
  disarmGesture = null;
}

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

/** Subscribes this browser with the server's current key once permission is granted.
 * `canSend` is rechecked right before touching the browser or socket so a late lock/disconnect
 * never sends `push_subscribe` while locked. */
async function subscribeWithGrantedPermission(
  key: string,
  prefs: PushPrefs,
  canSend?: () => boolean,
): Promise<string | null> {
  const reg = await navigator.serviceWorker.ready;
  if (canSend && !canSend()) return null;
  // A subscription made against an older key of the server cannot be used: start again.
  const old = await reg.pushManager.getSubscription();
  if (canSend && !canSend()) return null;
  const matchedOld = old && sameKey(old.options.applicationServerKey, keyBytes(key));
  if (old && !matchedOld) await old.unsubscribe();
  if (canSend && !canSend()) return null;
  const sub = await reg.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: keyBytes(key) });
  if (canSend && !canSend()) {
    if (!matchedOld) await sub.unsubscribe().catch(() => {});
    return null;
  }
  const json = sub.toJSON();
  // Update open views' expected endpoint synchronously before sending push_subscribe so they
  // receive the server's push_state reply directly without issuing a duplicate push_get.
  notifySubListeners(sub.endpoint);
  conn.send({ t: "push_subscribe", endpoint: sub.endpoint, p256dh: json.keys?.p256dh ?? "", auth: json.keys?.auth ?? "", prefs });
  return sub.endpoint;
}

/** Asks for permission if needed, subscribes, and hands the subscription to the server.
 * Permission is requested before any `await` so browsers preserve user activation. */
export function enable(prefs: PushPrefs): Promise<void> {
  clearGesture();
  writeAutoState(null);
  const key = conn.pushKey;
  if (!key) return Promise.reject(new Error("Notifications are not available on this server."));
  if (!conn.online || conn.locked) {
    return Promise.reject(new Error("Connect and unlock mobimux before turning notifications on."));
  }
  if (enabling) {
    return enabling.then((ep) => {
      if (!ep) throw new Error("Notifications did not finish turning on. Try again.");
    });
  }
  const perm = Notification.requestPermission();
  const canSend = () => !conn.locked && conn.online && conn.pushKey === key && readAutoState() === null;
  const run = (async () => {
    if ((await perm) !== "granted") {
      writeAutoState("dismissed");
      throw new Error("Notifications are blocked for mobimux in this browser.");
    }
    const ep = await subscribeWithGrantedPermission(key, prefs, canSend);
    if (ep === null) {
      throw new Error("Connection changed before notifications finished turning on. Try again.");
    }
    return ep;
  })();
  enabling = run;
  return run
    .then(() => undefined)
    .finally(() => {
      if (enabling === run) enabling = null;
    });
}

export async function disable(): Promise<void> {
  clearGesture();
  writeAutoState("off");
  const reg = await navigator.serviceWorker.ready;
  const sub = await reg.pushManager.getSubscription();
  if (!sub) {
    notifySubListeners(null);
    return;
  }
  conn.send({ t: "push_unsubscribe", endpoint: sub.endpoint });
  await sub.unsubscribe();
  notifySubListeners(null);
}

/** Turns notifications on by default with DEFAULT_PREFS for newly unlocked devices that have not
 * opted out or dismissed the permission prompt. Runs once at page startup. */
export function watchDefaultNotifications(): () => void {
  /** The push key this page already settled (subscribed, dismissed, or failed on this load). */
  let doneForKey: string | null = null;
  let seq = 0;
  let stopped = false;
  let waitingOnEnabling: Promise<string> | null = null;

  async function runAutoSubscribe(key: string, permissionPromise: Promise<NotificationPermission>) {
    clearGesture();
    if (stopped || enabling || readAutoState() !== null || conn.locked || !conn.online || conn.pushKey !== key || unsupported() !== null) {
      return;
    }
    let retryWhenReady = false;
    const stillReady = () => !stopped && readAutoState() === null && !conn.locked && conn.online && conn.pushKey === key;
    const run = (async () => {
      const perm = await permissionPromise;
      if (perm !== "granted") {
        writeAutoState("dismissed");
        doneForKey = key;
        return "";
      }
      if (readAutoState() !== null) {
        doneForKey = key;
        return "";
      }
      if (!stillReady()) {
        retryWhenReady = true;
        return "";
      }
      const existing = await subscription().catch(() => null);
      if (readAutoState() !== null) {
        doneForKey = key;
        return "";
      }
      if (!stillReady()) {
        retryWhenReady = true;
        return "";
      }
      if (existing) {
        doneForKey = key;
        return existing.endpoint;
      }
      const ep = await subscribeWithGrantedPermission(key, DEFAULT_PREFS, stillReady);
      if (ep === null) {
        if (readAutoState() === null) retryWhenReady = true;
        else doneForKey = key;
        return "";
      }
      doneForKey = key;
      return ep;
    })();
    enabling = run;
    try {
      await run;
    } catch {
      // Transient push-service failure (offline, headless test): avoid repeat tries for this key on this load.
      doneForKey = key;
    } finally {
      if (enabling === run) enabling = null;
      if (!stopped && (retryWhenReady || (conn.pushKey && conn.pushKey !== key)) && conn.online && !conn.locked && conn.pushKey) {
        void check();
      }
    }
  }

  function armGesture(key: string) {
    if (stopped || disarmGesture || doneForKey === key) return;
    const onClick = (ev: MouseEvent) => {
      const target = ev.target instanceof Element ? ev.target : null;
      // Let explicit notification controls drive their own enable/toast flow.
      if (target?.closest(".bell, [data-notify-master]")) return;
      clearGesture();
      if (stopped || doneForKey === key || enabling || readAutoState() !== null || conn.locked || !conn.online || conn.pushKey !== key) return;
      if (unsupported() !== null || blocked()) return;
      // Invoke requestPermission synchronously inside the click event so Safari/Chrome keep user activation.
      void runAutoSubscribe(key, Notification.requestPermission());
    };
    window.addEventListener("click", onClick, true);
    disarmGesture = () => window.removeEventListener("click", onClick, true);
  }

  async function check() {
    if (stopped) return;
    const id = ++seq;
    const key = conn.pushKey;
    if (!key || doneForKey === key) return;
    if (enabling) {
      const current = enabling;
      if (waitingOnEnabling !== current) {
        waitingOnEnabling = current;
        void current
          .catch(() => "")
          .finally(() => {
            if (waitingOnEnabling === current) waitingOnEnabling = null;
            if (!stopped) void check();
          });
      }
      return;
    }
    if (conn.locked || !conn.online || unsupported() !== null) {
      clearGesture();
      return;
    }
    const sub = await subscription().catch(() => null);
    if (stopped || id !== seq || doneForKey === key || enabling || conn.pushKey !== key) return;
    const action = autoEnableAction({
      supported: unsupported() === null,
      locked: conn.locked,
      online: conn.online,
      hasPushKey: !!conn.pushKey,
      hasSubscription: sub !== null,
      autoState: readAutoState(),
      permission: Notification.permission,
    });
    if (sub !== null) {
      doneForKey = key;
      clearGesture();
      return;
    }
    if (action === "subscribe") {
      void runAutoSubscribe(key, Promise.resolve("granted"));
    } else if (action === "wait-gesture") {
      armGesture(key);
    } else {
      clearGesture();
    }
  }

  const offMsg = conn.on((m) => {
    if (m.t === "locked") clearGesture();
    if (m.t === "hello" && m.push_key !== doneForKey) clearGesture();
    if (m.t === "unlocked") void check();
  });
  const offStatus = conn.onStatus((online) => {
    if (online) void check();
    else clearGesture();
  });
  if (conn.online && !conn.locked) void check();
  return () => {
    stopped = true;
    clearGesture();
    offMsg();
    offStatus();
  };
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
  let stopped = false;
  let lookSeq = 0;
  const LABELS = {
    on: "Notifications on: tap to pause them on this device",
    paused: "Notifications paused on this device: tap to resume",
    off: "Notifications off on this device: tap to turn them on",
    unknown: "Checking this device's notifications",
  };
  function draw() {
    if (stopped) return;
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
    if (stopped) return;
    const seq = ++lookSeq;
    const sub = await subscription().catch(() => null);
    if (stopped || seq !== lookSeq) return;
    // hello has not arrived yet: wait for it rather than calling the bell off.
    if (conn.pushKey === undefined) return;
    endpoint = sub?.endpoint ?? null;
    if (endpoint) conn.send({ t: "push_get", endpoint });
    else state = "off";
    draw();
  }
  el.onclick = async () => {
    if (busy || stopped) return;
    if (state === "off" || !endpoint) {
      busy = true;
      draw();
      let failed = false;
      try {
        await enable(DEFAULT_PREFS);
        toast("Notifications on for this device");
      } catch (e) {
        failed = true;
        toast(e instanceof Error ? e.message : String(e), "error");
      }
      busy = false;
      if (failed) await look();
      else draw();
      return;
    }
    const pause = state === "on";
    conn.send({ t: "push_pause", endpoint, paused: pause });
    toast(pause ? "Notifications paused on this device" : "Notifications on again");
  };
  const off = conn.on((m) => {
    if (stopped) return;
    if (m.t === "push_state" && m.endpoint === endpoint) {
      state = !m.prefs ? "off" : m.paused ? "paused" : "on";
      draw();
    }
    // hello's push key is stored before listeners run, so this lookup uses the new server.
    if (m.t === "hello") void look();
  });
  const offStatus = conn.onStatus((online) => {
    if (online && !stopped) void look();
  });
  const offSub = onSubscriptionChange((ep) => {
    if (stopped) return;
    ++lookSeq;
    endpoint = ep;
    if (!ep) {
      state = "off";
      draw();
    }
  });
  void look();
  return {
    el,
    stop: () => {
      stopped = true;
      off();
      offStatus();
      offSub();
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

/** Closes any leftover Jarvis audio-release notification if the page closed before its timer ran. */
export function clearStaleJarvisReleaseNotifications() {
  if (!jarvisReleaseNotifyEnabled() || !("serviceWorker" in navigator)) return;
  navigator.serviceWorker
    .getRegistration()
    .then((reg) => reg?.getNotifications?.({ tag: JARVIS_RELEASE_NOTIFY_TAG }))
    .then((list) => list?.forEach((n) => n.close()))
    .catch(() => {});
}

/** Puts the number of mobimux notifications on screen on the installed app's icon, where the
 * system shows such numbers (not Android, whose launcher shows a dot of its own). The service
 * worker does the same as they come and go; the page does it for those it closes, and when it
 * comes into view, for those the system cleared. */
export async function syncBadge() {
  if (!("setAppBadge" in navigator) || !("serviceWorker" in navigator)) return;
  try {
    const n = (await (await navigator.serviceWorker.ready).getNotifications()).filter(
      (item) => item.tag !== JARVIS_RELEASE_NOTIFY_TAG,
    ).length;
    await (n ? navigator.setAppBadge(n) : navigator.clearAppBadge());
  } catch {
    // A badge is a nicety: one that cannot be set is left as it was.
  }
}
