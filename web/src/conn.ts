// The one WebSocket to the server: reconnects by itself, re-opens the current view, and keeps
// prompts in local storage until the server confirms them, so none is lost or typed twice. A
// prompt still on its way can be taken back to edit, and one that failed can be sent again. While
// the server says this page's login is locked, it stays away until the page is unlocked.

import type { ServerMsg } from "./types";

export interface Pending {
  pane: string;
  seq: number;
  text: string;
  /** Why it was not sent; the user can send it again. */
  error?: string;
  /** Taken back by the user, waiting for the server to agree. */
  withdrawn?: boolean;
}

type Listener = (m: ServerMsg) => void;

const CLIENT_KEY = "mobimux.client";
const SEQ_KEY = "mobimux.seq";
const OUTBOX_KEY = "mobimux.outbox";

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

class Conn {
  private ws: WebSocket | null = null;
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
  private pongWaiters: (() => void)[] = [];
  /** When each unconfirmed prompt was last sent, on this page. */
  private sentAt = new Map<number, number>();
  /** The key to subscribe to the server's notifications with: unknown until connected, null
   * when the server has none. */
  pushKey: string | null | undefined = undefined;
  /** The server build this page first talked to. */
  private build: string | null = null;
  /** Whether the server now runs a different build than this page came from. */
  updated = false;
  private updateListeners = new Set<() => void>();
  /** The server locked this page out; no reconnecting until it is unlocked. */
  locked = false;
  /** The user locked it, from this page: no fingerprint prompt at once. */
  private lockedHere = false;
  private lockListeners = new Set<(ask: boolean) => void>();

  start() {
    clearTimeout(this.retryTimer);
    if (this.locked) return;
    const url = `${location.protocol === "https:" ? "wss" : "ws"}://${location.host}/ws`;
    const ws = new WebSocket(url);
    this.ws = ws;
    ws.onopen = () => {
      this.retry = 500;
      this.setOnline(true);
      if (document.visibilityState === "hidden") ws.send(JSON.stringify({ t: "visible", on: false }));
      if (this.view) ws.send(JSON.stringify(this.view));
      for (const p of this.outbox()) {
        if (p.withdrawn) this.sendWithdraw(p);
        else if (!p.error) this.sendPrompt(p);
      }
    };
    ws.onmessage = (e) => {
      clearTimeout(this.probeTimer);
      const m = JSON.parse(e.data) as ServerMsg;
      if (m.t === "ack" && m.client === this.client) this.acked(m.seq, m.ok, m.error);
      if (m.t === "withdrawn" && m.client === this.client) this.forget(m.seq);
      if (m.t === "pong") for (const w of this.pongWaiters.splice(0)) w();
      if (m.t === "locked") this.lockOut();
      if (m.t === "hello") {
        this.pushKey = m.push_key;
        this.skew = m.now - Date.now() / 1000;
        this.checkBuild(m.build, m.script);
      }
      for (const l of this.listeners) l(m);
    };
    ws.onclose = () => this.dropped(ws);
  }

  private dropped(ws: WebSocket) {
    if (this.ws !== ws) return;
    ws.onclose = null;
    ws.onmessage = null;
    this.ws = null;
    clearTimeout(this.probeTimer);
    this.setOnline(false);
    this.retryTimer = window.setTimeout(() => this.start(), this.retry);
    this.retry = Math.min(this.retry * 2, 5000);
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

  /** The page was unlocked: connect again with the new login. */
  unlocked() {
    this.locked = false;
    this.reconnect();
  }

  /** After the phone wakes or the network returns: a socket can look open long after it died, so
   * ask the server for a reply and start over at once if none comes. */
  private probe() {
    if (this.locked) return;
    const ws = this.ws;
    if (!ws) {
      this.retry = 500;
      this.start();
      return;
    }
    if (ws.readyState !== WebSocket.OPEN) return;
    ws.send(JSON.stringify({ t: "ping" }));
    clearTimeout(this.probeTimer);
    this.probeTimer = window.setTimeout(() => {
      ws.close();
      this.retry = 0;
      this.dropped(ws);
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
    if (this.ws) {
      const ws = this.ws;
      ws.close();
      this.dropped(ws);
    }
    clearTimeout(this.retryTimer);
    this.retry = 500;
    this.start();
  }

  /** How long the server takes to answer, in milliseconds; null when not connected. */
  roundTrip(): Promise<number | null> {
    if (this.ws?.readyState !== WebSocket.OPEN) return Promise.resolve(null);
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
    if (this.ws?.readyState === WebSocket.OPEN) this.ws.send(JSON.stringify(m));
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

  /** Calls `l` whenever the queue of unconfirmed prompts changes. */
  onOutbox(l: (items: Pending[]) => void): () => void {
    this.outboxListeners.add(l);
    l(this.outbox());
    return () => this.outboxListeners.delete(l);
  }

  /** Queues a prompt and sends it now if connected. */
  prompt(pane: string, text: string) {
    const seq = Number(localStorage.getItem(SEQ_KEY) ?? "0") + 1;
    localStorage.setItem(SEQ_KEY, String(seq));
    const p: Pending = { pane, seq, text };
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
    if (this.ws?.readyState !== WebSocket.OPEN) return;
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

  private acked(seq: number, ok: boolean, error: string | null) {
    this.sentAt.delete(seq);
    const items = this.outbox();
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
