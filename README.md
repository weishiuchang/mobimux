# mobimux

<p align="center">
  <img src="docs/screenshots/home.png" width="320" alt="The home page: one agent asking to proceed, another tmux screen nested beneath it, one working, two idle">
  <img src="docs/screenshots/chat.png" width="320" alt="A chat: a prompt, folded tool calls, and a reply with a table">
</p>

Extend your agents as chat views on your phone, securely!

I wanted to be able to interact with my agents running on my home servers from my phone. I prefer
TUIs so I run numerous instances of claude-code and pi in tmuxes already, and I just need something
to present those agents in a chat-like format and form factor with easy to zoom gestures. I tried
a few FOSS projects, but they were all missing critical features in some aspect or another, so I
just had AI write one for me for my needs.

Right now it supports claude-code and pi (through a pi extension). I plan on adding support for
more harnesses in the future. Here's how I run my setup:

- tailscale
- this backend rust service running on a linux/macOS server
- my android phone
- claude-code and pi agents in tmux

Tmux is needed only if you want to send prompts from your phone. Mobimux will show a read-only
view of agents running outside of tmuxes.

## What sets it apart

- **Your agents as they already run.** mobimux finds Claude Code and pi in the tmux sessions you
  started yourself; nothing to wrap or relaunch. Agents outside tmux show read only.
- **A real chat, not a scraped terminal.** Conversations come from the agent's own transcript:
  bubbles, folded tool calls, diffs. When there is no transcript, it shows the agent's screen.
- **Made for small screens and tired eyes.** Big text by default; pinch any page to change the
  text size, or use A− / A+ in Settings; wide tables and code zoom and pan on their own, or go
  full screen.
- **Answer without opening a chat.** An agent's question shows on the home page with its answers
  as buttons, and a permission prompt's notification has Yes and No.
- **Queue the next prompt** to send when the agent finishes its turn.
- **See a page your agent is building**: Preview its HTML file for a picture rendered on the server
  at your phone's size, scripts and all; nothing is kept. Needs Chrome or Chromium on the server.
- **Asides**: ask about any reply in a read-only copy of the conversation, without steering the
  agent.
- **Jarvis voice assistant** (optional, local): a floating microphone orb lets you talk to your
  agents while reading or navigating any chat, with wake words and full-duplex speech.
- **Labels with instructions**: a label's instructions go to every agent started with it.
- **Locked with a passkey** (fingerprint or screen lock), with a page of connected devices from
  which a suspect passkey can be revoked.
- **Your accounts, without handing over the keys**: connect your Gmail, Google Drive, Calendar,
  and Docs (or any MCP server) once in **Settings → Connections**, and your agents use them through
  mobimux. You choose
  per kind of action whether they may, or must ask your phone first, and every call is logged. An
  agent that already has its own way in keeps it.
- **Encrypted end to end**, phone to server, whatever carries it.
- **Reach it from anywhere**, optionally, through a relay of your own on Cloudflare's free plan:
  for a laptop that moves between networks and sleeps, with no VPN on the phone.
- **One program on the server**, beside tmux: no database, no Node, no other service.

## Setup

