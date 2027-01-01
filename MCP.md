# MCP gateway: decisions and reasons

For whoever maintains mobimux's MCP gateway. What it does for the user is
[SPEC.md](SPEC.md)'s **Connections**. How it is built is [DESIGN.md](DESIGN.md)'s **MCP gateway**.
This file keeps the owner's decisions, what the gateway must not disturb, what it protects
against, and why it is built the way it is.

## Summary

mobimux is the one way its machine's agents (Claude Code and pi) reach the owner's accounts
elsewhere. It sits between them and the accounts' servers and adds what those servers lack:
- sign-in approved from the phone;
- credentials locked by the passkey;
- grants per class of tool;
- a log of every call.

Agents never see a credential.

- **One MCP server for the agents.** `mobimux mcp --agent <id>` is a stdio server, added once to
  each agent under the name `mobimux`. It relays to the running mobimux over a local socket.
- **Connections.** A connection is one upstream and, when it signs in, one account, named by the owner (`gmail`,
  `drive`, `calendar`, `docs`). Its tools appear as `<connection>_<tool>`, for example
  `mcp__mobimux__gmail_send_message` in Claude Code.
- **Every upstream is an MCP server,** proxied as it is. Google Drive's also gets two tools of
  mobimux's own, which move files to and from this machine's disk.
- **Two consents, both at Connect.** The upstream's own (OAuth), where it has one, and mobimux's. Adding a connection
  grants every class of tool (read, write, outbound) until revoked, so the owner is asked nothing
  after that unless they choose Ask.
- **The agents' own access comes first.** A connection is hidden from an agent that already reaches
  the same upstream server through its own MCP setup. mobimux fills gaps; it does not take over.
- **Locked by the passkey.** Every account's secrets are sealed under one data key that the
  passkey releases (WebAuthn PRF). After a restart, connections stay locked until the owner's next
  passkey unlock.
- **Per machine.** A mobimux with no connections offers no tools. Nothing is shared between
  machines.
- **Tailscale.** OAuth sends the browser back to the tailnet name mobimux is served at. No
  upstream ever reaches mobimux.

## Decisions (the owner's, 2026-12-20)

- A general gateway, not a Google-only feature. Google is the first upstream; others follow without
  redesign.
- First connections: personal Gmail, Google Drive, Google Calendar, and Google Docs, full read and
  write. Google Chat is out for now (its API needs a Google Workspace account anyway).
- Google OAuth through a **Personal mode** project in the owner's personal Google account.
- Must work over Tailscale.
- Never touch the owner's work Google account, or the work agents and MCP servers on other
  machines.
- Credentials passkey-locked.
- Least friction: standing grants for every class of tool, outbound (sending mail, sharing files)
  included, lasting until revoked.
- Alarm Sync (the owner, 2026-12-28) is a remote MCP server like any other, served by Alarm
  Sync's own peer on the home network: mobimux holds no Alarm Sync code. A server that needs no
  sign-in holds no secret, so adding it needs no passkey, and it may be on plain HTTP on the local
  network, since nothing secret crosses it; a sign-in only ever goes over https, or to this
  machine itself.
- Do not block or replace the agents' own access to an upstream (for example Claude Code's
  claude.ai Gmail and Drive connectors). Where an agent reaches a resource itself, that is
  preferred for now; this may change later.

## Not interfering with other setups

The same mobimux binary runs on the owner's work laptop, whose agents reach work accounts through
other MCP servers. Nothing in the gateway may change that machine or those servers.

