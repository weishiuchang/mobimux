// The page's one secure channel to mobimux (channel.ts): reconnects by itself, re-opens the
// current view, and keeps prompts in local storage until the server confirms them, so none is lost
// or typed twice. A prompt still on its way can be taken back to edit, and one that failed can be
// sent again. While the server says this page's login is locked, the channel stays open for the
// passkey steps only, and the page carries on in place once they let it in.

import { connect, HandshakeFailed, type SecureSocket } from "./channel";
import { announcedKey, pinned } from "./keys";
import { JSON_KIND } from "./noise";
import type { ServerMsg } from "./types";

export interface Pending {
  pane: string;
  seq: number;
  text: string;
  /** When it was sent, in milliseconds since the epoch; absent for an older saved outbox. */
  at?: number;
  /** Why it was not sent; the user can send it again. */
  error?: string;
  /** Taken back by the user, waiting for the server to agree. */
  withdrawn?: boolean;
  /** The index the conversation's next event had when it was sent from the chat: the agent's
   * message with the prompt is at or after it. */
  after?: number;
  conversation?: string;
}

type Listener = (m: ServerMsg) => void;

const CLIENT_KEY = "mobimux.client";
const SEQ_KEY = "mobimux.seq";
const OUTBOX_KEY = "mobimux.outbox";
/** Prompts the server typed that the agent's conversation does not show yet. */
const DELIVERED_KEY = "mobimux.delivered";
/** How long a delivered prompt is shown at most while the conversation does not have it. */
const DELIVERED_MAX_MS = 30 * 60 * 1000;

/** A prompt the server typed into the agent, shown until its conversation has it (a working
 * agent takes it in at its next step, or when its turn ends). */
export interface Delivered {
  pane: string;
  seq: number;
  text: string;
  /** When the server confirmed it, in milliseconds since the epoch. */
  at: number;
  /** As the prompt's own `after`. */
  after?: number;
  conversation?: string;
}

function clientId(): string {
  let id = localStorage.getItem(CLIENT_KEY);
  if (!id) {
    id = crypto.randomUUID();
    localStorage.setItem(CLIENT_KEY, id);
  }
  return id;
}

/** How long to wait for the server's reply to a ping before reconnecting. */
const PROBE_MS = 3000;
/** How long a sent prompt may go unconfirmed, while connected, before it shows as not sent. */
const ACK_MS = 15000;
/** How often a page in sight that has heard nothing pings: Cloudflare closes a WebSocket idle for
 * 100 seconds, which would cost a page on the relay a new handshake. */
const KEEPALIVE_MS = 30000;

/** Whether two keys are the same. */
const sameKey = (a: Uint8Array, b: Uint8Array) => a.length === b.length && a.every((x, i) => x === b[i]);

class Conn {
  private sock: SecureSocket | null = null;
  private connecting = false;
  private listeners = new Set<Listener>();
  private statusListeners = new Set<(online: boolean) => void>();
  private outboxListeners = new Set<(items: Pending[]) => void>();
  private view: object | null = null;
  private retry = 500;
  readonly client = clientId();
  online = false;
  /** The server's clock less this phone's, in seconds. */
  private skew = 0;

  private retryTimer = 0;
  private probeTimer = 0;
  private keepaliveTimer = 0;
  /** When the server last said anything. */
  private heardAt = 0;
  private pongWaiters: (() => void)[] = [];
  /** When each unconfirmed prompt was last sent, on this page. */
  private sentAt = new Map<number, number>();
  private deliveredCache: Delivered[] | null = null;
  private msgSeq = 0;
  private deliveredAckSeq = new Map<number, number>();
  /** The key to subscribe to the server's notifications with: unknown until connected, null
   * when the server has none. */
  pushKey: string | null | undefined = undefined;
  /** The server's release, once it has said hello. */
  version: string | null = null;
  /** The server build this page first talked to. */
  private build: string | null = null;
  /** Whether the server now runs a different build than this page came from. */
  updated = false;
  /** The server's build and script that made this page out of date. */
  updateTarget = "";
  private updateListeners = new Set<() => void>();
  /** The server says this page's login is locked: only the passkey steps until it is in. */
  locked = false;
  /** The user locked it, from this page: no fingerprint prompt at once. */
  private lockedHere = false;
  private lockListeners = new Set<(ask: boolean) => void>();
  /** mobimux is away, as the relay says: since when (null when it does not know); undefined
   * while it is not known to be away. */
  away: number | null | undefined = undefined;
  private awayListeners = new Set<(since: number | null | undefined) => void>();
  /** mobimux announces another key than the one this browser trusts. */
  identityChanged = false;
  private identityListeners = new Set<() => void>();

