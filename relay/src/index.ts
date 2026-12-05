// The mobimux relay: a Worker and one Durable Object that put phones and a mobimux on a laptop in
// touch, whichever networks they are on. mobimux keeps one WebSocket open to it (`/_relay/host`)
// whenever it can, and proves it holds the relay key. Each phone's WebSocket (`/ws`) and each plain
// request (the app's files, `/key`) is carried to it over that one link, in frames. What goes
// through a phone's WebSocket is sealed end to end between the page and mobimux: the relay cannot
// read it. It keeps one fact, when mobimux was last there, to tell phones while it is away.
// See RELAY.md in the mobimux repository.

import { DurableObject } from "cloudflare:workers";

export interface Env {
  RELAY: DurableObjectNamespace<Relay>;
  /** The public half of mobimux's relay key (`mobimux relay-key`): base64url, uncompressed P-256. */
  HOST_KEY: string;
}

/** Frame types on mobimux's link, the same in mobimux's src/relay.rs: `[u8 type][u32 stream][payload]`. */
const OPEN_WS = 1;
const OPEN_HTTP = 2;
const DATA_BIN = 3;
const DATA_TEXT = 4;
const CLOSE = 5;
const HTTP_HEAD = 6;
const HTTP_BODY = 7;
const HTTP_END = 8;

/** What mobimux signs, before the nonce. */
const PROOF_PREFIX = "mobimux-relay-v1:";
/** How long a new link has to prove itself. */
const PROVE_MS = 10_000;
/** A link whose last ping is older than this is taken for gone (mobimux pings every 20 s). */
const SILENT_MS = 60_000;
/** The most phone WebSockets at once. */
const MAX_PHONES = 32;
/** The most plain requests waiting at once. */
const MAX_REQUESTS = 64;

/** What each WebSocket carries through hibernation (`serializeAttachment`). */
type Attachment =
  | { role: "host"; proven: boolean; nonce: string; at: number }
  | { role: "phone"; id: number; opened: boolean; who: { origin: string; host: string; user_agent: string; ip: string } };

/** A plain request waiting for mobimux's response. */
interface Waiting {
  head: (r: Response) => void;
  fail: (why: string) => void;
  body: ReadableStreamDefaultController<Uint8Array> | null;
}

export default {
  async fetch(req: Request, env: Env): Promise<Response> {
    // One relay per deployment: every request goes to the same Durable Object.
    return env.RELAY.get(env.RELAY.idFromName("mobimux")).fetch(req);
  },
} satisfies ExportedHandler<Env>;

function frame(type: number, id: number, payload: Uint8Array | string = new Uint8Array(0)): Uint8Array {
  const body = typeof payload === "string" ? new TextEncoder().encode(payload) : payload;
  const out = new Uint8Array(5 + body.length);
  out[0] = type;
  new DataView(out.buffer).setUint32(1, id);
  out.set(body, 5);
  return out;
}

/** Closes a WebSocket, which may have closed already. */
function shut(ws: WebSocket, code: number, reason: string) {
  try {
    ws.close(code, reason);
  } catch {
    // Closed already.
  }
}

function unb64url(s: string): Uint8Array {
  const bin = atob(s.replace(/-/g, "+").replace(/_/g, "/"));
  return Uint8Array.from(bin, (c) => c.charCodeAt(0));
}

