// This browser's keys for mobimux, in IndexedDB (per site, so the tailnet address and the relay's
// each have their own): the device key, whose private half WebCrypto never lets out, and the pin,
// mobimux's public key as this browser first learned it. Shared by the page and the service
// worker; nothing here touches the DOM. See RELAY.md, "Keys".

import { type Bytes, newKeyPair, publicBytes } from "./noise";

const DB = "mobimux";
const STORE = "keys";
const DEVICE = "device";
const PIN = "pin";

let opened: Promise<IDBDatabase> | null = null;

function db(): Promise<IDBDatabase> {
  opened ??= new Promise((resolve, reject) => {
    const req = indexedDB.open(DB, 1);
    req.onupgradeneeded = () => req.result.createObjectStore(STORE);
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
  });
  return opened;
}

async function get<T>(name: string): Promise<T | undefined> {
  const d = await db();
  return new Promise((resolve, reject) => {
    const req = d.transaction(STORE).objectStore(STORE).get(name);
    req.onsuccess = () => resolve(req.result as T | undefined);
    req.onerror = () => reject(req.error);
  });
}

/** Stores `value` as `name`; with `onlyNew`, only if there is none yet (whether it did). */
async function put(name: string, value: unknown, onlyNew = false): Promise<boolean> {
  const d = await db();
  return new Promise((resolve, reject) => {
    const store = d.transaction(STORE, "readwrite").objectStore(STORE);
    const req = onlyNew ? store.add(value, name) : store.put(value, name);
    req.onsuccess = () => resolve(true);
    req.onerror = (e) => {
      if (onlyNew && req.error?.name === "ConstraintError") {
        e.preventDefault();
        resolve(false);
      } else reject(req.error);
    };
  });
}

function unb64url(s: string): Bytes {
  const bin = atob(s.replace(/-/g, "+").replace(/_/g, "/"));
  return Uint8Array.from(bin, (c) => c.charCodeAt(0));
}

interface DeviceKey {
  pair: CryptoKeyPair;
  pub: Bytes;
}

/** This browser's device key, made the first time. The page and the service worker may ask at
 * once: whichever stores one first wins, and the other takes it. */
export async function deviceKey(): Promise<DeviceKey> {
  let pair = await get<CryptoKeyPair>(DEVICE);
  if (!pair) {
    const made = await newKeyPair();
    if (!(await put(DEVICE, made, true))) pair = await get<CryptoKeyPair>(DEVICE);
    pair ??= made;
  }
  return { pair, pub: await publicBytes(pair) };
}

/** A key from a setup link, waiting to be pinned: channels wait for it. */
let pinning: Promise<unknown> = Promise.resolve();

/** mobimux's key as this browser trusts it; undefined before the first connection. */
export async function pinned(): Promise<Bytes | undefined> {
  await pinning;
  return get<Bytes>(PIN);
}

/** Trusts `key` (base64url) from now on, in place of any earlier one. */
export function pin(key: string): Promise<unknown> {
  pinning = pinning.then(() => put(PIN, unb64url(key)));
  return pinning;
}

/** A setup link's key: pinned when this browser trusts none yet. Says whether it now trusts that
 * key ("trusted") or another ("differs"). Channels opened meanwhile wait for it. */
export function pinFromLink(key: string): Promise<"trusted" | "differs"> {
  const bytes = unb64url(key);
  const done = pinning.then(async () => {
    await put(PIN, bytes, true);
    const now = await get<Bytes>(PIN);
    return now && now.length === bytes.length && now.every((x, i) => x === bytes[i]) ? "trusted" : "differs";
  });
  pinning = done.catch(() => {});
  return done;
}

/** mobimux's key as it says it is now, from `GET /key`. */
export async function announcedKey(): Promise<Bytes> {
  const r = await fetch("/key", { cache: "no-store" });
  if (!r.ok) throw new Error(`mobimux's key: ${r.status}`);
  return unb64url((await r.text()).trim());
}

/** The key to seal channels to: the pinned one, or, the first time, the one mobimux announces,
 * pinned from then on (trust on first use; a setup link's key is pinned before this). */
export async function serverKey(): Promise<Bytes> {
  const known = await pinned();
  if (known) return known;
  const key = await announcedKey();
  await put(PIN, key, true);
  return (await get<Bytes>(PIN)) ?? key;
}