  start() {
    clearTimeout(this.retryTimer);
    if (this.sock || this.connecting) return;
    this.connecting = true;
    // The view goes with the handshake, so it opens without another round trip. If the user
    // navigates while the handshake is in flight, the view that was sent is no longer the one
    // on screen: `entered` must send the current one instead of leaving the old view open.
    const view = this.view;
    const first = view && !this.locked ? [view] : [];
    connect({ kind: "page", msgs: first }, { offline: (since) => this.setAway(since) }).then(
      ({ hello, sock }) => {
        this.connecting = false;
        this.sock = sock;
        this.retry = 500;
        this.setAway(undefined);
        this.setIdentityChanged(false);
        sock.onClose(() => this.dropped(sock));
        const h = JSON.parse(new TextDecoder().decode(hello)) as ServerMsg & { t: "hello" };
        this.keepAlive();
        // hello carries push_key: let listeners see it before connection-status listeners
        // start asking about this browser's subscription.
        this.received(h);
        if (h.locked) this.lockOut();
        else this.entered(first.length > 0 && this.view === view);
        this.setOnline(true);
        // What came after the handshake, in order, once it has been dealt with.
        sock.listen((kind, body) => {
          if (kind === JSON_KIND) this.received(JSON.parse(new TextDecoder().decode(body)) as ServerMsg);
        });
      },
      (e: unknown) => {
        this.connecting = false;
        if (e instanceof HandshakeFailed) void this.checkIdentity();
        this.retryLater();
      },
    );
  }

  /** The page is in, on a new channel or after unlocking: says whether it is in sight (which
   * counts it as here), opens its view and sends what waits in the outbox. */
  private entered(viewSent: boolean) {
    this.send({ t: "visible", on: document.visibilityState !== "hidden" });
    // A view that changed during the handshake was not the one it carried: open the current one,
    // or close the stale one when the page is back on the home screen.
    if (!viewSent) this.send(this.view ?? { t: "unview" });
    for (const p of this.outbox()) {
      if (p.withdrawn) this.sendWithdraw(p);
      else if (!p.error) this.sendPrompt(p);
    }
  }

  private received(m: ServerMsg) {
    this.msgSeq++;
    clearTimeout(this.probeTimer);
    this.heardAt = performance.now();
    if (m.t === "ack" && m.client === this.client) this.acked(m.seq, m.ok, m.error, m.conversation);
    if (m.t === "withdrawn" && m.client === this.client) this.forget(m.seq);
    if (m.t === "pong") for (const w of this.pongWaiters.splice(0)) w();
    if (m.t === "locked") this.lockOut();
    if (m.t === "unlocked") {
      this.locked = false;
      this.entered(false);
    }
    if (m.t === "hello") {
      this.pushKey = m.push_key;
      this.version = m.version;
      this.skew = m.now - Date.now() / 1000;
      this.checkBuild(m.build, m.script);
    }
    for (const l of this.listeners) l(m);
  }

  private dropped(sock: SecureSocket) {
    if (this.sock !== sock) return;
    this.sock = null;
    clearTimeout(this.probeTimer);
    clearInterval(this.keepaliveTimer);
    this.setOnline(false);
    this.retryLater();
  }

  private keepAlive() {
    clearInterval(this.keepaliveTimer);
    this.keepaliveTimer = window.setInterval(() => {
      if (document.visibilityState === "visible" && performance.now() - this.heardAt >= KEEPALIVE_MS) this.send({ t: "ping" });
    }, KEEPALIVE_MS / 3);
  }

