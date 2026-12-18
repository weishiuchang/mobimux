// A secure channel to mobimux over a WebSocket at `/ws`, whatever carries it (mobimux's own port
// or the relay): waits for the carrier to say mobimux is there, runs the handshake, then seals and
// opens every message. Also `sealedFetch`, one HTTP request sealed in a channel of its own, for
// what serves files and acts for the user. Shared by the page and the service worker; nothing
// here touches the DOM. See RELAY.md, "The secure channel".

import { deviceKey, serverKey } from "./keys";
import { BYTES_KIND, type Bytes, type Channel, JSON_KIND, start } from "./noise";

/** What a carrier says before the handshake: whether mobimux is there; if not, since when it
 * has been away (seconds since the epoch), as far as the relay knows. */
interface CarrierMsg {
  t: "carrier";
  online: boolean;
  since?: number | null;
}

/** The handshake did not finish: the carrier closed first. Perhaps mobimux has another key than
 * the one this browser trusts. */
export class HandshakeFailed extends Error {}

interface Callbacks {
  /** The carrier says mobimux is away, since when if it knows. */
  offline?: (since: number | null) => void;
}

const encoder = new TextEncoder();
const decoder = new TextDecoder();

/** An open channel. Its messages, in order, go to the handler given to `listen`; those that came
 * before it wait. */
export class SecureSocket {
  private handler: ((kind: number, body: Bytes) => void) | null = null;
  private waiting: [number, Bytes][] = [];
  private closeHandler: (() => void) | null = null;
  private pendingBytes = 0;
  closed = false;

  constructor(
    private ws: WebSocket,
    private channel: Channel,
  ) {
    ws.onmessage = (e) => {
      if (typeof e.data === "string") return;
      this.channel.open(new Uint8Array(e.data as ArrayBuffer)).then(
        ({ kind, body }) => {
          if (this.handler) this.handler(kind, body);
          else this.waiting.push([kind, body]);
        },
        () => this.close(),
      );
    };
    ws.onclose = () => this.ended();
  }

  listen(handler: (kind: number, body: Bytes) => void) {
    this.handler = handler;
    for (const [k, b] of this.waiting.splice(0)) handler(k, b);
  }

  onClose(l: () => void) {
    this.closeHandler = l;
    if (this.closed) l();
  }

  /** Sends one message; dropped once the channel has closed. */
  send(kind: number, body: Uint8Array): Promise<void> {
    if (this.closed) return Promise.resolve();
    const len = body.byteLength;
    this.pendingBytes += len;
    return this.channel
      .seal(kind, body)
      .then((sealed) => {
        if (!this.closed && this.ws.readyState === WebSocket.OPEN) this.ws.send(sealed);
      })
      .finally(() => {
        this.pendingBytes = Math.max(0, this.pendingBytes - len);
      });
  }

  sendJson(m: object): Promise<void> {
    return this.send(JSON_KIND, encoder.encode(JSON.stringify(m)));
  }

  /** Messages still to go out (including bytes queued for encryption), in bytes. */
  get buffered(): number {
    return this.pendingBytes + this.ws.bufferedAmount;
  }

  close() {
    this.ws.close();
    this.ended();
  }

  private ended() {
    if (this.closed) return;
    this.closed = true;
    this.pendingBytes = 0;
    this.ws.onmessage = null;
    this.ws.onclose = null;
    this.closeHandler?.();
  }
}

function wsUrl(): string {
  const loc = self.location;
  return `${loc.protocol === "https:" ? "wss" : "ws"}://${loc.host}/ws`;
}

/** Opens a channel asking for `first` (what it is for: replayable, so nothing that changes
 * anything). Resolves with mobimux's answer once the handshake is done. */
