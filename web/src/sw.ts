// The service worker. Caches the app's own files so it opens instantly, also while mobimux is away,
// and installs as an app. Conversation data is never cached: it only travels over the secure
// channel. Seals the page's requests for files (images, video in parts, a file opened in its own
// tab) into channels of their own (channel.ts), so they reach mobimux as from this device whatever
// carries them. Also shows notifications pushed by the server, answers them, and takes what other
// apps share with mobimux (the manifest's share target). Built on its own into /sw.js.

import { sealedFetch } from "./channel";

declare const self: ServiceWorkerGlobalScope;

const CACHE = "mobimux-shell-v5";
/** Where what was shared waits for the share page (share.ts says the same). */
const SHARE_CACHE = "mobimux-share";
const JARVIS_RELEASE_TAG = "mobimux-jarvis-release";

self.addEventListener("install", () => self.skipWaiting());
self.addEventListener("activate", (e) => {
  e.waitUntil(
    caches.keys()
      .then((keys) => Promise.all(keys.filter((k) => k !== CACHE && k !== SHARE_CACHE).map((k) => caches.delete(k))))
      .then(() => self.registration.getNotifications({ tag: JARVIS_RELEASE_TAG }).then((list) => list.forEach((n) => n.close())).catch(() => {}))
      .then(() => self.clients.claim()),
  );
});

/** What only a device that is in may ask for: sealed. Not `/render`, which starts a browser: only
 * the page's own code asks for that, never an image or a style in something it shows. */
const SEALED = ["/file", "/upload", "/answer"];

self.addEventListener("fetch", (e) => {
  const url = new URL(e.request.url);
  if (url.origin !== location.origin) return;
  if (e.request.method === "POST" && url.pathname === "/share") {
    e.respondWith(takeShare(e.request));
    return;
  }
  if (SEALED.includes(url.pathname)) {
    e.respondWith(sealedFetch(e.request).catch((err: Error) => new Response(err.message, { status: 502 })));
    return;
  }
  // A sign-in's way back carries its code: never kept in the cache.
  if (e.request.method !== "GET" || url.pathname === "/ws" || url.pathname === "/key" || url.pathname === "/oauth/callback") return;
  // Built assets never change under the same name: cache first. Everything else: network first,
  // so a new version is picked up, with the cache for when the server is unreachable.
  if (url.pathname.startsWith("/assets/")) {
    e.respondWith(
      caches.match(e.request).then((hit) => hit || fetch(e.request).then((res) => store(e.request, res))),
    );
  } else {
    // The relay answers for mobimux while it is away, with a page saying so: the app from the cache
    // is better.
    const res = fetch(e.request).then(async (res) => (res.ok ? store(e.request, res) : ((await caches.match(e.request)) ?? res)));
    // Copied before the page reads the body.
    if (e.request.mode === "navigate") e.waitUntil(res.then((r) => r.clone()).then(prune).catch(() => {}));
    e.respondWith(res.catch(async () => (await caches.match(e.request)) ?? Response.error()));
  }
});

// Another app shared text, a link or files: keep them for the share page, replacing what an
// earlier share left, and open it.
async function takeShare(req: Request): Promise<Response> {
  const form = await req.formData();
  const text: string[] = [];
  for (const key of ["title", "text", "url"]) {
    const v = form.get(key);
    // A link often comes as both text and url, and its page's title is the shared text.
    if (typeof v === "string" && v.trim() && !text.some((t) => t.includes(v.trim()))) text.push(v.trim());
  }
  const files = form.getAll("files").filter((f): f is File => f instanceof File && f.size > 0);
  await caches.delete(SHARE_CACHE);
  const cache = await caches.open(SHARE_CACHE);
  const meta = files.map((f, i) => ({ key: `/shared/${i}`, name: f.name || `shared-${i + 1}`, type: f.type }));
  await Promise.all(files.map((f, i) => cache.put(meta[i].key, new Response(f))));
  await cache.put("/shared/meta", new Response(JSON.stringify({ text: text.join("\n"), files: meta })));
  return Response.redirect("/#/share", 303);
}