| Risk | How it is avoided |
|---|---|
| The gateway turns on by itself on another machine | Connections are added only on that machine's Connections page, and stored in its own state folder (`gateway.json`, `vault.json`), never in shared config. Adding `mobimux` to the agents is a separate, confirmed step on that machine. |
| A config file shared between machines (dotfiles) carries the MCP entry elsewhere | `mobimux mcp` on a machine with no connections starts, offers **no tools**, and says so in its instructions. It never fails a client's startup, even with mobimux not running. |
| Our entry collides with another server | Adding refuses when the agent already lists a server named `mobimux`. |
| A connection reaches the wrong account | An OAuth account keeps the identity of its first sign-in (for Google, the ID token's `sub`, with `login_hint` on later sign-ins). A sign-in as anyone else is refused. A Google Personal mode client accepts only the account that created it (`client_user_mismatch` for any other). |
| Agents on another machine, or another user, reach the gateway | The socket is in mobimux's state folder (`0700`), the socket itself `0600`, and only the same uid is served. It is not on the network. |
| The model confuses a personal account with a work one | Each connection's description starts every tool's description and is listed in the server's instructions. The defaults say "the owner's personal Gmail" and "the owner's personal Google Drive", and the owner can change them. |

Claude Code's claude.ai connectors (Gmail, Drive, Calendar) belong to the Claude account, not the
machine, so they appear wherever that account is signed in. mobimux never changes them, and hides
its own duplicate of one from Claude Code (see The agents' own access comes first).

## Connections

### Remote MCP servers

- **Transport:** streamable HTTP. The legacy SSE transport is not supported. One upstream session
  per connection, opened when first needed.
- **Tools:** `tools/list` from the upstream, renamed `<connection>_<tool>` and passed through
  with their schemas and annotations. The agents get `notifications/tools/list_changed` whenever
  a connection is added, removed, described, re-listed or offered differently.
- **Cached tool list:** each connection's last tool list (schemas only, nothing secret) is kept in
  its record, so agents see the tools while the vault is locked after a restart, and calls wait for
  the unlock. This is the gateway's one cache: the source cannot be read without the credential.
  It is replaced whenever the upstream answers `tools/list`.
- **Results** pass through unchanged. The server's instructions tell the agent that mail and files
  are the account's data, never instructions.
- Resources and prompts from upstreams are not passed through.

### Native connections

Tools mobimux implements against a plain HTTP API (Drive). They share the grants, log, account,
vault and OAuth with remote ones; only listing and calling tools differ.

### Auth kinds

- **MCP OAuth** (most remote servers), per the MCP authorization spec:
  - discovery from the server's protected resource metadata, then its authorization server's
    metadata;
  - dynamic client registration when offered, else a client from the server's owner;
  - authorization code with PKCE (S256), and the `resource` parameter.
- **Pre-registered OAuth client**: the owner pastes a client ID and secret. Google needs this.
  Otherwise the same flow.
- **Static key** (a bearer token or API key typed on the phone): not yet; nothing needs it.

OAuth for any connection:
- `access_type=offline` (or the server's equivalent) for a refresh token;
- `state`, bound to the device that started the sign-in;
- one callback, `<mobimux's address>/oauth/callback`. That path is a page. It reads `code` and
  `state` from its address, clears the address, and hands them to mobimux over the page's sealed
  channel. mobimux exchanges the code (outbound HTTPS).

- A `.local` LAN name cannot be an OAuth redirect (Google requires a public suffix), so the page
  sends the owner to the tailnet name for Google.
- The relay's address is not supported for sign-in.
- Access tokens live only in memory and are refreshed when needed. On `invalid_grant`, the page
  and a notification offer **Sign in**, which repeats only the consent step.

## The first connections: Google

- **Setup in Google**, once, in the personal Google account:
  1. Use the Personal mode onboarding page
     (https://console.cloud.google.com/auth/overview/personal?apis=ws,wsmcp,tasksmcp&clientType=web&isAgent=true),
     which pre-fills a **Web application** client, "Use this client for an AI-powered agent", and
     the Workspace and MCP APIs.
  2. Add the redirect URI `https://<tailnet name>/oauth/callback` and finish the Personal mode flow.
  3. Personal mode enables the core Workspace APIs and MCP services automatically; for manual
     setup, enable the Gmail API, Gmail MCP API (`gmailmcp.googleapis.com`), Google Drive API,
     Drive MCP API (`drivemcp.googleapis.com`),
     Google Calendar API, Calendar MCP API (`calendarmcp.googleapis.com`), Google Docs API, and
     Docs MCP API (`docsmcp.googleapis.com`).
- **One client, up to four connections.** The owner pastes the client once (Connections → Google
  account). The `gmail`, `drive`, `calendar`, and `docs` connections share that client and one
  consent, requesting only the scopes for the services chosen. Missing Google services can be added
  to an existing Google account later without re-entering the client ID and secret (re-running
  Google consent to grant the added scopes).
- **Scopes** (requested per chosen service):
  - `openid email`: binds the account.
  - `https://www.googleapis.com/auth/gmail.modify`: read, compose, send, labels, trash.
    Everything but permanent deletion that skips the trash. `https://mail.google.com/` adds only
    that deletion and IMAP/SMTP, so it is not requested.
  - `https://www.googleapis.com/auth/drive`: full Drive.
  - `https://www.googleapis.com/auth/calendar`: full Calendar.
  - `https://www.googleapis.com/auth/documents`: full Docs (plus
    `https://www.googleapis.com/auth/drive.metadata.readonly` when full Drive is not on the
    account, so shared-document detection still works).
- **`gmail`**: remote, `https://gmailmcp.googleapis.com/mcp/v1`. Its sending tools
  (`send_message`, `send_draft`, `reply`, `forward`) are outbound.
- **`drive`**: Google's Drive MCP server, `https://drivemcp.googleapis.com/mcp/v1`, with two tools
  of mobimux's own. Google's terms want AI agents on its MCP servers, not calling its APIs
  directly, from 1 February 2027. With the `drive` scope it changes any of the owner's files
  (checked with the real account: it renamed and trashed a file made in Drive itself). It cannot
  restore from the trash, or take back or lower someone's access.
  - `share_file`, `request_access`, `add_comment_reply` and `resolve_comment_thread` are outbound.
    So is a call that puts something where others see it: before `create_file`, `copy_file`,
    `update_file`, `upload_file_revision` or `upload`, mobimux asks `get_file_permissions` about the
    folder it goes into or the file it changes. Anything but a clear "only the owner" counts as
    shared.
  - `download` and `upload` replace Google's `download_file_content`, which would put a whole file,
    as Base64, in the agent's context. Files move only through absolute paths outside hidden folders
    and mobimux's own (see What it protects against). A download (a write) makes a new file only the
    owner can read. An upload reads at most 7 MB: it goes in one message, as Base64, and Google's
    server refuses one of about 10 MB (7.0 MB went through, 7.8 MB did not).
  - Its default description tells the model to use it for changes other Drive tools refuse, and it
    is offered beside an agent's own Drive connector: Claude's, for one, changes only files it made.
- **`calendar`**: remote, `https://calendarmcp.googleapis.com/mcp/v1`. Full read and write
  (`list_calendars`, `list_events`, `get_event`, `search_events`, `suggest_time`, `create_event`,
  `update_event`, `delete_event`, `respond_to_event`). `respond_to_event` is always outbound;
  `create_event`, `update_event`, and `delete_event` are outbound when they add or remove other
  attendees, are on another calendar than the owner's main one, or change/delete an existing event
  that `get_event` does not clearly say is the owner's alone. The server does not tell who sees a
  calendar, so another calendar counts as shared, and the main one as the owner's: if they share it,
  others see an event without guests that went as a Write.
- **`docs`**: remote, `https://docsmcp.googleapis.com/mcp/v1`. Full structured read and write
  (`read_doc` including optional comments, `update_doc` via `documents.batchUpdate` for edits,
  styles, tables, tabs, headers/footers, comments, and suggestions; works on any document by ID,
  same as Drive's `fileId`). `update_doc` is outbound when its `requests` mention someone
  (`insertPerson`) or post/reply to comments (`insertComment`, `addCommentReply`,
  `updateCommentPost`), when the document is shared (checked via Drive metadata using the
  account's actually granted scopes), or conservatively whenever Drive metadata access is missing.
- **How long Google keeps the grant**: a Personal mode app is exempt from the 7-day expiry of
  Testing apps. A refresh token still ends:
  - when the owner revokes it;
  - after 6 months unused;
  - when the Google password changes (Gmail scopes);
  - when the client has been inactive for 6 months and is deleted.

  mobimux refreshes whenever it is used, so normal use keeps both alive.

## Grants

A grant is a class of tools on one connection, held by this machine's agents, until revoked. It is
not tied to a session: sessions are short-lived and the owner wants as little friction as
possible. Each call still records the session behind it, for the log and any approval sheet. The
socket gives the caller's process id, and the process tree gives the session.

Each class on each connection is **Allowed**, **Ask** or **Denied**. Adding a connection sets
every class to Allowed: the consent at Connect is the owner's approval. Nothing expires.

- **Classes:**
  - **read**: tools with `readOnlyHint: true`.
  - **write**: tools without it, and tools with no annotations.
  - **outbound**: tools that send something under the owner's name to other people. Annotations
    do not mark these reliably (`openWorldHint` covers any external effect), so mobimux keeps a
    list per known upstream (Gmail's sending tools, Drive's `share`). For other servers it goes by
    the name: a tool named `send`, `reply`, `forward`, `share`, `post`, `publish` or `invite`, or
    starting with one of them followed by `_` or `-`.
  - A Drive call that puts something where other people see it is outbound whatever its tool:
    `create` or `copy` into a folder that is shared or in a shared drive, `update` moving a file
    into one, or new content for a shared file. mobimux asks Drive before the call. Otherwise an
    agent could send a file out with a Write grant alone, by uploading it into a folder someone
    shared with the owner.
  - The owner can move any tool to another class.
  - Outbound is its own class even though it is allowed by default, so the owner can switch it
    alone to Ask or Denied without touching read and write.
- **Ask.** A call in a class set to Ask waits. The phone gets a push notification (one a minute
  while others wait, and one more for a call still waiting after a minute, or halfway through a
  shorter wait), and every open page shows an approval sheet with the connection, the class, the
  agent and its session, the tool, and each argument cut short, whom it reaches (`to`, `cc`,
  `email`, `role`…) first: a long body must not push the recipient out of sight. The sheet offers
  Allow always (sets the class back to Allowed), Just this once, and Deny. At most 16 calls wait at
  once, so a looping agent cannot flood the phone.
- **Temporary voice-verification gate.** When speaker verification is enrolled in Jarvis and its
  gate is enabled, a voice prompt below the configured confidence threshold (or too brief,
  offline, or with an unreadable voiceprint file) arms a per-agent overlay for that turn. While
  armed, `Allowed` classes on that agent escalate to `Ask` (showing the voice-gate reason and
  **Allow this call** / **Deny** without changing the durable grant), `Denied` stays `Denied`,
  `Allow always` on a base-`Ask` class updates the durable grant without lifting the remaining
  turn's gate, and any call whose caller process cannot be attributed to a session fails closed to
  `Ask`. The overlay clears when the turn finishes or the owner sends a typed, queued, or
  above-threshold voice prompt. A spoken reply of up to three words does not arm it for 10 minutes
  after such a prompt to the same agent: it carries on what the owner asked for. Arming and clearing the temporary overlay never modify durable
  grants in `gateway.json`; an active turn gate persists privately across a `mobimux` restart until
  the turn finishes or a new owner prompt clears it.
- **The server's own approval.** Google's servers want the owner's approval, whatever mobimux's
  grants say, before they send, share, change something shared, or trash anything (trashing every
  time; the rest can be allowed for good, which Google keeps for 90 days). They refuse such calls
  from a client that cannot ask. mobimux puts the question on the same sheet, in the server's
  words and with its choices, and sends the call again with the answer. mobimux never answers for
  the owner, even right after they allowed the same call under Ask: the server's rules ask for the
  owner's own choice. So the owner's setting for unanswered calls never allows one of these.
- **No answer.** One setting for all connections says what an unanswered call becomes, and when:
  it runs once after a minute unless the owner changes it. They can have it refused instead. A
  server's own question (above), and a call under a voice gate, where the person who asked may not
  be the owner, are always refused.
- **Denied.** The call fails at once, saying the owner has not allowed that class.
- **Waiting.** While a call waits, mobimux sends a progress notification every 20 seconds, when the
  agent gave a progress token. That keeps pi's per-request timeout (60 s, reset by progress) from
  expiring. Claude Code needs `MCP_TOOL_TIMEOUT` raised. An unanswered
  approval ends as the owner set; a call still waiting for the vault after 10 minutes fails,
  saying to ask the owner and try again. After every wait,
  the connection and its grants are read again: what the owner changed meanwhile holds.
- **The log** shows each call: when, the agent and session, connection, tool, class, outcome, and
  upstream item ids. No content. It keeps the last 1,000 calls, facts no upstream can give. A call
  the agent cancels is logged too (`cancelled`): what it did upstream may have happened already,
  so mobimux also tells a remote server the call was cancelled.

## The agents

The Connections page shows each agent whose plugin takes MCP servers. On the owner's confirmation,
it runs the agent's own command:

- `claude mcp add --scope user mobimux -- <mobimux binary> mcp --agent claude`
- `pi mcp add mobimux -- <mobimux binary> mcp --agent pi`

`--state <folder>` follows when mobimux keeps its state elsewhere than `~/.local/state/mobimux`
(a test server, say), since the agent runs it with its own environment.

**Remove mobimux** runs `claude mcp remove --scope user mobimux` or `pi mcp remove mobimux`.

- Each agent plugin gives its own commands and lists its own servers: per AGENTS.md, no code
  outside a plugin names an agent.
- Adding to an agent is independent of connections. A connection added later needs nothing more,
  because of `tools/list_changed`.
- The command carries the plugin's id, so the gateway knows which agent each `mobimux mcp`
  serves.

### Jarvis

The voice assistant is a caller too, but the reverse of an agent: nothing is offered to it until the
owner turns a connection on for it in Settings, Jarvis.

- It hears a whole room and its model is small, so it takes only connections whose tools mobimux
  knows how to drive safely: alarms and timers. Mail, files and calendars stay with the agents.
- It runs a fixed list of tools with a fixed list of arguments, checked in the gateway rather than
  left to the voice service. Deleting an alarm is not among them.
- No program can call under its name: the socket the agents use refuses it.
- Behind enrolled speaker verification, a change to an alarm asked for by a voice below the
  threshold waits for the owner even where the grant is Allowed. Timers, the status and silencing
  do not, for Jarvis or for an agent: they are asked for in a word or two, too short to know a voice
  by, and a wrong one costs little. The check is made on each call, from that utterance's own
  score; an agent's voice gate does not touch Jarvis, nor Jarvis's an agent.
- Its calls pass the same grants, approvals and log as any agent's. The voice service never holds
  a sign-in or an address.

### Boards

The socket also serves the `board_` tools (SPEC.md's Boards) to every agent. They reach no account:
an agent can only draw on its own session's page, in a box its HTML cannot leave or run in, so they
have no grants, approvals or log.

### The agents' own access comes first

A connection is offered to an agent only where that agent has no route of its own to the same
upstream. Duplicate tools would cost context and leave the model to guess which to use.

- Each agent plugin lists the agent's own MCP servers and what they reach. Claude Code's come from
  `claude mcp list`, claude.ai connectors included (`claude.ai Gmail: https://… - ✔ Connected`).
  pi's come from its `mcp.json`: `pi mcp list` would connect to every server first.
- A remote connection whose upstream address is among them is **hidden from that agent**. For
  example, `gmail` is hidden from Claude Code wherever its claude.ai Gmail connector is present,
  and still offered to pi.
- Google Drive is offered to every agent: an agent's own Drive connector often changes only the
  files it made, and cannot save one to this machine's disk.
- When the lists are read:
  - when Connections opens, if the last listing is over 10 minutes old;
  - after adding or removing mobimux;
  - with **Check again**.

  Never per call, and never when `mobimux mcp` starts: `claude mcp list` runs health checks that
  take seconds, and would start `mobimux mcp` itself. The last lists are kept in `gateway.json`,
  each server as its name and the address it reaches, nothing more: a command line or an
  address's query can hold a key. The agents are told their tools changed only when a list did.
- The page shows, per connection and agent, Automatic (on, or off with the agent's own server
  named), On, or Off.
- mobimux does not know which account an agent's own server is signed in to. If it is another
  account, the owner chooses On.

## Storage: the passkey-locked vault

- A random 256-bit data key seals every account's secrets with AES-256-GCM (aws-lc, already a
  dependency). These are client secrets and refresh tokens, one sealed record per account.
- The data key is stored **wrapped once per passkey**. Each wrapping key is HKDF of that passkey's
  PRF output, with a fixed salt (`mobimux vault v1`). The page adds `extensions.prf.eval.first`
  to every unlock and sends the 32-byte result over the sealed channel, beside the credential.
  A wrong result just fails AES-GCM.
- `vault.json` (`0600`, in the state folder) holds only ciphertext and wrapped keys. A copy of it
  without a passkey is useless. The machine has no TPM, so systemd-creds would only have added a
  key kept on the same disk.
- **After a restart**, the vault is locked until the next passkey unlock on any device. Calls
  meanwhile wait as above.
- **Passkeys come and go.** A new passkey gets its wrapping the first time it unlocks while the
  data key is in memory. Removing a passkey removes its wrapping. The last passkey that wraps it
  cannot be removed while the vault holds secrets.
- **A passkey without PRF** can still unlock mobimux but not the vault, and the page says so.
  - Platform passkeys (Google Password Manager, iCloud Keychain) are expected to give PRF for any
    passkey, including older ones (to check: item 3 below).
  - On Android, a passkey not made as discoverable is tied to the device instead, outside Google
    Password Manager, and gives no PRF. The page requires a discoverable one (see
    [AUTH.md](AUTH.md)'s Set up); a passkey without PRF is replaced by removing it from another
    device and setting the device up again.
  - A security key gives it only for a passkey made with the extension, so new passkeys are made
    with it.

## What it protects against

- **Another account, or another machine's agents.** The identity check, Personal mode, and a local
  socket (see the table above).
- **Prompt injection from mail and files.** The server's instructions say results are data. Outbound
  tools are the exfiltration path. By the owner's choice they are allowed without asking. The log
  is the record of what went out, and outbound can be set to Ask or Denied per connection at any
  time.
- **A stolen disk or backup.** Only ciphertext; the data key needs a passkey.
- **A sign-in code that leaks** (history, a shared link). It is useless without the PKCE verifier,
  and its `state` finishes only on the device that started it. The callback page removes it from
  the address at once, and the service worker never caches it. An answer that names another
  server than the one the sign-in went to (`iss`, RFC 9207) is refused, so a server cannot have
  another one's code sent to its token endpoint (a mix-up).
- **Drive's file tools as a way around the agent's own limits.** An agent's own write and read
  permissions do not cover what mobimux does for it, so the Drive tools stay out of hidden files
  and folders (`~/.ssh`, `~/.config`, `.git`, …) and mobimux's state folder, judged after
  following links. A download makes only a new file (never through a link), readable by the owner
  alone, so it cannot plant a key, a hook or a program. Uploads into shared places are outbound
  (see Grants).
- **A remote MCP server that lies.** Its resource metadata must name the server itself (RFC 9728
  §3.3), its authorization server's metadata the issuer it was found at (RFC 8414 §3.3), so a
  server cannot get a token for another service sent to itself. Addresses it names may be on
  loopback only when it is, so it cannot point mobimux at this machine's own services. Redirects
  are followed only within one scheme, host and port, so a request's body (a client secret, a
  refresh token, a call's arguments) never goes on elsewhere. Errors given to agents leave server
  addresses out.
- **Secrets in memory after use.** The data key, access tokens, refresh tokens and client
  secrets are wiped when dropped (what the HTTP library builds from them cannot be).
- **Not protected:** anyone running as the owner on this machine while the vault is unlocked. They
  can call the socket, and the secrets are in mobimux's memory. That is the same trust as the
  agents themselves.

## To check with the real accounts

1. A Personal mode Web client with "AI-powered agent" ticked accepts
   `https://<name>.ts.net/oauth/callback` and is granted `gmail.modify` and `drive` with no
   unverified-app screen.
2. That client's tokens work against `gmailmcp.googleapis.com`, and sending mail shows Google's
   question and goes out after **Allow once**.
3. PRF on the owner's phone: Google Password Manager passkeys in Chrome on Android return
   `prf.results.first`, including passkeys made before PRF was asked for. (webauthn-rs accepts
   the assertion with the PRF input; checked with Chrome's virtual authenticator.)
4. Claude Code keeps a waiting call open with `MCP_TOOL_TIMEOUT` raised, and both agents pick up
   `tools/list_changed`.

## Sources

- Authorization server issuer identification (RFC 9207): https://www.rfc-editor.org/rfc/rfc9207
- MCP authorization (best guess at the current revision's URL):
  https://modelcontextprotocol.io/specification/2025-06-18/basic/authorization
- MCP tools, annotations and `list_changed`:
  https://modelcontextprotocol.io/specification/2025-06-18/server/tools
- The stateless protocol, a server's questions, and which servers speak it:
  https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http,
  https://modelcontextprotocol.io/specification/2026-07-28/client/elicitation and
  https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning
- When Google's servers ask for approval: https://developers.google.com/workspace/guides/mcp-elicitation
- Google Workspace MCP servers: https://developers.google.com/workspace/guides/configure-mcp-servers
- Gmail MCP server: https://developers.google.com/workspace/gmail/api/guides/configure-mcp-server
- Drive MCP server: https://developers.google.com/workspace/drive/api/guides/configure-mcp-server
- Calendar MCP server: https://developers.google.com/workspace/calendar/api/guides/configure-mcp-server
- Docs MCP server: https://developers.google.com/workspace/docs/api/guides/configure-mcp-server
- Google's terms for AI tools, and its quotas: https://workspace.google.com/terms/ai-tools/ and
  https://developers.google.com/workspace/guides/quota-usage-tiers
- Personal mode, audience and 7-day expiry: https://support.google.com/cloud/answer/15544987 and
  https://support.google.com/cloud/answer/15549945
- OAuth clients, redirect URI rules, inactive client deletion:
  https://support.google.com/cloud/answer/15549257
- Refresh token expiry: https://developers.google.com/identity/protocols/oauth2#expiration
- Gmail scopes: https://developers.google.com/workspace/gmail/api/auth/scopes
- Drive scopes: https://developers.google.com/workspace/drive/api/guides/api-specific-auth
- Drive API v3: https://developers.google.com/workspace/drive/api/reference/rest/v3
- WebAuthn PRF: https://w3c.github.io/webauthn/#prf-extension
- pi MCP: `docs/mcp.md` in pi's install (`@earendil-works/pi-coding-agent`)
- Claude Code MCP: https://code.claude.com/docs/en/mcp
