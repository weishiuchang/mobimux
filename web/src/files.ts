// Files on the server, for the phone. Paths in agent replies, tool calls and sent prompts become
// links once the server says they are files. A tap opens one by its kind (read by the server from
// the file's content): images and text in mobimux itself, and everything else in the browser,
// which shows it or hands it to an app. A web page's Preview renders it on the server
// (`GET /render`, sealed, nothing kept). A long press offers opening in the browser, sharing to
// an app, downloading and copying the path.
//
// Adding a viewer for another kind is one more case in `openFile`; the server serves files the
// same way (`GET /file`, sandboxed, in parts when asked).

import { sealedFetch } from "./channel";
import { conn } from "./conn";
import { clearable, copyText, h, onLongPress, toast } from "./dom";
import { fileIcon } from "./icons";
import { renderMarkdown } from "./markdown";
import { pathCompletion } from "./pathcomplete";
import { menuSheet, openSheet } from "./sheet";
import type { FileInfo, ServerMsg } from "./types";
import { disposeZoomBoxes, showFullscreen } from "./zoom";
import { highlightText, setSyntaxEnabled, syntaxEnabled, syntaxLanguage } from "./syntax";

/** The most paths one `look` asks about (the server checks no more). */
const LOOK_MAX = 64;
/** How long new paths gather before the server is asked about them together. */
const GATHER_MS = 40;
/** Images larger than this show as a link, not a thumbnail, to spare the phone's data. */
const THUMB_MAX = 4 * 1024 * 1024;
/** How much of a text file the viewer shows. */
const TEXT_MAX = 1024 * 1024;
/** The largest file offered to another app through the share sheet (it is read into memory). */
const SHARE_MAX = 100 * 1024 * 1024;
/** Kinds shown as text that do not start with `text/`. */
const TEXT_KINDS = ["application/json", "application/xml", "application/javascript", "application/toml", "application/yaml", "application/x-yaml", "application/x-sh", "application/sql"];

/** Files the server found, by pane and path. Paths that were not files are asked about again next
 * time: an agent may write the file after naming it. */
const known = new Map<string, FileInfo>();
/** Callers waiting for the server's answer about a path. */
const waiting = new Map<string, ((f: FileInfo | null) => void)[]>();
/** Paths to ask about, by pane. */
const queued = new Map<string, Set<string>>();
let gatherTimer = 0;

const keyOf = (pane: string, path: string) => `${pane}\n${path}`;

conn.on((m: ServerMsg) => {
  if (m.t !== "found") return;
  for (const [path, info] of Object.entries(m.files)) {
    const key = keyOf(m.pane, path);
    if (info) known.set(key, info);
    for (const done of waiting.get(key) ?? []) done(info);
    waiting.delete(key);
  }
});

function sendQueued() {
  gatherTimer = 0;
  for (const [pane, paths] of queued) {
    const all = [...paths];
    for (let i = 0; i < all.length; i += LOOK_MAX) conn.send({ t: "look", pane, paths: all.slice(i, i + LOOK_MAX) });
  }
  queued.clear();
}

/** Whether `path`, as written in `pane`'s conversation, is a file, and of what kind. Asks the
 * server once per path; paths asked about together go in one message. */
export function look(pane: string, path: string): Promise<FileInfo | null> {
  const key = keyOf(pane, path);
  const info = known.get(key);
  if (info) return Promise.resolve(info);
  return new Promise((done) => {
    const list = waiting.get(key);
    if (list) {
      list.push(done);
      return;
    }
    waiting.set(key, [done]);
    let set = queued.get(pane);
    if (!set) queued.set(pane, (set = new Set()));
    set.add(path);
    if (!gatherTimer) gatherTimer = window.setTimeout(sendQueued, GATHER_MS);
  });
}

/** Where the server serves a file. */
export function fileUrl(pane: string, path: string, download = false): string {
  return `/file?pane=${encodeURIComponent(pane)}&path=${encodeURIComponent(path)}${download ? "&download=true" : ""}`;
}