// Each build's assets have new names, so the old ones would pile up on the phone with every
// update. After a page loads from the server, keep only what it and its scripts name.
async function prune(page: Response) {
  if (!page.ok) return;
  const named = (text: string) => [
    ...(text.match(/assets\/[\w.-]+/g) || []).map((p) => `/${p}`),
    // Vite emits dynamic chunk imports inside `/assets/*.js` as relative `./name-hash.js`.
    ...(text.match(/\.\/[\w-]+\.(?:js|css)/g) || []).map((p) => `/assets/${p.slice(2)}`),
  ];
  const keep = new Set(named(await page.text()));
  for (const path of [...keep].filter((p) => p.endsWith(".js"))) {
    const script = (await caches.match(path)) || (await fetch(path));
    if (script.ok) named(await script.text()).forEach((p) => keep.add(p));
  }
  const cache = await caches.open(CACHE);
  for (const req of await cache.keys()) {
    const path = new URL(req.url).pathname;
    if (path.startsWith("/assets/") && !keep.has(path)) await cache.delete(req);
  }
}

function store(req: Request, res: Response): Response {
  if (res.ok) {
    const copy = res.clone();
    caches.open(CACHE).then((c) => c.put(req, copy));
  }
  return res;
}

// ---- notifications: an agent's message, shown like a text message from its session ----

self.addEventListener("push", (e) => {
  let m: Pushed = {};
  try {
    m = e.data ? (e.data.json() as Pushed) : {};
  } catch {
    m = {};
  }
  e.waitUntil(showMessage(m));
});

/** A pushed message, as the server sends it; checked field by field, as anything may be there. */
interface Pushed {
  title?: unknown;
  body?: unknown;
  pane?: unknown;
  /** The agent's plugin id, or `shell` for a terminal bell: where a tap goes. */
  agent?: unknown;
  sig?: unknown;
  at?: unknown;
  answers?: unknown;
  /** Where a tap goes when it is not the pane's chat (a follow-up run). */
  url?: unknown;
}

async function showMessage(m: Pushed) {
  const title = typeof m.title === "string" && m.title ? m.title : "mobimux";
  const pane = typeof m.pane === "string" ? m.pane : "";
  const agent = typeof m.agent === "string" ? m.agent : "";
  // Someone with that session's chat or terminal on screen sees the message already.
  if (pane && (await onScreen(pane))) return;
  // A prompt's first and last options as buttons, answered without opening mobimux.
  const answers = (Array.isArray(m.answers) && pane && typeof m.sig === "string" ? m.answers : []).filter(
    (a): a is { n: number; title: string } => Number.isInteger(a?.n) && typeof a?.title === "string",
  );
  await self.registration.showNotification(title, {
    body: typeof m.body === "string" ? m.body : "",
    actions: answers.slice(0, 2).map((a) => ({ action: `answer:${a.n}`, title: a.title })),
    icon: (await avatar(title)) || "/mobimux-192.png",
    badge: "/badge-96.png",
    // One notification per session, replaced by its next message, which still alerts.
    tag: pane || "mobimux",
    renotify: true,
    timestamp: typeof m.at === "number" ? m.at : Date.now(),
    data: {
      url:
        typeof m.url === "string" && m.url
          ? m.url
          : pane
            ? agent === "shell"
              ? `/#/term/${pane}`
              : `/#/chat/${pane}`
            : "/",
      pane,
      sig: typeof m.sig === "string" ? m.sig : "",
    },
  } as NotificationOptions);
  await syncBadge();
}

/** Puts the number of mobimux notifications on screen on the installed app's icon, where the
 * system shows such numbers (not Android, whose launcher shows a dot of its own). */
async function syncBadge() {
  if (!("setAppBadge" in self.navigator)) return;
  try {
    const n = (await self.registration.getNotifications()).filter((item) => item.tag !== JARVIS_RELEASE_TAG).length;
    await (n ? self.navigator.setAppBadge(n) : self.navigator.clearAppBadge());
  } catch {
    // A badge is a nicety: one that cannot be set is left as it was.
  }
}

