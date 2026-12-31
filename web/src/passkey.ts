// Passkeys: setting one up, unlocking with one, and the lock screen shown when the server says
// this page's login is locked. The browser and phone do the fingerprint or screen lock; the server
// checks the result (see src/auth.rs). Every step goes over the page's secure channel, and a
// success lets in this browser's device key, the one that channel was opened with.

import { conn } from "./conn";
import { clearable, h, toast } from "./dom";
import { lockIcon } from "./icons";
import { syncModalIsolation } from "./zoom";
import { pin, pinFromLink } from "./keys";
import type { ServerMsg } from "./types";
import { reloading } from "./update";

/** A setup code from the link `mobimux enroll` prints as a QR code (`#/setup/<code>/<key>`),
 * until the lock screen takes it. */
let linkedCode = "";
/** mobimux's key from such a link, when it differs from the one this browser trusts: trusted only
 * when the user says so on the lock screen. */
let linkedKey = "";
/** Whether this page is in: the server sends the tree only then. */
let inside = false;
/** Fills a code into the lock screen while it is shown. */
let fillLock: ((code: string) => void) | null = null;

const ALREADY_IN = "This device is already set up: the setup code was not used";

/** Takes a setup link's code and key out of the address at once (so they stay in no history)
 * and puts them where they belong. The key is pinned at once on a browser that trusts none yet,
 * before the page's channel opens; one that differs from the trusted key waits for the user.
 * Runs before the page routes, at load and on every change of address. */