  private retryLater() {
    clearTimeout(this.retryTimer);
    this.retryTimer = window.setTimeout(() => this.start(), this.retry);
    this.retry = Math.min(this.retry * 2, 5000);
  }

  /** After a handshake mobimux did not answer: whether it now announces another key than the one
   * this browser trusts. Only setting the device up again (a new setup link) trusts the new one. */
  private async checkIdentity() {
    try {
      const [mine, theirs] = await Promise.all([pinned(), announcedKey()]);
      this.setIdentityChanged(!!mine && !sameKey(mine, theirs));
    } catch {
      // Unreachable: the next try tells.
    }
  }

  private setIdentityChanged(v: boolean) {
    if (v === this.identityChanged) return;
    this.identityChanged = v;
    for (const l of this.identityListeners) l();
  }

  /** Calls `l` when mobimux's key stops or starts matching the one this browser trusts. */
  onIdentity(l: () => void): () => void {
    this.identityListeners.add(l);
    return () => this.identityListeners.delete(l);
  }

  private setAway(since: number | null | undefined) {
    if (since === this.away) return;
    this.away = since;
    for (const l of this.awayListeners) l(since);
  }

  /** Calls `l` (at once, too) with whether mobimux is away, as the relay says. */
  onAway(l: (since: number | null | undefined) => void): () => void {
    this.awayListeners.add(l);
    l(this.away);
    return () => this.awayListeners.delete(l);
  }

  private lockOut() {
    if (this.locked) return;
    this.locked = true;
    const ask = !this.lockedHere;
    this.lockedHere = false;
    for (const l of this.lockListeners) l(ask);
  }

  /** Calls `l` when the server locks this page out; `ask` when it should ask for the fingerprint
   * at once (the user did not lock it on purpose). */
  onLocked(l: (ask: boolean) => void): () => void {
    this.lockListeners.add(l);
    return () => this.lockListeners.delete(l);
  }

  /** Locks this page's login now. */
  lock() {
    this.lockedHere = true;
    this.send({ t: "auth_lock" });
  }

  /** Sends `m` and waits for the server's next message of one of the kinds `answers`. */
  ask(m: object, answers: ServerMsg["t"][], ms = 30000): Promise<ServerMsg> {
    if (!this.sock) return Promise.reject(new Error("Not connected to mobimux: try again in a moment."));
    return new Promise((resolve, reject) => {
      const timer = window.setTimeout(() => {
        off();
        reject(new Error("mobimux did not answer."));
      }, ms);
      const off = this.on((r) => {
        if (!answers.includes(r.t)) return;
        clearTimeout(timer);
        off();
        resolve(r);
      });
      this.send(m);
    });
  }

  /** After the phone wakes or the network returns: a socket can look open long after it died, so
   * ask the server for a reply and start over at once if none comes. */
  private probe() {
    const sock = this.sock;
    if (!sock) {
      this.retry = 500;
      this.start();
      return;
    }
    this.send({ t: "ping" });
    clearTimeout(this.probeTimer);
    this.probeTimer = window.setTimeout(() => {
      sock.close();
      this.retry = 0;
      this.dropped(sock);
    }, PROBE_MS);
  }

  /** A page whose own script differs from the server's, or whose server changed build since the
   * page connected first, is out of date. */
  private checkBuild(build: string, script: string | null) {
    this.build ??= build;
    const mine = new URL(import.meta.url).pathname;
    const stale = build !== this.build || (script !== null && mine.startsWith("/assets/") && script !== mine);
    if (stale && !this.updated) {
      this.updated = true;
      this.updateTarget = `${build} ${script ?? ""}`;
      for (const l of this.updateListeners) l();
    }
  }

  /** Calls `l` once the server runs a newer build than this page (at once if it already does). */
  onUpdate(l: () => void): () => void {
    if (this.updated) l();
    this.updateListeners.add(l);
    return () => this.updateListeners.delete(l);
  }

  /** Starts over at once, without waiting for the next retry. */
  reconnect() {
    if (this.sock) {
      const sock = this.sock;
      sock.close();
      this.dropped(sock);
    }
    clearTimeout(this.retryTimer);
    this.retry = 500;
    this.start();
  }