1. Get `mobimux` for your system from the
   [releases](https://github.com/weishiuchang/mobimux/releases) and put it in `~/.local/bin/` (on
   a Mac, run `xattr -d com.apple.quarantine ~/.local/bin/mobimux` once), or build it (see
   [Build and install](DESIGN.md#build-and-install)). It needs tmux.
2. Run it, and put it on your tailnet with HTTPS:
   ```bash
   mobimux --allow-host your-machine.your-tailnet.ts.net
   tailscale serve --bg --https=443 http://127.0.0.1:7820
   ```
3. Set up the first passkey. On the server:
   ```bash
   mobimux enroll
   ```
   It prints a setup code and a QR code. Scan the QR code with your phone (or open
   `https://your-machine.your-tailnet.ts.net` and type the code under **Set up this device**), tap
   **Create passkey**, and confirm with your fingerprint. The code works once, for 10 minutes.
   - Serve on another port: `mobimux enroll --url https://your-machine.your-tailnet.ts.net:8443`.
   - The passkey belongs to that host name: open mobimux by name, not by IP address.
   - More devices: **Settings → Passkey lock → Add another device** on a device that is in, or
     `mobimux enroll` again. Lost every passkey: `mobimux enroll`.
4. For pi, link the extension that tells mobimux which session file each pi uses:
   `ln -s "$PWD/pi-extension" ~/.pi/agent/extensions/mobimux-receipt` from the unpacked release.

To start it with the machine, see [Build and install](DESIGN.md#build-and-install) for a systemd
unit and a launchd agent. Logs: `journalctl --user -u mobimux`.

### Reach it from anywhere (optional relay)

The relay is a small Cloudflare Worker you deploy to your own Cloudflare account (the free plan
is enough). mobimux connects out to it whenever it has a network; your phone opens the relay's
address. Everything between them is encrypted end to end, so the relay cannot read it, but whoever
controls your Cloudflare account serves the page itself: protect that account with a security key.

1. In `relay/` from the repository, with Node installed:
   ```bash
   npm ci
   npx wrangler login
   ```
2. Choose your relay's name: edit `"name"` in `wrangler.jsonc`. Its address becomes
   `https://<name>.<your-subdomain>.workers.dev` (or route a domain of your own to it in the
   Cloudflare dashboard). Then deploy it and give it mobimux's relay key (a public key):
   ```bash
   npx wrangler deploy
   mobimux relay-key | npx wrangler secret put HOST_KEY
   ```
3. Start mobimux with the relay's address, adding `--no-listen` if the relay should be the only
   way in:
   ```bash
   mobimux --relay https://your-relay.your-subdomain.workers.dev
   ```
   If Cloudflare Access guards the relay's address, give mobimux a service token that the Access
   policy allows: start it with `--relay-access-stdin`, the client id on the first line and the
   secret on the second (the launchd example in DESIGN.md reads them from the Keychain). The
   environment variables are also accepted, but on macOS `ps eww` shows them.
4. Set up your phone there: `mobimux enroll --url https://your-relay.your-subdomain.workers.dev`,
   and scan the QR code as before. To your phone it is a site of its own, apart from the tailnet
   address: install the app and turn on notifications there too.

While the laptop is asleep or offline, the app still opens on the phone and says since when the
laptop has been away; it connects again by itself when the laptop is back.

## Design

- **One Rust binary** (axum) with the TypeScript frontend embedded; static on Linux.
- **No state of its own to lose.** Every 1.5 s it rebuilds the list of agents from tmux and the
  process table; conversations come from the agents' transcript files. What mobimux adds to a
  session (owned, archived, what an aside is about) is kept as tmux session options, so a restart
  loses nothing. Only labels and settings live in a small JSON file.
- **Agents are plugins, and where they run is a connector.** Each agent's support lives in its own
  folder under `src/agents/`; adding one changes nothing else. The tmux connector is the first.
- **Typing goes through tmux**: a bracketed paste, then Enter, exactly as if you typed it. Each
  prompt carries a sequence number, so a flaky phone connection never sends it twice.
- **Private by layers.** It listens only on localhost; Tailscale Serve gives it HTTPS and keeps it
  to your tailnet; a WebAuthn passkey guards every connection. To reach it on your home network
  without Tailscale, give it a certificate and an address of its own with `--https`. Traffic through Tailscale Funnel is
  refused unless you start it with `--allow-funnel`.
- **Encrypted end to end.** Inside every connection, the page and mobimux run a Noise handshake:
  the browser's own key (which never leaves it) proves which login it is, and everything after is
  sealed for mobimux's key, which the phone learns from the setup QR code. A proxy or the relay
  passes only what it cannot read; the relay remembers only when mobimux was last connected.
- **Notifications** are standard Web Push, signed with the server's own key; they pass through
  Chrome's push service encrypted.
- **Connections' sign-ins are sealed by your passkey.** They are encrypted with a secret only your
  passkey gives, so a copy of mobimux's files is useless, and they stay locked after a restart
  until you next unlock. Google needs an OAuth client of your own (made once, in Google's Personal
  mode); the Connections page walks you through it.

More: [SPEC.md](SPEC.md) (what it does), [DESIGN.md](DESIGN.md) (how), [AUTH.md](AUTH.md) (the
passkey lock), [RELAY.md](RELAY.md) (the relay and the encryption), [MCP.md](MCP.md) (connections).

## Licence

MIT. See [LICENSE](LICENSE).
