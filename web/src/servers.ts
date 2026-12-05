// The mobimux servers the user switches between. The list lives only on the phone: in this
// site's local storage, and in the address's fragment (never sent to a server) when switching,
// since each server is a separate site with its own storage.

const KEY = "mobimux.servers";
/** The fragment that hands the list to the next server: `#/servers=<encoded JSON>`. */
const HANDOFF = "#/servers=";

export interface ServerEntry {
  /** The server's address: an http(s) origin with a trailing slash. */
  url: string;
  /** Its host name, as it reports it. */
  name: string;
}

/** The address of this server. */
export const here = (): string => `${location.origin}/`;

/** `text` as a server address, or null if it is not an http(s) address. */
export function serverUrl(text: string): string | null {
  const t = text.trim();
  try {
    const u = new URL(/^https?:\/\//i.test(t) ? t : `https://${t}`);
    return u.protocol === "http:" || u.protocol === "https:" ? `${u.origin}/` : null;
  } catch {
    return null;
  }
}

/** The valid entries of a list read from storage or a handoff. */
function clean(raw: unknown): ServerEntry[] {
  if (!Array.isArray(raw)) return [];
  return raw.flatMap((s) => {
    const url = typeof s?.url === "string" ? serverUrl(s.url) : null;
    return url ? [{ url, name: typeof s.name === "string" ? s.name.slice(0, 100) : "" }] : [];
  });
}

function read(): ServerEntry[] {
  try {
    return clean(JSON.parse(localStorage.getItem(KEY) ?? "[]"));
  } catch {
    return [];
  }
}

function write(list: ServerEntry[]) {
  localStorage.setItem(KEY, JSON.stringify(list));
}

/** Adds servers not yet known, and names known ones that had no name. */
function merge(list: ServerEntry[], more: ServerEntry[]): ServerEntry[] {
  const out = list.slice();
  for (const s of more) {
    const known = out.find((k) => k.url === s.url);
    if (!known) out.push(s);
    else if (!known.name) known.name = s.name;
  }
  return out;
}

/** The known servers, this one included. */
export function servers(): ServerEntry[] {
  return merge(read(), [{ url: here(), name: "" }]);
}

/** Records this server's host name. */
export function nameHere(name: string) {
  const list = servers();
  const me = list.find((s) => s.url === here());
  if (me && me.name !== name) {
    me.name = name;
    write(list);
  }
}

export function addServer(url: string) {
  write(merge(servers(), [{ url, name: "" }]));
}

export function removeServer(url: string) {
  write(servers().filter((s) => s.url !== url || url === here()));
}

/** Opens another server, handing it the list. */
export function switchTo(url: string) {
  const list = JSON.stringify(servers());
  location.assign(`${url}${HANDOFF}${encodeURIComponent(list)}`);
}

/** Takes a list handed over in the address, if there is one, and removes it from the address.
 * Call before routing. */
export function takeHandoff() {
  if (!location.hash.startsWith(HANDOFF)) return;
  try {
    write(merge(read(), clean(JSON.parse(decodeURIComponent(location.hash.slice(HANDOFF.length))))));
  } catch {
    // A broken handoff is ignored.
  }
  history.replaceState(null, "", "#/");
}
