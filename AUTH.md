# Passkey lock: design

For whoever maintains mobimux's login. What it does for the user is in [SPEC.md](SPEC.md) (Access
and security); how to use it is in [README.md](README.md). This file records how it works, what it
protects against, and why it is built this way.

## Summary

mobimux is locked with a **passkey**: a WebAuthn credential the phone keeps in Google
Password Manager (synced to the owner's other Android devices) and unlocks with the fingerprint or
screen lock. A web page cannot ask for a fingerprint directly; asking for a passkey with user
verification is how it gets one. Tailscale stays the network gate; the passkey proves the owner is
the one holding the device, and is the only gate if mobimux is ever reachable from the internet.

- Always on: every connection to the agents needs a login made with a passkey. A fresh install
  has none, and shows only the lock screen until one is set up.
- A login belongs to a browser's **device key**, which the browser keeps in WebCrypto and never
  lets out, and which every connection proves in its end-to-end handshake (see
  [RELAY.md](RELAY.md), "The secure channel").
- The login locks again by the owner's rule: **once a day** (default), **after 15 minutes away**,
  or **every time mobimux is opened**. One touch of the sensor unlocks it.
- A device sets up its own passkey with a one-time code: from `mobimux enroll` on the server (the
  only way to the first passkey, and the recovery path), or from Settings on a device that is in.
- The last passkey cannot be removed, so there is no state in which mobimux is open.
- Wrong codes and failed unlocks make the address they came from wait 1, 1, 2, 3, 5, 8… seconds
  (at most 15 minutes) before its next try, until one succeeds.

## How it works

Code: [src/auth.rs](src/auth.rs) (logins, passkeys, codes), [src/server.rs](src/server.rs) (the
page's locked and unlocked phases), [web/src/passkey.ts](web/src/passkey.ts) (page).

### Where it applies

- **A page's channel** (`/ws`, directly or through the relay): the handshake names the device key;
  `hello` says whether its login is in. A locked page's channel stays open for the passkey steps
  only: anything else is answered `locked`. A step that lets it in answers `unlocked`, and the same
  channel carries on with the tree and its view. Every 20 seconds, and when the page comes back
  into sight, the login is checked again; once it is locked or removed the page hears `locked`
  and is back to the steps.
- **`GET /file`**, **`POST /upload`** and **`POST /answer`**: served only to a request sealed in a
  channel of its own (by the service worker, or the page for uploads and reads), and only when that
  channel's device is in: 401 otherwise, and always 401 to a plain request.
- **Not covered, on purpose**: the page's own files, agent icons and `/key`, which hold nothing of
  the user's; the conversation, tree and settings all come over the channel.

### Ceremonies

`auth_register_start {code}`, `auth_register_finish {id, name, credential}`, `auth_login_start`
and `auth_login_finish {id, credential, prf?}`: messages on a locked page's channel, answered
`auth_options {id, options, prf?}`, `auth_error {text, wait}` or `unlocked`. A finish is taken only on
the channel that started its step, and logs in that channel's device key. The relying party is the
host name of the page's `Origin` (for example `box.tailnet.ts.net`, without the port, or the
relay's name), so a passkey belongs to the name the page was opened at, which must already be an
`--allow-host` or the relay's. An IP address cannot be a relying party.

- **Set up**: always with a setup code, whether the page is in or not. webauthn-rs's
  `start_passkey_registration` asks for user verification and excludes passkeys already set up. The
  page changes its `residentKey` from `discouraged` to `required`: only then does Android keep the
  passkey in its password manager (synced, with PRF) instead of making a key tied to the device,
  which has no PRF. A device's old passkey must be removed before it can make another. The
  code is checked at the start and used up at the finish. The passkey is stored with a name the page
  guesses from the device ("Android phone", "Mac").
- **Unlock**: `start_passkey_authentication` with every passkey set up, user verification required.
  The page uses `PublicKeyCredential.parseCreationOptionsFromJSON` / `parseRequestOptionsFromJSON`
  and `toJSON()`, so it needs no base64 code of its own.
- **Again, for guarded actions**: an unlocked page asks for the passkey once more
  (`auth_confirm_start {action}`, `auth_confirm_finish {id, credential}` → `auth_confirmed`) before
  a setup code, removing a passkey, or adding, deleting or resetting voice samples. The server
  refuses those messages without it. A confirmation is for the one action named when it started
  (which passkey, which sample), works once, within 60 seconds, on that page's channel only, and
  ends when the page locks or disconnects.
- **PRF, for connections** ([MCP.md](MCP.md)): set up asks for the `prf` extension (a security key
  gives PRF output only for a passkey made with it), and an unlock evaluates it on the input the
  server sends as `auth_options.prf`. The output goes beside the credential as `prf`, never inside
  it, and opens the connections' vault; an unlock succeeds or fails exactly as without it. The
  Connections page runs the same unlock steps on an unlocked page to open the vault.
- **Setup codes**: 8 letters from 32 (no 0/O, 1/I), shown as `XXXX-XXXX`, made by
  `getrandom`. The server keeps only their SHA-256 hashes, in memory, for 10 minutes, at most 5 at
  once (a sixth ends the oldest).
- **`mobimux enroll`** asks the running server through `<state>/control.sock` (0600, in the 0700
  state folder), which answers a code, mobimux's public key and the addresses phones open it at
  (the relay's first when there is no port of mobimux's own). It prints the code and a QR code of
  `<address>/#/setup/<code>/<key>` (or `--url`). Code and key ride in the fragment, which browsers
  never send to a server; the page takes them out of the address with `history.replaceState`
  before routing, so they stay in no history entry, pins the key (when it trusts none yet; a
  different one only after the user confirms), and fills the code in on the lock screen. Creating
  the passkey still needs a tap and the fingerprint, and the code still works once, for 10 minutes.
- Unfinished ceremonies are held in memory for 5 minutes, at most 32, and at most 3 per address
  (its oldest go first), so a stranger cannot push out the owner's.
- **Back-off**: every step is a try by its source: the tailnet login when Tailscale Serve names one,
  else the client address (the first `X-Forwarded-For` entry from a proxy on the machine). A failed
  try (a wrong or expired code, a passkey not accepted, an expired ceremony) sets the source's wait
  to the next Fibonacci number of seconds, at most 15 minutes; a try during the wait is refused with
  429 and "Too many tries. Wait N seconds" without being checked; a success clears it. At most 4096
  sources are remembered (those not waiting go first). Every failure is logged with its source.
  If a proxy gives no client address, all its visitors share one source, so a stranger's failures
  would make the owner wait too. Through the relay the source is the address Cloudflare saw;
  since anyone on the internet can try from many addresses, 10 wrong codes through the relay in
  all (since a code was last used) end every live code.

### Lock rules

A login records when the fingerprint was last given (`verified`) and when the page was last in
sight (`last_seen`). The server counts each login's sockets that are open and in sight (the page
sends `visible {on}` on `visibilitychange`).

| Rule | Unlocked while |
|---|---|
| `daily` | less than 24 hours since `verified` |
| `away` | a page is in sight, or less than 15 minutes since one was |
| `open` | a page is in sight, or less than a minute since one was (a moment to switch apps) |

Whatever the rule, every login is locked when mobimux starts: `verified` is set to 0.

**Lock now** sets `verified` to 0. On the lock screen, a browser that has got in with a passkey
before is asked for the fingerprint at once; after Lock now, and on a device that never had one, it
waits for a tap (and a new device sees **Set up this device** open).

### Device keys and storage

- **Device key**: an X25519 key pair the browser makes once per site with WebCrypto, private half
  not extractable, in IndexedDB beside mobimux's pinned key ([web/src/keys.ts](web/src/keys.ts)).
  Each unlock logs the device key in, in place of its earlier login. IndexedDB is per origin, so
  each port and the relay are separate devices to mobimux.
- **`<state>/auth.json`** (0600, folder 0700): the owner's user id, the lock rule, passkeys (public
  keys and counters, as webauthn-rs's `Passkey`; not secrets), and logins by their device's public
  key. Logins unused for 90 days are dropped. Nothing in it is secret.
- `last_seen` changes whenever a page opens, closes or goes out of sight, so it is kept in memory
  and written every minute and when mobimux stops (Ctrl-C or SIGTERM); everything else is written
  when it changes. After a crash `last_seen` is up to a minute old, which only locks a login sooner.
- **`<state>/devices.json`** (0600): the last 10 connections, for the connected devices page:
  each one's passkey name and id (public, like the stored passkeys), address, tailnet login, user
  agent and times. No device key. The page offers to remove a connection's passkey, for
  one that may have leaked; the server's log names the passkey (its first 8 characters) on every
  new connection and on removal.
- Removing a passkey ends its logins. The last one cannot be removed (the server refuses, and
  Settings shows no remove button for it).

## What it protects against

| Threat | Covered by |
|---|---|
| Someone else on the tailnet opens the address | No passkey: `/ws` and uploads refused |
| The phone, unlocked, in someone else's hand later | The lock rule; unlocking needs the owner's fingerprint or screen lock |
| Another app on the phone talks to mobimux over the VPN | No device key (it lives in Chrome's WebCrypto): refused |
| A page on another site talks to mobimux | `Origin` check (all POSTs and `/ws`, also by the relay); its own origin has another device key |
| DNS rebinding | `Host` allow list |
| A device key read by injected script | Not extractable; the CSP blocks inline and foreign script |
| A proxy, the relay or the network reads or changes what passes | End-to-end encryption to mobimux's pinned key ([RELAY.md](RELAY.md)) |
| A recorded handshake replayed | Its first message asks only for what changes nothing; everything else needs mobimux's fresh answer |
| Guessing setup codes through the relay | Per-address waits, and 10 wrong codes in all end every live code |
| A lost device | Remove its passkey in Settings from another device |
| Guessing setup codes | 32⁸ codes, live for 10 minutes, Fibonacci waits per source |
| Many unlock prompts started to push out the owner's | At most 3 unfinished per source |
| The lock turned off by mistake, or `auth.json` lost | Neither opens mobimux: always locked, `mobimux enroll` sets up again |
| Tailscale Funnel turned on by mistake | Every request Tailscale marks as from Funnel is refused without `--allow-funnel` |
| Setting up a passkey from the internet | Refused over Funnel even when allowed: setup codes work only from the tailnet |
| Locked requests that make the server hold large bodies | The lock is checked before an upload is read; every other body is at most 64 KB |

Not covered:

- Someone with a shell on the server: they own the agents anyway.
- **With `--allow-funnel`**, Tailscale no longer stands in front: anyone on the internet reaches
  the lock screen and the passkey steps, and a flaw in them (or in webauthn-rs, axum or hyper)
  would give the agents, and so a shell as the owner, to anyone. On the tailnet the same flaw is
  open only to the tailnet's own devices. Floods of requests are not limited beyond the per-source
  waits.
- The phone in someone's hand while still unlocked: they reach the agents, but cannot add or remove
  a device or change the voiceprint without the owner's passkey.
- **Notifications** show the start of an agent's message on the phone's lock screen, whatever the
  passkey lock says; turn them off, or hide notification content in Android's settings.
- **A permission prompt's Yes / No buttons** in a notification: Android may run a notification
  button without unlocking the phone. mobimux answers only while its login is unlocked by the lock
  rule, so with **Once a day** someone holding the locked phone could press **Yes** within that
  day. Choose a stricter rule, or hide notification content on the lock screen, if that matters.
- All passkeys lost: run `mobimux enroll` on the server and set up a new one.

## Rejected

- **Fingerprint for every action**: too much friction for a tool used many times an hour.
- **Android's biometric API**: only native apps can use it; a web page cannot.
- **Discoverable-credential login** (no list of passkeys sent): passkeys are made discoverable (see
  Set up), but with one owner, listing their own lets the browser offer only those that still work.
- **Tailscale identity headers alone** (`Tailscale-User-Login`): stops other people on a shared
  tailnet but not someone holding an unlocked phone, and the owner's tailnet has only their devices.
- **Hand-written WebAuthn verification**: attestation, counters and CBOR are easy to get subtly
  wrong.
- **A login cookie**: a bearer secret that whatever carries the request (the relay) could copy and
  replay; a device key proves itself without leaving the browser.
- **One passkey for all servers** (the tailnet's domain as relying party): would need every server
  to share logins; each server has its own.

## Dependency

[webauthn-rs](https://github.com/kanidm/webauthn-rs) 0.6.2 (MPL-2.0, from the Kanidm project), with
default features. It builds on RustCrypto, not OpenSSL, so the static musl build is unchanged. Using
it unmodified from an MIT project is fine; changes to its own files would have to stay MPL. Also
`sha2` (code hashes) and `getrandom` (codes), both already in the build
through other crates.

## Sources

- [Passkeys, Google for Developers](https://developers.google.com/identity/passkeys)
- [Web Authentication Level 3 (W3C)](https://www.w3.org/TR/webauthn-3/): relying party IDs, user
  verification, `parseCreationOptionsFromJSON`
- [webauthn-rs](https://github.com/kanidm/webauthn-rs), [its
  docs](https://docs.rs/webauthn-rs/0.6.2)
- [Chrome DevTools WebAuthn emulation](https://developer.chrome.com/docs/devtools/webauthn), used by
  the tests through `WebAuthn.addVirtualAuthenticator`