  /** How long the server takes to answer, in milliseconds; null when not connected. */
  roundTrip(): Promise<number | null> {
    if (!this.sock) return Promise.resolve(null);
    const sent = performance.now();
    return new Promise((resolve) => {
      this.pongWaiters.push(() => resolve(performance.now() - sent));
      this.send({ t: "ping" });
    });
  }

  /** Watches for the moments a connection is most likely to have died silently. */
  watchWake() {
    document.addEventListener("visibilitychange", () => {
      const on = document.visibilityState === "visible";
      // Time out of sight counts towards locking.
      this.send({ t: "visible", on });
      if (on) this.probe();
    });
    window.addEventListener("online", () => this.probe());
    window.addEventListener("pageshow", (e) => {
      if (e.persisted) this.probe();
    });
    window.addEventListener("storage", (e) => {
      if (e.key === DELIVERED_KEY || e.key === null) this.deliveredCache = null;
    });
  }

  private setOnline(v: boolean) {
    this.online = v;
    for (const l of this.statusListeners) l(v);
  }

  /** Now by the server's clock, in seconds since the epoch: what the times it sends count from. */
  serverNow(): number {
    return Date.now() / 1000 + this.skew;
  }

  onStatus(l: (online: boolean) => void): () => void {
    this.statusListeners.add(l);
    l(this.online);
    return () => this.statusListeners.delete(l);
  }

  on(l: Listener): () => void {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  }

  send(m: object) {
    void this.sock?.sendJson(m);
  }

  /** Outgoing bytes currently queued on the WebSocket, for real-time audio backpressure. */
  buffered(): number {
    return this.sock?.buffered ?? 0;
  }

  /** Opens a view (chat or terminal); it is re-opened after every reconnect. */
  open(view: object | null) {
    this.view = view;
    this.send(view ?? { t: "unview" });
  }

  outbox(): Pending[] {
    try {
      return JSON.parse(localStorage.getItem(OUTBOX_KEY) ?? "[]") as Pending[];
    } catch {
      return [];
    }
  }

  private saveOutbox(items: Pending[]) {
    localStorage.setItem(OUTBOX_KEY, JSON.stringify(items));
    for (const l of this.outboxListeners) l(items);
  }

  get messageSeq(): number {
    return this.msgSeq;
  }

  ackSeqOf(seq: number): number {
    return this.deliveredAckSeq.get(seq) ?? 0;
  }

  /** The prompts typed into agents that their conversations do not show yet. */
  delivered(): Delivered[] {
    if (this.deliveredCache === null) {
      try {
        this.deliveredCache = JSON.parse(localStorage.getItem(DELIVERED_KEY) ?? "[]") as Delivered[];
      } catch {
        this.deliveredCache = [];
      }
    }
    const now = Date.now();
    const fresh = this.deliveredCache.filter((d) => now - d.at < DELIVERED_MAX_MS);
    if (fresh.length !== this.deliveredCache.length) {
      for (const d of this.deliveredCache) {
        if (now - d.at >= DELIVERED_MAX_MS) this.deliveredAckSeq.delete(d.seq);
      }
      this.deliveredCache = fresh;
    }
    if (this.deliveredCache.length === 0) return [];
    return [...this.deliveredCache];
  }

  /** Stops showing delivered prompts: their conversation has them, or will not. */
  dropDelivered(seqs: number[]) {
    if (!seqs.length) return;
    this.saveDelivered(this.delivered().filter((d) => !seqs.includes(d.seq)));
    const items = this.outbox();
    for (const l of this.outboxListeners) l(items);
  }

  private saveDelivered(items: Delivered[]) {
    this.deliveredCache = items;
    localStorage.setItem(DELIVERED_KEY, JSON.stringify(items));
    const kept = new Set(items.map((d) => d.seq));
    for (const seq of this.deliveredAckSeq.keys()) {
      if (!kept.has(seq)) this.deliveredAckSeq.delete(seq);
    }
  }