// Swiping a notification away takes it off the badge.
self.addEventListener("notificationclose", (e) => e.waitUntil(syncBadge()));

/** Whether a visible mobimux window shows the pane's chat (or one of its subagents') or its
 * terminal. */
async function onScreen(pane: string): Promise<boolean> {
  const wins = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
  const shown = await Promise.all(wins.filter((c) => c.visibilityState === "visible").map(route));
  return shown.some((h) => h === `#/chat/${pane}` || h.startsWith(`#/chat/${pane}/`) || h === `#/term/${pane}`);
}

/** What a window shows, by its route. Asked of the page: a client's url stays the one the page
 * loaded with, whatever it moved to since. A page that does not answer in time is taken at that
 * url. */
function route(client: WindowClient): Promise<string> {
  return new Promise((resolve) => {
    const ch = new MessageChannel();
    const late = setTimeout(() => resolve(new URL(client.url).hash), 500);
    ch.port1.onmessage = (e) => {
      clearTimeout(late);
      resolve(typeof e.data === "string" ? e.data : "");
    };
    client.postMessage({ t: "route" }, [ch.port2]);
  });
}

/** A round picture with the name's first letter, like a contact without a photo. */
async function avatar(name: string): Promise<string | null> {
  if (typeof OffscreenCanvas === "undefined") return null;
  try {
    const size = 192;
    const canvas = new OffscreenCanvas(size, size);
    const g = canvas.getContext("2d");
    if (!g) return null;
    let hash = 0;
    for (const ch of name) hash = (hash * 31 + (ch.codePointAt(0) ?? 0)) >>> 0;
    g.fillStyle = `hsl(${hash % 360} 55% 42%)`;
    g.beginPath();
    g.arc(size / 2, size / 2, size / 2, 0, Math.PI * 2);
    g.fill();
    g.fillStyle = "#fff";
    g.font = "600 96px sans-serif";
    g.textAlign = "center";
    g.textBaseline = "middle";
    g.fillText([...name.trim()][0]?.toUpperCase() ?? "?", size / 2, size / 2 + 6);
    const bytes = new Uint8Array(await (await canvas.convertToBlob({ type: "image/png" })).arrayBuffer());
    let bin = "";
    for (let i = 0; i < bytes.length; i += 0x8000) bin += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
    return `data:image/png;base64,${btoa(bin)}`;
  } catch {
    return null;
  }
}

// Tapping a message opens its chat: in an open mobimux window if there is one. A button answers
// the prompt instead; if that cannot be done (mobimux is locked, or the prompt is gone), the chat
// opens so it can be seen to.
self.addEventListener("notificationclick", (e) => {
  e.notification.close();
  if (e.notification.tag === JARVIS_RELEASE_TAG) return;
  const data = (e.notification.data || {}) as { url?: string; pane?: string; sig?: string };
  const url = new URL(data.url || "/", self.location.origin).href;
  const n = e.action.startsWith("answer:") ? Number(e.action.slice(7)) : NaN;
  e.waitUntil(
    (async () => {
      await syncBadge();
      if (Number.isInteger(n) && (await answer(data.pane ?? "", n, data.sig ?? ""))) return;
      await openChat(url);
    })(),
  );
});

/** Answers a prompt from a notification's button, sealed as from this device; whether it was
 * sent. */
async function answer(pane: string, n: number, sig: string): Promise<boolean> {
  try {
    const r = await sealedFetch(
      new Request(new URL("/answer", self.location.origin), {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ pane, n, sig }),
      }),
    );
    return r.ok;
  } catch {
    return false;
  }
}

async function openChat(url: string) {
  const wins = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
  const win = wins.find((c) => new URL(c.url).origin === self.location.origin);
  if (win) {
    await win.focus();
    win.postMessage({ t: "open", url });
  } else {
    await self.clients.openWindow(url);
  }
}