export async function connect(first: object, cb: Callbacks = {}): Promise<{ hello: Bytes; sock: SecureSocket }> {
  const [device, server] = await Promise.all([deviceKey(), serverKey()]);
  const ws = new WebSocket(wsUrl());
  ws.binaryType = "arraybuffer";
  return new Promise((resolve, reject) => {
    let finish: ((msg2: Bytes) => Promise<{ payload: Bytes; channel: Channel }>) | null = null;
    let done = false;
    const fail = (e: Error) => {
      if (done) return;
      done = true;
      ws.onmessage = null;
      ws.onclose = null;
      ws.close();
      reject(e);
    };
    ws.onclose = () => fail(finish ? new HandshakeFailed("mobimux closed the channel") : new Error("Could not reach mobimux"));
    ws.onmessage = async (e) => {
      if (typeof e.data === "string") {
        let m: CarrierMsg | null = null;
        try {
          m = JSON.parse(e.data) as CarrierMsg;
        } catch {
          return;
        }
        if (m.t !== "carrier") return;
        if (!m.online) {
          cb.offline?.(m.since ?? null);
          return;
        }
        if (finish) return;
        const started = await start(device.pair, device.pub, server, encoder.encode(JSON.stringify(first)));
        finish = started.finish;
        ws.send(started.msg1);
        return;
      }
      if (!finish || done) return fail(new Error("mobimux spoke out of turn"));
      ws.onmessage = null;
      try {
        const { payload, channel } = await finish(new Uint8Array(e.data as ArrayBuffer));
        done = true;
        resolve({ hello: payload, sock: new SecureSocket(ws, channel) });
      } catch {
        fail(new HandshakeFailed("mobimux's answer did not open"));
      }
    };
  });
}

/** The largest body piece sent at once, and how much may wait to go out before more is sent. */
const PIECE = 64 * 1024;
const BACKLOG = 1024 * 1024;

/** Null-body statuses, which a `Response` refuses a body for. */
const NO_BODY = [101, 204, 205, 304];

/** One HTTP request to mobimux, sealed: mobimux's own handlers (`/file`, `/upload`, `/answer`)
 * serve it as from this device. The response's body streams in as it comes. */
export async function sealedFetch(input: Request): Promise<Response> {
  const url = new URL(input.url);
  const headers: [string, string][] = [];
  input.headers.forEach((v, k) => headers.push([k, v]));
  const { sock } = await connect({ kind: "http", method: input.method, path: url.pathname + url.search, headers });
  let head: ((h: { status: number; headers: [string, string][] }) => void) | null = null;
  let control: ReadableStreamDefaultController<Uint8Array> | null = null;
  const gotHead = new Promise<{ status: number; headers: [string, string][] }>((resolve, reject) => {
    head = resolve;
    sock.onClose(() => {
      reject(new Error("mobimux closed the request"));
      try {
        control?.error(new Error("mobimux closed the request"));
      } catch {
        // Already closed.
      }
    });
  });
  const body = new ReadableStream<Uint8Array>({
    start(c) {
      control = c;
    },
    cancel() {
      sock.close();
    },
  });
  sock.listen((kind, data) => {
    if (kind === JSON_KIND && head) {
      head(JSON.parse(decoder.decode(data)) as { status: number; headers: [string, string][] });
      head = null;
    } else if (kind === BYTES_KIND && control) {
      if (data.length) control.enqueue(data);
      else {
        control.close();
        control = null;
        sock.close();
      }
    }
  });
  if (!["GET", "HEAD"].includes(input.method)) {
    // The body follows the handshake, so a replayed handshake does nothing.
    const reader = input.body?.getReader();
    while (reader) {
      const { value, done } = await reader.read();
      if (done) break;
      for (let at = 0; at < value.length; at += PIECE) {
        while (sock.buffered > BACKLOG && !sock.closed) await new Promise((r) => setTimeout(r, 20));
        await sock.send(BYTES_KIND, value.subarray(at, at + PIECE));
      }
    }
    await sock.send(BYTES_KIND, new Uint8Array(0));
  }
  const h = await gotHead;
  return new Response(NO_BODY.includes(h.status) ? null : body, { status: h.status, headers: h.headers });
}