/** Where the server renders a web page to a picture, at this screen's size. */
function renderUrl(pane: string, path: string): string {
  const size = `w=${Math.round(window.innerWidth)}&h=${Math.round(window.innerHeight)}`;
  return `/render?pane=${encodeURIComponent(pane)}&path=${encodeURIComponent(path)}&${size}`;
}

const nameOf = (path: string) => path.replace(/\/+$/, "").split("/").pop() || path;
const isImage = (f: FileInfo) => f.mime.startsWith("image/");
const isText = (f: FileInfo) => (f.mime.startsWith("text/") && !f.mime.startsWith("text/html")) || TEXT_KINDS.includes(f.mime.split(";")[0]);
const isHtml = (f: FileInfo) => f.mime.split(";")[0] === "text/html";

/** Characters that end a path in running text. */
const BREAKS = /[^\s`'"()<>[\]{},;|*]+/g;

/** The path a word of running text names, or null: something with a folder or an extension, not
 * a web address, without trailing punctuation or a `:line:column`. */
export function pathIn(word: string): string | null {
  if (word.includes("://") || word.length > 400) return null;
  const p = word.replace(/[.:!?]+$/, "").replace(/:\d+(?::\d+)?$/, "");
  if (!p || p.endsWith("/")) return null;
  if (!p.includes("/") && !/[^.]\.[A-Za-z][\w-]{0,9}$/.test(p)) return null;
  return p;
}

/** The distinct paths named in `text`, at most `LOOK_MAX`. */
function pathsIn(text: string): string[] {
  const found = new Set<string>();
  for (const m of text.matchAll(BREAKS)) {
    const p = pathIn(m[0]);
    if (p) found.add(p);
    if (found.size >= LOOK_MAX) break;
  }
  return [...found];
}

/** Opens a file as it is: images and text here, anything else in the browser. */
export function openFile(pane: string, path: string, info: FileInfo) {
  if (isImage(info)) viewImage(pane, path);
  else if (isText(info)) void viewText(pane, path, info);
  else openInBrowser(pane, path);
}

function openInBrowser(pane: string, path: string) {
  window.open(fileUrl(pane, path), "_blank", "noopener");
}

/** A web page as a picture, rendered when it is opened: no picture is kept on the server. */
let rendering: Promise<void> | null = null;
function viewRendered(pane: string, path: string, info: FileInfo) {
  if (rendering) {
    toast("A page is already being rendered", "info");
    return;
  }
  const run = (async () => {
    toast("Rendering the page…");
    try {
      const res = await sealedFetch(new Request(renderUrl(pane, path)));
      if (!res.ok) throw new Error(await res.text());
      const url = URL.createObjectURL(await res.blob());
      try {
        const img = new Image();
        img.className = "viewer-image";
        img.alt = nameOf(path);
        img.src = url;
        await img.decode();
        showFullscreen(img, { zoom: true, readableScale: 0, bar: viewerBar(pane, path, info) });
      } finally {
        URL.revokeObjectURL(url);
      }
    } catch (e) {
      toast(`Could not render it: ${(e as Error).message}`, "error");
    }
  })();
  rendering = run;
  void run.finally(() => {
    if (rendering === run) rendering = null;
  });
}

function download(pane: string, path: string) {
  const a = h("a", { href: fileUrl(pane, path, true), download: nameOf(path) });
  document.body.append(a);
  a.click();
  a.remove();
}

/** Hands the file to another app through the phone's share sheet. */
async function share(pane: string, path: string, info: FileInfo) {
  if (info.size > SHARE_MAX) {
    toast("Too large to share from here: download it instead", "error");
    return;
  }
  try {
    const res = await sealedFetch(new Request(fileUrl(pane, path)));
    if (!res.ok) throw new Error(await res.text());
    const file = new File([await res.blob()], nameOf(path), { type: info.mime.split(";")[0] });
    if (!navigator.canShare?.({ files: [file] })) {
      toast("This phone cannot share this kind of file: download it instead", "error");
      return;
    }
    await navigator.share({ files: [file], title: nameOf(path) });
  } catch (e) {
    if ((e as DOMException).name !== "AbortError") toast(`Could not share: ${(e as Error).message}`, "error");
  }
}

/** The actions for a file, for a long press or the viewer's menu. `syntax` is the text viewer's
 * color switch, shown only there. */
export function fileMenu(
  pane: string,
  path: string,
  info: FileInfo,
  opened = false,
  syntax?: { on: boolean; toggle: () => void },
) {
  menuSheet(nameOf(path), [
    ...(opened ? [] : [{ label: "Open", run: () => openFile(pane, path, info) }]),
    ...(opened && syntax
      ? [{ label: `Syntax colors: ${syntax.on ? "on" : "off"}`, run: syntax.toggle }]
      : []),
    ...(isHtml(info)
      ? [{ label: "Preview", run: () => viewRendered(pane, path, info) }]
      : isImage(info) || isText(info)
        ? [{ label: "Open in the browser", run: () => openInBrowser(pane, path) }]
        : []),
    ...("canShare" in navigator ? [{ label: "Share to an app…", run: () => void share(pane, path, info) }] : []),
    { label: "Download", run: () => download(pane, path) },
    { label: "Copy path", run: () => void copyText(path, "Path copied") },
  ]);
}

/** The viewer's top bar: the file's name and its menu. */
function viewerBar(
  pane: string,
  path: string,
  info: FileInfo,
  note = "",
  syntax?: { on: boolean; toggle: () => void },
): HTMLElement {
  return h(
    "div",
    null,
    h("span", { class: "viewer-name" }, nameOf(path), note ? h("span", { class: "viewer-note" }, note) : null),
    h(
      "button",
      {
        class: "viewer-menu",
        "aria-label": "File actions",
        onclick: () => fileMenu(pane, path, info, true, syntax),
      },
      "⋯",
    ),
  );
}

function viewImage(pane: string, path: string) {
  const img = h("img", { class: "viewer-image", src: fileUrl(pane, path), alt: nameOf(path) });
  img
    .decode()
    .then(() => look(pane, path))
    .then((info) => {
      if (!info) return;
      showFullscreen(img, { zoom: true, readableScale: 0, bar: viewerBar(pane, path, info) });
    })
    .catch(() => toast("Could not show that image: try Open in the browser", "error"));
}

async function viewText(pane: string, path: string, info: FileInfo) {
  const part = info.size > TEXT_MAX;
  let text: string;
  try {
    const res = await sealedFetch(new Request(fileUrl(pane, path), part ? { headers: { Range: `bytes=0-${TEXT_MAX - 1}` } } : {}));
    if (!res.ok) throw new Error(await res.text());
    text = await res.text();
  } catch (e) {
    toast(`Could not open it: ${(e as Error).message}`, "error");
    return;
  }
  const markdown = info.mime.startsWith("text/markdown");
  const language = markdown ? null : syntaxLanguage(path);
  let on = language !== null && syntaxEnabled(path, info.size);
  const note = part ? `the first ${mb(TEXT_MAX)} of ${mb(info.size)}` : "";
  const page = h("div", { class: "viewer-page" });
  let bar: HTMLElement | null = null;
  const draw = () => {
    const body = markdown
      ? renderMarkdown(text, () => null)
      : (on ? highlightText(text, path) : null) ?? h("pre", { class: "viewer-text" }, text);
    disposeZoomBoxes(page);
    page.replaceChildren(body);
    const next = viewerBar(pane, path, info, note, language ? { on, toggle } : undefined);
    if (bar) {
      next.classList.add("fullscreen-bar");
      bar.replaceWith(next);
    }
    bar = next;
  };
  const toggle = () => {
    on = !on;
    setSyntaxEnabled(path, on, info.size);
    draw();
  };
  draw();
  showFullscreen(page, { zoom: false, bar: bar!, onClose: () => disposeZoomBoxes(page) });
}

const mb = (n: number) => (n >= 1024 * 1024 ? `${(n / 1024 / 1024).toFixed(n < 10 * 1024 * 1024 ? 1 : 0)} MB` : `${Math.ceil(n / 1024)} KB`);

/** A link to a file: a tap opens it, a long press offers the rest. Its own long press only, not
 * that of the message around it. */
function fileLink(el: HTMLElement, pane: string, path: string, info: FileInfo): HTMLElement {
  el.addEventListener("click", (e) => {
    e.preventDefault();
    openFile(pane, path, info);
  });
  el.addEventListener("pointerdown", (e) => e.stopPropagation());
  onLongPress(el, () => fileMenu(pane, path, info));
  return el;
}

/** A chip for a file (a sent attachment, or a path in a tool call). */
export function fileChip(pane: string, path: string, info: FileInfo, name = nameOf(path)): HTMLElement {
  return fileLink(h("a", { class: "file-chip", href: fileUrl(pane, path), title: path }, fileIcon(), name), pane, path, info);
}

/** A chip for a file whose kind is asked for only when it is tapped (a sent attachment). */
export function sentFileChip(pane: string, path: string, name: string): HTMLElement {
  const chip = h("a", { class: "file-chip", href: fileUrl(pane, path), title: path }, fileIcon(), name);
  const withInfo = (then: (info: FileInfo) => void) =>
    look(pane, path).then((info) => (info ? then(info) : toast("That file is no longer on the server", "error")));
  chip.addEventListener("click", (e) => {
    e.preventDefault();
    void withInfo((info) => openFile(pane, path, info));
  });
  chip.addEventListener("pointerdown", (e) => e.stopPropagation());
  onLongPress(chip, () => void withInfo((info) => fileMenu(pane, path, info)));
  return chip;
}

/** A small picture of an image file, which opens it. */
function thumb(pane: string, path: string, info: FileInfo): HTMLElement {
  return fileLink(
    h("a", { class: "file-thumb", href: fileUrl(pane, path), title: path }, h("img", { src: fileUrl(pane, path), alt: nameOf(path), loading: "lazy", decoding: "async" })),
    pane,
    path,
    info,
  );
}

const seen = new WeakMap<Element, () => void>();
const seer = new IntersectionObserver(
  (entries) => {
    for (const e of entries) {
      if (!e.isIntersecting) continue;
      seer.unobserve(e.target);
      seen.get(e.target)?.();
      seen.delete(e.target);
    }
  },
  { rootMargin: "300px 0px" },
);

/** Runs `fn` once `el` first comes near the screen, so a long history asks about the files in
 * the part the user reads. */
export function whenSeen(el: HTMLElement, fn: () => void) {
  seen.set(el, fn);
  seer.observe(el);
}

/** Text nodes of `root` that may hold links: not in code blocks (they zoom and pan), links, or math. */
function linkableTexts(root: HTMLElement): Text[] {
  const out: Text[] = [];
  const walk = document.createTreeWalker(root, NodeFilter.SHOW_TEXT, {
    acceptNode: (n) => (n.parentElement?.closest("pre, a, .zoom-box, math, .math-pending") ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT),
  });
  for (let n = walk.nextNode(); n; n = walk.nextNode()) out.push(n as Text);
  return out;
}

/** Text of `root` outside math so expressions like `a/b` are not queried as file paths. */
function nonMathText(root: HTMLElement): string {
  if (!root.querySelector("math, .math-pending")) return root.textContent ?? "";
  let out = "";
  const walk = document.createTreeWalker(root, NodeFilter.SHOW_TEXT, {
    acceptNode: (n) => (n.parentElement?.closest("math, .math-pending") ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT),
  });
  for (let n = walk.nextNode(); n; n = walk.nextNode()) out += ` ${(n as Text).data}`;
  return out;
}

/** Turns the paths in `node` that are files into links; returns the paths linked. */
function linkText(node: Text, pane: string, files: Map<string, FileInfo>): Set<string> {
  const linked = new Set<string>();
  const text = node.data;
  const parts: (string | HTMLElement)[] = [];
  let last = 0;
  for (const m of text.matchAll(BREAKS)) {
    const path = pathIn(m[0]);
    const info = path ? files.get(path) : undefined;
    if (!path || !info) continue;
    const at = m.index;
    parts.push(text.slice(last, at), fileLink(h("a", { class: "file-link", href: fileUrl(pane, path) }, path), pane, path, info));
    last = at + path.length;
    linked.add(path);
  }
  if (!parts.length) return linked;
  parts.push(text.slice(last));
  node.replaceWith(...parts.filter((p) => p !== ""));
  return linked;
}

/** Makes the files a rendered message names into links, and adds `after` (placed below the
 * message by the caller) a thumbnail for each image and a chip for each file named only in a code
 * block. Images in the message's Markdown (`![](path)`) load from the server. */
export async function linkFiles(root: HTMLElement, after: HTMLElement, pane: string) {
  const images = [...root.querySelectorAll<HTMLImageElement>("img[data-path]")];
  const paths = new Set(pathsIn(nonMathText(root)));
  for (const img of images) paths.add(img.dataset.path!);
  if (!paths.size) return;
  const answers = await Promise.all([...paths].map(async (p) => [p, await look(pane, p)] as const));
  const files = new Map(answers.filter((a): a is readonly [string, FileInfo] => a[1] !== null));
  /** Images the Markdown already shows: linked where the text names them, but no thumbnail. */
  const shown = new Set<string>();
  for (const img of images) {
    const path = img.dataset.path!;
    const info = files.get(path);
    if (info && isImage(info)) {
      const link = fileLink(h("a", { class: "md-image", href: fileUrl(pane, path) }), pane, path, info);
      img.replaceWith(link);
      img.src = fileUrl(pane, path);
      link.append(img);
      shown.add(path);
    } else {
      img.replaceWith(img.alt || path);
    }
  }
  if (!files.size) return;
  const linked = new Set<string>();
  for (const node of linkableTexts(root)) for (const p of linkText(node, pane, files)) linked.add(p);
  const thumbs: HTMLElement[] = [];
  const chips: HTMLElement[] = [];
  for (const [path, info] of files) {
    if (shown.has(path)) continue;
    if (isImage(info) && info.size <= THUMB_MAX) thumbs.push(thumb(pane, path, info));
    else if (!linked.has(path)) chips.push(fileChip(pane, path, info));
  }
  if (thumbs.length) after.append(h("div", { class: "file-thumbs" }, ...thumbs));
  if (chips.length) after.append(h("div", { class: "sent-files" }, ...chips));
}

/** Chips for the files named in a tool call's summary and input. */
export async function toolFiles(text: string, pane: string): Promise<HTMLElement | null> {
  const paths = pathsIn(text);
  const answers = await Promise.all(paths.map(async (p) => [p, await look(pane, p)] as const));
  const chips = answers.flatMap(([p, info]) => (info ? [fileChip(pane, p, info)] : []));
  return chips.length ? h("div", { class: "sent-files tool-files" }, ...chips) : null;
}

/** View file: asks for a path (with completion from the pane's folder) and opens that file. */
export function askFile(pane: string) {
  const input = h("input", { type: "text", autocapitalize: "off", autocorrect: "off", spellcheck: "false", autofocus: true, placeholder: "src/main.rs or ~/notes.md" });
  const completion = pathCompletion(input, { pane }, () => {});
  const choose = async (preview: boolean) => {
    const path = input.value.trim();
    if (!path) return;
    const info = await look(pane, path);
    if (!info) {
      toast("No such file (a folder cannot be opened)", "error");
      return;
    }
    if (preview && !isHtml(info)) {
      toast("Preview is for web pages", "error");
      return;
    }
    completion.stop();
    await close();
    if (preview) viewRendered(pane, path, info);
    else openFile(pane, path, info);
  };
  const close = openSheet(
    h(
      "form",
      {
        class: "sheet-form",
        onsubmit: (e: Event) => {
          e.preventDefault();
          void choose(false);
        },
      },
      h("h2", null, "View a file"),
      completion.box,
      h("label", null, "Path, from the agent's folder", clearable(input)),
      h(
        "div",
        { class: "sheet-actions" },
        h("button", { type: "button", onclick: () => (completion.stop(), close()) }, "Cancel"),
        h("button", { type: "submit", class: "primary" }, "Open"),
        h("button", { type: "button", onclick: () => void choose(true) }, "Preview"),
      ),
    ),
  );
}