function takeLinkedCode() {
  const m = location.hash.match(/^#\/setup\/([A-Za-z0-9]{4}-?[A-Za-z0-9]{4})(?:\/([A-Za-z0-9_-]{43}))?$/);
  if (!m) return;
  history.replaceState(null, "", "#/");
  const code = m[1].toUpperCase();
  const key = m[2];
  if (key) {
    void pinFromLink(key).then((r) => {
      linkedKey = r === "differs" ? key : "";
      if (linkedKey) showLock(false);
      refreshKeyNote?.();
    });
  }
  if (fillLock) fillLock(code);
  else if (inside) toast(ALREADY_IN);
  else linkedCode = code;
}
takeLinkedCode();
window.addEventListener("hashchange", takeLinkedCode);
conn.on((m: ServerMsg) => {
  if (m.t !== "tree") return;
  inside = true;
  if (linkedCode) {
    linkedCode = "";
    toast(ALREADY_IN);
  }
});
conn.onLocked(() => (inside = false));

/** Why passkeys cannot work in this browser, or null when they can. */
function passkeysUnsupported(): string | null {
  if (!window.isSecureContext) return "Passkeys need the https address of mobimux.";
  if (typeof PublicKeyCredential === "undefined" || !("parseRequestOptionsFromJSON" in PublicKeyCredential)) {
    return "This browser is too old for passkeys. Update Chrome and try again.";
  }
  return null;
}

/** Set in a browser once a passkey has let it in: only then is the fingerprint asked for at
 * once on the lock screen. */
const HAS_PASSKEY = "mobimux.hasPasskey";

/** One passkey step: its answer, or the server's reason for refusing it. */
async function step(m: object): Promise<ServerMsg> {
  const r = await conn.ask(m, ["auth_options", "auth_error", "unlocked", "auth_confirmed"]);
  if (r.t === "auth_error") throw new Error(r.text);
  return r;
}

/** A step's options for the browser. */
function optionsOf(r: ServerMsg): Extract<ServerMsg, { t: "auth_options" }> {
  if (r.t !== "auth_options") throw new Error("mobimux answered out of turn.");
  return r;
}

function base64url(bytes: Uint8Array): string {
  let s = "";
  for (const b of bytes) s += String.fromCharCode(b);
  return btoa(s).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

/** Asks for a passkey with the server's `options`. With `prf`, the authenticator also gives the
 * passkey's secret for that input (WebAuthn's PRF), which opens the connections' vault. Gives the
 * credential for the server, and that secret (base64url) beside it, not in it, when there is one. */
export async function getPasskey(options: { publicKey: unknown }, prf?: string): Promise<{ credential: unknown; prf?: string }> {
  const why = passkeysUnsupported();
  if (why) throw new Error(why);
  const publicKey = PublicKeyCredential.parseRequestOptionsFromJSON(options.publicKey as PublicKeyCredentialRequestOptionsJSON);
  if (prf) publicKey.extensions = { ...publicKey.extensions, prf: { eval: { first: new TextEncoder().encode(prf) } } };
  let cred: Credential | null;
  try {
    cred = await navigator.credentials.get({ publicKey });
  } catch (e) {
    throw new Error(trouble(e, true));
  }
  if (!(cred instanceof PublicKeyCredential)) throw new Error("No passkey was given.");
  const first = cred.getClientExtensionResults().prf?.results?.first;
  const credential = cred.toJSON() as AuthenticationResponseJSON;
  delete (credential.clientExtensionResults as { prf?: unknown }).prf;
  if (!first) return { credential };
  const bytes = first instanceof ArrayBuffer ? new Uint8Array(first) : new Uint8Array(first.buffer, first.byteOffset, first.byteLength);
  return { credential, prf: base64url(bytes) };
}

/** A message a person can act on, for a failed passkey prompt. */
function trouble(e: unknown, unlocking: boolean): string {
  if (e instanceof DOMException) {
    if (e.name === "NotAllowedError") {
      if (!unlocking) return "Cancelled, or the passkey prompt timed out.";
      return `No passkey was given.${inside ? "" : " If this device has none for mobimux, set it up below."}`;
    }
    if (e.name === "InvalidStateError") return "This device already has a passkey for mobimux.";
    if (e.name === "SecurityError") return "Passkeys do not work at this address. Open mobimux by its https name.";
  }
  return e instanceof Error ? e.message : String(e);
}

/** A name for this device's passkey, so the list in Settings tells them apart. */
function deviceName(): string {
  const ua = navigator.userAgent;
  const android = /Android [\d.]+; ([^;)]+)/.exec(ua)?.[1];
  if (android && android !== "K") return android.trim();
  if (/Android/.test(ua)) return "Android phone";
  if (/iPhone|iPad/.test(ua)) return "iPhone";
  if (/Mac/.test(ua)) return "Mac";
  if (/Windows/.test(ua)) return "Windows computer";
  return "Computer";
}

/** Sets up a passkey on this device, with a code from another device or `mobimux enroll`. Logs
 * this page in on success. */
async function createPasskey(name: string, code: string): Promise<void> {
  const why = passkeysUnsupported();
  if (why) throw new Error(why);
  const start = optionsOf(await step({ t: "auth_register_start", code }));
  const publicKey = PublicKeyCredential.parseCreationOptionsFromJSON(start.options.publicKey as PublicKeyCredentialCreationOptionsJSON);
  // Android keeps a passkey in its password manager, which gives the PRF secret that locks
  // connections, only when a discoverable one is required; otherwise it makes a key tied to the
  // device, without PRF. The server's library asks for the latter.
  publicKey.authenticatorSelection = { ...publicKey.authenticatorSelection, residentKey: "required", requireResidentKey: true };
  // A security key gives that secret only for a passkey made with the extension.
  publicKey.extensions = { ...publicKey.extensions, prf: {} };
  let cred: Credential | null;
  try {
    cred = await navigator.credentials.create({ publicKey });
  } catch (e) {
    throw new Error(trouble(e, false));
  }
  if (!(cred instanceof PublicKeyCredential)) throw new Error("No passkey was made.");
  const credential = cred.toJSON() as RegistrationResponseJSON;
  delete (credential.clientExtensionResults as { prf?: unknown }).prf;
  await step({ t: "auth_register_finish", id: start.id, name, credential });
  localStorage.setItem(HAS_PASSKEY, "1");
}

/** Asks for the fingerprint (or screen lock) and logs this page in. The same prompt opens the
 * connections' vault, when the passkey can. */
async function unlock(): Promise<void> {
  const why = passkeysUnsupported();
  if (why) throw new Error(why);
  const start = optionsOf(await step({ t: "auth_login_start" }));
  const { credential, prf } = await getPasskey(start.options, start.prf);
  await step({ t: "auth_login_finish", id: start.id, credential, prf });
  localStorage.setItem(HAS_PASSKEY, "1");
}

/** What the server does only once the passkey is given again for it (`Guarded` in src/auth.rs). */
export type GuardedAction =
  | { do: "voice_enroll" }
  | { do: "voice_delete"; id: string }
  | { do: "voice_clear" }
  | { do: "passkey_remove"; id: string }
  | { do: "device_code" };

/** Whether a prompt of `confirmPasskey` is open: the browser shows one at a time. */
let confirming = false;

/** Asks for the passkey again for one action on an unlocked page. The server then takes that
 * action's message once, within a minute. */
export async function confirmPasskey(action: GuardedAction): Promise<void> {
  if (confirming) throw new Error("Answer the passkey prompt that is already open.");
  confirming = true;
  try {
    const start = optionsOf(await step({ t: "auth_confirm_start", action }));
    const { credential } = await getPasskey(start.options);
    await step({ t: "auth_confirm_finish", id: start.id, credential });
  } finally {
    confirming = false;
  }
}

/** Sends `m` once the passkey is given for `action`; says why when it is not. */
export async function sendConfirmed(action: GuardedAction, m: object): Promise<void> {
  try {
    await confirmPasskey(action);
    conn.send(m);
  } catch (e) {
    toast(e instanceof Error ? e.message : String(e), "error");
  }
}

let screen: HTMLElement | null = null;

/** Covers the page until it is unlocked. `ask` starts the fingerprint prompt at once, unless the
 * page is about to reload: the next one asks. */
function showLock(ask: boolean) {
  if (screen) return;
  const note = h("p", { class: "lock-note", role: "status" });
  const unlockBtn = h("button", { class: "primary lock-unlock" }, "Unlock");
  const code = h("input", {
    type: "text",
    class: "lock-code",
    placeholder: "XXXX-XXXX",
    autocapitalize: "characters",
    autocomplete: "one-time-code",
    spellcheck: "false",
    "aria-label": "Setup code",
  });
  const setup = h(
    "details",
    { class: "lock-setup" },
    h("summary", null, "Set up this device"),
    h(
      "p",
      { class: "hint" },
      "On a device that is already in, open Settings, Passkey lock, Add another device. For the first device, run mobimux enroll on the server. Then type the code here.",
    ),
    clearable(code),
    h("button", { class: "wide", onclick: () => void run(() => createPasskey(deviceName(), code.value)) }, "Create passkey"),
  );
  let busy = false;
  async function run(step: () => Promise<void>) {
    if (busy) return;
    busy = true;
    unlockBtn.disabled = true;
    note.textContent = "";
    try {
      await step();
      hideLock();
    } catch (e) {
      note.textContent = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
      unlockBtn.disabled = false;
    }
  }
  unlockBtn.onclick = () => void run(unlock);
  // mobimux's key: changed since this browser first trusted it, or another in a setup link.
  const keyNote = h("div", { class: "lock-key", role: "alert" });
  refreshKeyNote = () => {
    keyNote.replaceChildren();
    if (linkedKey) {
      keyNote.append(
        h("p", null, "This setup link names another mobimux key than the one this browser trusts. Trust it only if you just ran mobimux enroll on your own server."),
        h(
          "button",
          {
            class: "wide",
            onclick: () =>
              void pin(linkedKey).then(() => {
                linkedKey = "";
                refreshKeyNote?.();
                conn.reconnect();
              }),
          },
          "Trust the key from the link",
        ),
      );
    } else if (conn.identityChanged) {
      keyNote.append(
        h("p", null, "mobimux's key has changed since this browser first connected, so it does not connect. If you reinstalled mobimux, run mobimux enroll on the server and open its link here."),
      );
    }
  };
  refreshKeyNote();
  screen = h(
    "div",
    { class: "lock-screen", role: "dialog", "aria-modal": "true", "aria-label": "mobimux is locked" },
    h("div", { class: "lock-icon" }, lockIcon()),
    h("h1", null, "mobimux is locked"),
    h("p", { class: "hint" }, "Unlock with your fingerprint or screen lock."),
    keyNote,
    unlockBtn,
    note,
    setup,
  );
  document.body.append(screen);
  syncModalIsolation();
  const known = localStorage.getItem(HAS_PASSKEY) === "1";
  // A device that has never got in this way has no passkey yet: offer the setup instead.
  if (!known || linkedCode) setup.open = true;
  const why = passkeysUnsupported();
  // Creating a passkey needs a tap: the code is filled in, the button is next.
  fillLock = (linked) => {
    setup.open = true;
    code.value = linked;
    note.textContent = "Setup code filled in from the link. Tap Create passkey.";
    setup.querySelector<HTMLButtonElement>("button")?.focus();
  };
  if (why) note.textContent = why;
  else if (linkedCode) {
    fillLock(linkedCode);
    linkedCode = "";
  } else if (ask && known && !reloading() && document.visibilityState === "visible") void run(unlock);
  else unlockBtn.focus();
}

function hideLock() {
  screen?.remove();
  screen = null;
  fillLock = null;
  refreshKeyNote = null;
  syncModalIsolation();
}

/** Shows the lock screen's note about mobimux's key afresh, while it is shown. */
let refreshKeyNote: (() => void) | null = null;

conn.onLocked((ask) => showLock(ask));
conn.onIdentity(() => {
  if (conn.identityChanged) showLock(false);
  refreshKeyNote?.();
});
conn.on((m) => {
  if (m.t === "unlocked" || (m.t === "hello" && !m.locked)) hideLock();
});

/** Locks this page's login now (from Settings). */
export function lockNow() {
  conn.lock();
}
