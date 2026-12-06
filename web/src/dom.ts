// Small DOM helpers. Text is always set as text, never parsed as HTML.

type Child = Node | string | null | undefined | false;
type Attrs = Record<string, string | boolean | number | ((e: Event) => void) | undefined>;

/** A labelled on/off switch, the whole row tappable. */
export function switchRow(label: string, hint: string, on: boolean, disabled: boolean, change: (on: boolean) => void): HTMLElement {
  return h(
    "label",
    { class: `switch-row${disabled ? " off" : ""}` },
    h("span", { class: "switch-text" }, h("div", null, label), hint ? h("div", { class: "hint" }, hint) : null),
    h("input", {
      type: "checkbox",
      role: "switch",
      class: "switch",
      checked: on,
      disabled,
      onchange: (e: Event) => change((e.target as HTMLInputElement).checked),
    }),
  );
}

export function h<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  attrs?: Attrs | null,
  ...children: Child[]
): HTMLElementTagNameMap[K] {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs ?? {})) {
    if (v === undefined || v === false) continue;
    if (typeof v === "function") el.addEventListener(k.replace(/^on/, ""), v);
    else if (v === true) el.setAttribute(k, "");
    else el.setAttribute(k, String(v));
  }
  for (const c of children) {
    if (c === null || c === undefined || c === false) continue;
    el.append(typeof c === "string" ? document.createTextNode(c) : c);
  }
  return el;
}

export function toast(text: string, kind: "info" | "error" = "info") {
  const box = document.getElementById("toasts");
  if (!box || !text) return;
  const t = h("div", { class: `toast ${kind}` }, text);
  box.append(t);
  setTimeout(() => t.remove(), kind === "error" ? 6000 : 3000);
}

/** A message with buttons (such as Undo), up for 8 s so there is time to tap one. A tap runs its
 * action and takes the message away. */
export function actionToast(text: string, actions: { label: string; run: () => void }[]) {
  const box = document.getElementById("toasts");
  if (!box) return;
  const t: HTMLElement = h(
    "div",
    { class: "toast with-actions", role: "status" },
    h("span", { class: "toast-text" }, text),
    ...actions.map((a) =>
      h(
        "button",
        {
          type: "button",
          class: "toast-act",
          onclick: () => {
            t.remove();
            a.run();
          },
        },
        a.label,
      ),
    ),
  );
  box.append(t);
  setTimeout(() => t.remove(), 8000);
}

/** A length of time in seconds, to the minute past an hour: "4m 12s", "3h 5m", "2d 4h". */
export function duration(s: number): string {
  const d = Math.floor(s / 86400);
  const hrs = Math.floor((s % 86400) / 3600);
  const m = Math.floor((s % 3600) / 60);
  if (d) return `${d}d ${hrs}h`;
  if (hrs) return `${hrs}h ${m}m`;
  if (!m) return `${Math.floor(s % 60)}s`;
  return `${m}m ${Math.floor(s % 60)}s`;
}

/** Shortens a path: the home folder becomes `~`, and the middle gives way past `max`. */
export function shortPath(path: string, home: string, max = 40): string {
  let p = home && (path === home || path.startsWith(home + "/")) ? "~" + path.slice(home.length) : path;
  if (p.length > max) {
    const keep = Math.floor((max - 1) / 2);
    p = p.slice(0, keep) + "…" + p.slice(p.length - keep);
  }
  return p;
}

/** Calls `fn` after the user holds a finger or the mouse on `el` for half a second without
 * moving it. */
export function onLongPress(el: HTMLElement, fn: () => void) {
  let timer = 0;
  let fired = false;
  let start = { x: 0, y: 0 };
  const cancel = () => clearTimeout(timer);
  el.addEventListener("pointerdown", (e) => {
    fired = false;
    start = { x: e.clientX, y: e.clientY };
    timer = window.setTimeout(() => {
      fired = true;
      navigator.vibrate?.(15);
      fn();
    }, 500);
  });
  el.addEventListener("pointermove", (e) => {
    if (Math.hypot(e.clientX - start.x, e.clientY - start.y) > 10) cancel();
  });
  el.addEventListener("pointerup", cancel);
  el.addEventListener("pointercancel", cancel);
  el.addEventListener("pointerleave", cancel);
  // The browser's own long-press menu (for links) would cover ours.
  el.addEventListener("contextmenu", (e) => e.preventDefault());
  // A long press is not also a tap.
  el.addEventListener("click", (e) => {
    if (fired) {
      e.preventDefault();
      e.stopPropagation();
    }
  }, true);
}

/** Copies text to the clipboard and says so. */
export async function copyText(text: string, what = "Copied") {
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    const area = h("textarea", { readonly: true, style: "position:fixed;opacity:0" });
    area.value = text;
    document.body.append(area);
    area.select();
    const ok = document.execCommand("copy");
    area.remove();
    if (!ok) {
      toast("Could not copy", "error");
      return;
    }
  }
  toast(what);
}

/** Opens the phone's share sheet for `text`, as a file when it is long; copies it where sharing
 * is not available. */
export async function shareText(title: string, text: string, fileName: string) {
  const file = new File([text], fileName, { type: "text/markdown" });
  const data: ShareData =
    text.length > 4000 && navigator.canShare?.({ files: [file] }) ? { title, files: [file] } : { title, text };
  if (navigator.share) {
    try {
      await navigator.share(data);
      return;
    } catch (e) {
      if ((e as DOMException).name === "AbortError") return;
    }
  }
  await copyText(text, "Copied to the clipboard");
}