  /** Calls `l` whenever the queue of unconfirmed prompts, or the delivered ones, changes. */
  onOutbox(l: (items: Pending[]) => void): () => void {
    this.outboxListeners.add(l);
    l(this.outbox());
    return () => this.outboxListeners.delete(l);
  }

  /** Queues a prompt and sends it now if connected. */
  prompt(pane: string, text: string, after?: number, conversation?: string) {
    const seq = Number(localStorage.getItem(SEQ_KEY) ?? "0") + 1;
    localStorage.setItem(SEQ_KEY, String(seq));
    const p: Pending = { pane, seq, text, after, at: Date.now(), ...(conversation !== undefined ? { conversation } : {}) };
    this.saveOutbox([...this.outbox(), p]);
    this.sendPrompt(p);
  }

  /** Sends a prompt that failed again. The server types it at most once, whatever happened. */
  resend(seq: number) {
    const p = this.outbox().find((x) => x.seq === seq);
    if (!p) return;
    const again = { ...p, error: undefined };
    this.saveOutbox(this.outbox().map((x) => (x.seq === seq ? again : x)));
    this.sendPrompt(again);
  }

  /** Takes back a prompt for the user to edit. The server makes sure it is not typed later; if it
   * already was, its reply (`withdrawn`, `typed`) says so. */
  withdraw(seq: number) {
    const p = this.outbox().find((x) => x.seq === seq);
    if (!p) return;
    const back = { ...p, withdrawn: true };
    this.saveOutbox(this.outbox().map((x) => (x.seq === seq ? back : x)));
    this.sendWithdraw(back);
  }

  private sendPrompt(p: Pending) {
    if (!this.sock || this.locked) return;
    this.sentAt.set(p.seq, performance.now());
    this.send({ t: "prompt", pane: p.pane, client: this.client, seq: p.seq, text: p.text });
    this.watchAcks();
  }

  private sendWithdraw(p: Pending) {
    this.send({ t: "withdraw", client: this.client, seq: p.seq });
  }

  private forget(seq: number) {
    this.sentAt.delete(seq);
    this.saveOutbox(this.outbox().filter((p) => p.seq !== seq));
  }

  private acked(seq: number, ok: boolean, error: string | null, conversation?: string | null) {
    this.sentAt.delete(seq);
    const items = this.outbox();
    // Typed into the agent: shown on, as delivered, until its conversation has it.
    const p = items.find((x) => x.seq === seq);
    if (ok && p && !p.withdrawn) {
      const conv = conversation ?? p.conversation;
      const switched = Boolean(conversation && p.conversation && conversation !== p.conversation);
      const after = switched ? undefined : p.after;
      this.deliveredAckSeq.set(seq, this.msgSeq);
      this.saveDelivered([
        ...this.delivered().filter((d) => d.seq !== seq),
        { pane: p.pane, seq, text: p.text, at: Date.now(), after, ...(conv ? { conversation: conv } : {}) },
      ]);
    }
    this.saveOutbox(
      ok
        ? items.filter((p) => p.seq !== seq)
        : items.map((p) => (p.seq === seq && !p.withdrawn ? { ...p, error: error ?? "Not sent" } : p)),
    );
  }

  private ackTimer = 0;
  /** Marks prompts the server has not confirmed in time as not sent, while connected (offline,
   * they wait for the connection instead). A confirmation arriving later still clears them. */
  private watchAcks() {
    if (this.ackTimer) return;
    this.ackTimer = window.setInterval(() => {
      if (!this.sentAt.size) {
        clearInterval(this.ackTimer);
        this.ackTimer = 0;
        return;
      }
      if (!this.online) return;
      const now = performance.now();
      const late = [...this.sentAt].filter(([, at]) => now - at > ACK_MS).map(([seq]) => seq);
      if (!late.length) return;
      for (const seq of late) this.sentAt.delete(seq);
      this.saveOutbox(
        this.outbox().map((p) => (late.includes(p.seq) && !p.error && !p.withdrawn ? { ...p, error: "The server did not answer" } : p)),
      );
    }, 1000);
  }
}

export const conn = new Conn();
