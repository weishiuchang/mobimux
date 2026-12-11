# Relay and end-to-end encryption: design

> **Status (2026-12-05)**: built and tested locally (`wrangler dev`, headless Chrome, unit
> tests); not yet deployed to Cloudflare or tried on a real phone. See "Tested" at the end.

For whoever maintains mobimux's connections. What the user sees is in [SPEC.md](SPEC.md) (Access
and security, Installing and running); the passkey lock itself is in [AUTH.md](AUTH.md). This file
records how a phone reaches mobimux through a Cloudflare Durable Object, how every connection is
encrypted end to end, what each part knows, and why it is built this way.

## Summary

- **Every connection is encrypted end to end**, whatever carries it: the tailnet, a proxy, or the
  relay. The page and mobimux run a [Noise](https://noiseprotocol.org/noise.html) handshake
  (`Noise_IK_25519_AESGCM_SHA256`) inside the WebSocket; only the app's own files (public code)
  and mobimux's public key travel outside it.
- **The relay** is an optional Cloudflare Worker with one Durable Object (DO), deployed by the user
  under a name they choose. mobimux keeps one WebSocket open to it whenever the network allows and
  carries every phone connection over it; the phone opens the relay's address. The relay passes
  sealed bytes it cannot read, keeps one fact (when mobimux was last connected), and tells a phone
  when mobimux is offline.
- **A browser's device key** replaces the login cookie: a key pair made by the browser, whose
  private half the browser never lets out, proves which login a connection belongs to. The
  passkey still unlocks it.
- `--relay <url>` turns the relay on; `--no-listen` turns off mobimux's own port, so the relay is
  the only way in.

```
phone ──wss──▶ relay Worker ─▶ Durable Object ◀──wss── mobimux (laptop, when online)
  page ═══════════════ Noise (end to end) ═══════════════════════▶ mobimux
phone ──https (tailnet)──▶ tailscale serve ──▶ mobimux            (the same Noise inside)
```

## Decisions (the owner's, 2026-12-05)

- End-to-end encryption in the first version, on every path, tailnet included: one protocol.
- The relay's host name is never written into mobimux or the relay's code: the user picks it at
  install (the Worker's name or a custom domain in their own Wrangler config) and gives mobimux
  `--relay <url>`. The repository ships placeholders only.
- The relay stores nothing but when mobimux was last online.

## What each party knows

| | Relay (Cloudflare) | mobimux | Page |
|---|---|---|---|
| Conversations, prompts, keys typed, files | No: sealed | Yes | Yes |
| Which device, which passkey | No | Yes | Its own |
| Phone's address and browser, times, message sizes | Yes | Yes | |
| mobimux's public key, the app's files | Yes (public) | | |
| When mobimux was last online | Yes (stored) | | |

Not covered: whoever controls the relay's code (the Cloudflare account) serves the page's
JavaScript, and altered JavaScript could act for the user after they unlock. Encryption keeps a
relay that only watches, or leaks, from reading anything; it cannot keep one that changes the page
out. Guard the Cloudflare account with a security key; Cloudflare Access in front of the relay adds
a login before anything reaches it.

## Keys

- **mobimux's identity**: an X25519 key pair in `<state>/identity.key` (0600), made at first
  start. Its public half is served at `GET /key` (base64url) and put in `mobimux enroll`'s link.
- **The page's pin**: the browser keeps mobimux's public key in IndexedDB, per origin. The QR link
  of `mobimux enroll` carries it (`#/setup/<code>/<key>`), so a scanned phone never asks the
  network; a typed code takes the key from `GET /key` the first time (trust on first use). A later
  key that differs is refused: "mobimux's identity changed", and the device is set up again with a
  code. That happens only when the state folder is lost, which loses the passkeys too.
- **The device key**: an X25519 key pair the browser makes with WebCrypto, private half not
  extractable, kept in IndexedDB beside the pin. Setting up a passkey, or unlocking with one, ties
  the device key to a login; `auth.json` keeps logins by their device's public key. Nothing
  secret about logins is on disk. Cleared site data means a new device key: unlock again with the
  passkey (and the key is pinned again from `GET /key`).
- **mobimux's relay key**: a P-256 key in `<state>/pki/relay.pem` (0600). The relay holds only its
  public half (the `HOST_KEY` secret) and challenges mobimux to sign a nonce, so no shared secret is
  copied anywhere. `mobimux relay-key` prints the public half.

## The secure channel

Each channel is one WebSocket at `/ws`. The carrier first sends a text frame
`{"t":"carrier","online":true}` (or `false` with `since`, from the relay while mobimux is away);
the page starts the handshake only then. Every later frame is binary and sealed.

1. **Page → mobimux, message 1** (`e, es, s, ss`): the device key, encrypted to mobimux's key, and a
   payload `{kind, ...}` naming what the channel is for. This payload arrives with the first
   message (no extra round trip) but could be replayed by someone recording the traffic, so it may
   only ask for things that change nothing: open a chat or terminal view, or a GET.
2. **mobimux → page, message 2** (`e, ee, se`): the answer, from which on everything is fresh and
   cannot be replayed (it depends on mobimux's new ephemeral key). For a page channel: `hello`,
   with whether the device is locked.
3. **Transport**: each WebSocket message is one application message, sealed as one or more Noise
   transport messages (`[u16 length][ciphertext]` each; Noise caps one at 65,535 bytes). Its
   plaintext starts with `J` (JSON) or `B` (bytes).

Kinds:

| Kind | Message 1 payload | Then |
|---|---|---|
| `page` | `{kind, msgs}`: view requests (`chat`, `term`, `ping` only) to run at once | message 2 is `hello {…, locked}`; then the app's JSON messages both ways; lock and unlock in place |
| `http` | `{kind, method, path, headers}` | message 2 is `{}`; for other than GET and HEAD the body follows in `B` pieces, an empty `B` ending it; mobimux answers `J {status, headers}`, then the body in `B` pieces of at most 64 KiB, an empty `B` ending it |

A sealed request goes through mobimux's own router as from that device (`channel::Device`), with
the carrier's Host and Origin: `/file`, `/upload` and `/answer` answer 401 unless the device is in,
and always to a plain request. A locked page channel stays open for the passkey steps
(`auth_register_start {code}`, `auth_register_finish {id, name, credential}`, `auth_login_start`,
`auth_login_finish {id, credential}`); a success answers `unlocked` and the same channel carries
on. Lock now locks it in place. A page counts as in sight, and is listed among the connected
devices, only from its first message after the handshake (a replayed handshake sends none).

The service worker seals every `/file`, `/upload` and `/answer` request the page makes (images,
video with ranges, downloads, a file opened in a new tab, whose response keeps its sandbox
policy) and its own notification answers; the page seals its uploads and text reads itself
(`sealedFetch`), so they work before the service worker controls the page.

Why the page's own crypto rather than a library: WebCrypto has X25519, AES-GCM, SHA-256 and HMAC,
and can use a key it will not export; no library offers Noise on non-extractable keys. mobimux uses
`snow`; a fixed test vector (`web/src/noise.test.ts` and `secure.rs`'s tests) holds both to the same
bytes, and the end-to-end tests hold them to each other.

## The relay

`relay/`: a Worker (`src/index.ts`) and its Durable Object `Relay`, one per deployment
(`idFromName("mobimux")`), with the WebSocket Hibernation API, so idle connections cost no
duration.

- `GET /_relay/host` (WebSocket): mobimux. The DO sends `{"t":"challenge","nonce"}`; mobimux
  answers `{"t":"proof","sig"}` (ECDSA P-256, SHA-256, over `mobimux-relay-v1:<nonce>`, the r‖s
  form WebCrypto checks), and hears `{"t":"ready"}`. A host that proves itself replaces any earlier
  one (and the phones it carried reconnect); one that does not within 10 seconds is closed. mobimux
  sends `ping` every 20 s, answered by the runtime (`setWebSocketAutoResponse`) without waking the
  DO; the DO reads `getWebSocketAutoResponseTimestamp` to tell a host gone silent (60 s) from one
  that is there.
- `GET /ws` (WebSocket): a phone, from a page of the relay's own origin. Tagged with a random
  stream number. With mobimux there, the DO sends mobimux `OPEN_WS` and the phone `carrier
  online`; otherwise the phone hears `online: false, since` and waits, parked, at no cost, until
  mobimux comes back. At most 32 phone sockets. When mobimux leaves, every phone it carried is
  closed: its channel's keys lived in mobimux's process, so the page reconnects and parks.
- Any other `GET`/`HEAD`: the app's files and `/key`, fetched from mobimux over the same link and
  streamed back (with `encodeBody: "manual"`, so Brotli copies pass untouched). With mobimux away,
  a page load gets a short page (503) saying since when; the service worker serves the app from
  the phone's cache instead, and the page shows the same as a bar. Other methods get 405: all
  else is sealed.
- Frames on mobimux's link: `[u8 type][u32 stream][payload]`. To mobimux: `OPEN_WS` (JSON: path,
  origin, host, user agent, address), `OPEN_HTTP` (method, path, headers, address), `DATA_BIN`,
  `DATA_TEXT`, `CLOSE`. From mobimux: `DATA_BIN`, `DATA_TEXT`, `CLOSE`, `HTTP_HEAD`, `HTTP_BODY`,
  `HTTP_END`.
- The DO stores `offline_since` (a time) when mobimux leaves; nothing else. No logs: the Worker
  writes none, and `observability` is off in its configuration.

mobimux side (`src/relay.rs`): connects to `wss://<relay>/_relay/host` (TLS checked against the
system's certificates), proves itself, and serves each `OPEN_WS` as a channel exactly like a direct
`/ws` (same Host and Origin checks; the address is the one the relay saw) and each `OPEN_HTTP`
through the same router as a direct request. It reconnects after a drop with waits of 1, 2, 4… up
to 30 seconds, and at once when a `ping` goes unanswered for 10 seconds (a laptop waking from
sleep). For a relay behind Cloudflare Access it sends a service token's `CF-Access-Client-Id` and
`CF-Access-Client-Secret` with the upgrade, from the two lines `--relay-access-stdin` reads (the
client id, then the secret) or from `MOBIMUX_RELAY_ACCESS_CLIENT_ID` and
`MOBIMUX_RELAY_ACCESS_CLIENT_SECRET`; an upgrade answered 302, 401 or 403 is logged as Access
turning the link away. Prefer stdin: on macOS `ps eww` shows a process's environment, so an
environment secret is visible in the process list.

## Setting up a device through the relay

A passkey belongs to the host name the page is opened at, so a phone using the relay sets one up
there (and once more on the tailnet name, if it uses both). Setup codes work through the relay.
Besides each address's Fibonacci waits, 10 wrong codes in all from the relay end every live code,
since the internet has more addresses than a tailnet.

## Installing the relay

Steps for users are in [README.md](README.md) ("Reach it from anywhere"). The Worker's name, and
any custom domain, are the user's choice in their own `relay/wrangler.jsonc` (or the dashboard);
nothing in mobimux or the relay's code names an address or account. `HOST_KEY` is a public key,
kept as a Wrangler secret so the tracked configuration needs no edit beyond the name. Settings that
name an account or domain can live in an untracked copy, `relay/wrangler.local.jsonc` (ignored by
git), deployed with `npx wrangler deploy -c wrangler.local.jsonc`.

To run it locally: `npx wrangler dev --port 8787 --var HOST_KEY:$(mobimux relay-key)` in `relay/`,
and mobimux with `--relay http://localhost:8787` (a secure context for WebCrypto, passkeys and the
service worker, as `localhost` is). [TESTING.md](TESTING.md) has the checks.

**Behind Cloudflare Access.** Access in front of the relay's address adds a login before anything
reaches the Worker. Its application needs two policies: the user's own login, for phones (the
browser keeps Access's cookie, so the page, `/ws` and the service worker's requests pass), and
Service Auth for a service token, for mobimux, which has no browser. mobimux takes the token on
stdin with `--relay-access-stdin`, or from its two environment variables; on a Mac, the launchd
agent in DESIGN.md reads the Keychain at start and pipes the two lines in, so neither a file nor
the process environment holds the secret.

## Costs

Durable Objects on the Workers Free plan (SQLite-backed): 100,000 requests and 13,000 GB-s a day.
Each message into the DO is 1/20 of a request; messages out are free; a new WebSocket is one. A
terminal open sends about 10 frames a second, about 43,000 requests a day if left open all day;
chat is much lighter. Hibernated connections cost no duration. See [DO
pricing](https://developers.cloudflare.com/durable-objects/platform/pricing/) and
[limits](https://developers.cloudflare.com/durable-objects/platform/limits/).

## Gotchas

- A DO lives near where it was first used; every message makes that trip, even when phone and
  laptop travel together.
- Deploying the relay, or Cloudflare updating its runtime, drops the WebSockets; both ends
  reconnect.
- Cloudflare closes a WebSocket idle for 100 seconds: mobimux pings every 20 s, and a page in sight
  that has heard nothing for 30 s pings too.
- The relay's address is a new site to the browser: a passkey, the installed app and notifications
  are set up there separately from the tailnet address.

## Later

- Compress large messages (a chat's first page) before sealing them; nothing compresses them on
  the way, as before.

## Tested

Locally only, on 2026-12-05: Rust unit tests (handshake bytes against a fixed vector, pieces and
tampering, a locked page's channel, sealed requests, Funnel, relay proof and addresses, relay code
cap), the page's Noise against the same vector in Node, and headless Chrome against `wrangler dev`
(workerd 1.20261201.1) and against mobimux's own port: passkey setup from the enroll link through
the relay, a reload staying in, sealed `/file` (whole and a range), an `<img>`, a sealed upload, a
plain `/file` refused, mobimux stopping (away bar, the app from the cache) and starting again (the
page reconnects by itself), lock and unlock in place, a wrong code, a changed identity key and
trusting the new one from a link. Not yet: a deployment on Cloudflare (real TLS, the edge's idle
timeouts, hibernation over hours), iOS Safari and Firefox, push notifications' buttons through
the relay, and a phone moving between networks.

## Sources

- [Noise Protocol Framework](https://noiseprotocol.org/noise.html), [snow](https://github.com/mcginty/snow)
- [Web Crypto API (X25519, AES-GCM)](https://developer.mozilla.org/en-US/docs/Web/API/SubtleCrypto)
- [Durable Objects: WebSocket hibernation](https://developers.cloudflare.com/durable-objects/best-practices/websockets/),
  [State API](https://developers.cloudflare.com/durable-objects/api/state/)
- [RFC 9458, Oblivious HTTP](https://www.rfc-editor.org/rfc/rfc9458): the same idea for one-shot
  requests