function randomNonce(): string {
  const b = crypto.getRandomValues(new Uint8Array(24));
  return btoa(String.fromCharCode(...b)).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

export class Relay extends DurableObject<Env> {
  /** Plain requests waiting for mobimux, by stream number. Only in memory: a request keeps the
   * object awake until it is answered. */
  private waiting = new Map<number, Waiting>();

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    // mobimux's pings are answered without waking the object.
    ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"));
  }

  async fetch(req: Request): Promise<Response> {
    const url = new URL(req.url);
    const upgrade = req.headers.get("Upgrade")?.toLowerCase() === "websocket";
    if (url.pathname === "/_relay/host") {
      return upgrade ? this.hostArrives() : new Response("A WebSocket only", { status: 426 });
    }
    if (url.pathname === "/ws") {
      return upgrade ? this.phoneArrives(req, url) : new Response("A WebSocket only", { status: 426 });
    }
    if (req.method !== "GET" && req.method !== "HEAD") {
      // Everything else a page sends is sealed, over a WebSocket.
      return new Response("Not here", { status: 405 });
    }
    return this.plain(req, url);
  }

  // ---- mobimux ----

  private hostArrives(): Response {
    const [client, server] = Object.values(new WebSocketPair());
    this.ctx.acceptWebSocket(server, ["host"]);
    const nonce = randomNonce();
    server.serializeAttachment({ role: "host", proven: false, nonce, at: Date.now() } satisfies Attachment);
    server.send(JSON.stringify({ t: "challenge", nonce }));
    return new Response(null, { status: 101, webSocket: client });
  }

  /** The proven link to mobimux (other than `except`, one closing), if it is there and alive.
   * One gone silent (a laptop that slept or lost its network without closing) is closed, and
   * links that never proved themselves in time too. */
  private host(except?: WebSocket): WebSocket | null {
    let found: WebSocket | null = null;
    let lost: number | null = null;
    for (const ws of this.ctx.getWebSockets("host")) {
      if (ws === except || ws.readyState !== WebSocket.OPEN) continue;
      const a = ws.deserializeAttachment() as Attachment;
      if (a.role !== "host") continue;
      if (!a.proven) {
        if (Date.now() - a.at > PROVE_MS) shut(ws, 1008, "Not proven");
        continue;
      }
      const pinged = this.ctx.getWebSocketAutoResponseTimestamp(ws)?.getTime() ?? a.at;
      if (Date.now() - Math.max(pinged, a.at) > SILENT_MS) {
        lost = Math.max(pinged, a.at);
        shut(ws, 1001, "Silent");
        continue;
      }
      found = ws;
    }
    if (!found && lost !== null) void this.hostLeft(lost);
    return found;
  }

  private async prove(ws: WebSocket, a: Attachment & { role: "host" }, msg: string) {
    let sig: Uint8Array | null = null;
    try {
      const m = JSON.parse(msg) as { t?: string; sig?: string };
      if (m.t === "proof" && typeof m.sig === "string") sig = unb64url(m.sig);
    } catch {
      sig = null;
    }
    let ok = false;
    if (sig && this.env.HOST_KEY && Date.now() - a.at <= PROVE_MS) {
      try {
        const key = await crypto.subtle.importKey("raw", unb64url(this.env.HOST_KEY.trim()), { name: "ECDSA", namedCurve: "P-256" }, false, ["verify"]);
        ok = await crypto.subtle.verify({ name: "ECDSA", hash: "SHA-256" }, key, sig, new TextEncoder().encode(PROOF_PREFIX + a.nonce));
      } catch {
        ok = false;
      }
    }
    if (!ok) {
      shut(ws, 1008, "Not mobimux");
      return;
    }
    // A new link replaces the old one: the laptop came back on another network.
    for (const other of this.ctx.getWebSockets("host")) if (other !== ws) shut(other, 1012, "Replaced");
    this.closePhones("mobimux reconnected");
    ws.serializeAttachment({ ...a, proven: true, at: Date.now() } satisfies Attachment);
    ws.send(JSON.stringify({ t: "ready" }));
    await this.ctx.storage.delete("offline_since");
    // Phones waiting for mobimux go through now.
    for (const phone of this.ctx.getWebSockets("phone")) this.openPhone(ws, phone);
  }

  /** mobimux went away: remembered, and every phone's channel ends with it (they wait for it to
   * come back). */
  private async hostLeft(at = Date.now()) {
    await this.ctx.storage.put("offline_since", Math.floor(at / 1000));
    this.closePhones("mobimux went away");
    for (const w of this.waiting.values()) w.fail("mobimux went away");
    this.waiting.clear();
  }

  private fromHost(data: Uint8Array) {
    if (data.length < 5) return;
    const type = data[0];
    const id = new DataView(data.buffer, data.byteOffset, data.byteLength).getUint32(1);
    const payload = data.subarray(5);
    if (type === DATA_BIN || type === DATA_TEXT || type === CLOSE) {
      for (const phone of this.ctx.getWebSockets(`s:${id}`)) {
        if (type === CLOSE) shut(phone, 1000, "Done");
        else phone.send(type === DATA_TEXT ? new TextDecoder().decode(payload) : payload);
      }
      return;
    }
    const w = this.waiting.get(id);
    if (!w) return;
    if (type === HTTP_HEAD) {
      const h = JSON.parse(new TextDecoder().decode(payload)) as { status: number; headers: [string, string][] };
      const body = new ReadableStream<Uint8Array>({ start: (c) => void (w.body = c) });
      const headers = new Headers(h.headers);
      // Brotli and gzip copies pass as they are.
      const encoded = headers.has("content-encoding");
      w.head(new Response([101, 204, 205, 304].includes(h.status) ? null : body, { status: h.status, headers, encodeBody: encoded ? "manual" : "automatic" }));
    } else if (type === HTTP_BODY) {
      w.body?.enqueue(payload.slice());
    } else if (type === HTTP_END) {
      w.body?.close();
      this.waiting.delete(id);
    }
  }

  // ---- phones ----

  private async phoneArrives(req: Request, url: URL): Promise<Response> {
    // mobimux checks the origin too; a page of another site is turned away here already.
    const origin = req.headers.get("Origin") ?? "";
    if (origin !== url.origin) return new Response("Foreign origin", { status: 403 });
    const phones = this.ctx.getWebSockets("phone");
    if (phones.length >= MAX_PHONES) return new Response("Too many connections", { status: 503 });
    const id = this.newId();
    const [client, server] = Object.values(new WebSocketPair());
    this.ctx.acceptWebSocket(server, ["phone", `s:${id}`]);
    const who = {
      origin,
      host: url.host,
      user_agent: req.headers.get("User-Agent") ?? "",
      ip: req.headers.get("CF-Connecting-IP") ?? "",
    };
    server.serializeAttachment({ role: "phone", id, opened: false, who } satisfies Attachment);
    const host = this.host();
    if (host) this.openPhone(host, server);
    else server.send(JSON.stringify({ t: "carrier", online: false, since: (await this.ctx.storage.get<number>("offline_since")) ?? null }));
    return new Response(null, { status: 101, webSocket: client });
  }

  /** A stream number no open phone or request uses. */
  private newId(): number {
    for (;;) {
      const id = crypto.getRandomValues(new Uint32Array(1))[0];
      if (!this.waiting.has(id) && this.ctx.getWebSockets(`s:${id}`).length === 0) return id;
    }
  }

  private openPhone(host: WebSocket, phone: WebSocket) {
    const a = phone.deserializeAttachment() as Attachment;
    if (a.role !== "phone" || a.opened) return;
    phone.serializeAttachment({ ...a, opened: true } satisfies Attachment);
    host.send(frame(OPEN_WS, a.id, JSON.stringify(a.who)));
    phone.send(JSON.stringify({ t: "carrier", online: true }));
  }

  private closePhones(why: string) {
    for (const phone of this.ctx.getWebSockets("phone")) {
      const a = phone.deserializeAttachment() as Attachment;
      if (a.role === "phone" && a.opened) shut(phone, 1012, why);
    }
  }

  // ---- plain requests ----

  private async plain(req: Request, url: URL): Promise<Response> {
    const host = this.host();
    if (!host) return this.offlinePage();
    if (this.waiting.size >= MAX_REQUESTS) return new Response("Too many requests", { status: 503 });
    const id = this.newId();
    const headers: [string, string][] = [];
    req.headers.forEach((v, k) => {
      if (k !== "cookie" && !k.startsWith("cf-")) headers.push([k, v]);
    });
    headers.push(["host", url.host]);
    const response = new Promise<Response>((head, fail) => {
      this.waiting.set(id, { head, fail: (why) => fail(new Error(why)), body: null });
    });
    host.send(frame(OPEN_HTTP, id, JSON.stringify({ method: req.method, path: url.pathname + url.search, headers, ip: req.headers.get("CF-Connecting-IP") ?? "" })));
    try {
      return await response;
    } catch {
      return this.offlinePage();
    }
  }

  private async offlinePage(): Promise<Response> {
    const since = await this.ctx.storage.get<number>("offline_since");
    const when = since ? ` since ${new Date(since * 1000).toUTCString()}` : "";
    const html = `<!doctype html><meta name="viewport" content="width=device-width"><title>mobimux is away</title><body style="font:16px system-ui;margin:2em">
<h1>mobimux is away</h1><p>The computer running mobimux is not connected${when}. This page works again once it is back.</p>`;
    return new Response(html, { status: 503, headers: { "Content-Type": "text/html; charset=utf-8", "Cache-Control": "no-store" } });
  }

  // ---- WebSocket events, after hibernation too ----

  async webSocketMessage(ws: WebSocket, msg: string | ArrayBuffer) {
    const a = ws.deserializeAttachment() as Attachment;
    if (a.role === "host") {
      if (!a.proven) {
        if (typeof msg === "string") await this.prove(ws, a, msg);
        return;
      }
      if (typeof msg !== "string") this.fromHost(new Uint8Array(msg));
      return;
    }
    if (!a.opened) return;
    const host = this.host();
    if (!host) {
      shut(ws, 1012, "mobimux went away");
      return;
    }
    host.send(typeof msg === "string" ? frame(DATA_TEXT, a.id, msg) : frame(DATA_BIN, a.id, new Uint8Array(msg)));
  }

  async webSocketClose(ws: WebSocket, code: number, reason: string) {
    shut(ws, code === 1005 || code === 1006 ? 1000 : code, reason);
    await this.gone(ws);
  }

  async webSocketError(ws: WebSocket) {
    await this.gone(ws);
  }

  private async gone(ws: WebSocket) {
    const a = ws.deserializeAttachment() as Attachment;
    if (a.role === "host") {
      if (a.proven && !this.host(ws)) await this.hostLeft();
      return;
    }
    if (a.opened) this.host()?.send(frame(CLOSE, a.id));
  }
}
