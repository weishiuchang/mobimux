// Settings → Jarvis → History: what Jarvis heard and did, and the sound saved when it went wrong.
import { conn } from "./conn";
import { h } from "./dom";
import { noteText } from "./jarvisnotes";
import { openSheet } from "./sheet";
import type { JarvisClip, JarvisNote } from "./types";

const time = (at: number) =>
  new Date(at).toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit", second: "2-digit" });
const day = (at: number) => new Date(at).toLocaleDateString(undefined, { weekday: "short", day: "numeric", month: "short" });

export function openJarvisHistory() {
  const clips = h("div", { class: "jv-history-clips" });
  const notes = h("ol", { class: "jv-history" }, h("li", { class: "hint" }, "Loading…"));
  const clear = h(
    "button",
    { type: "button", hidden: true, onclick: () => conn.send({ t: "jarvis_history_clear" }) },
    "Clear history",
  );

  const clipRow = (c: JarvisClip) =>
    h(
      "div",
      { class: "jv-inline-row" },
      h("span", null, `${day(c.id)}, ${time(c.id)} · ${Math.round(c.secs)} s`),
      h(
        "button",
        { type: "button", onclick: () => conn.send({ t: "jarvis_clip_delete", id: c.id }) },
        "Delete",
      ),
    );

  const draw = (m: { notes: JarvisNote[]; clips: JarvisClip[] }) => {
    clips.replaceChildren(
      ...(m.clips.length
        ? [h("h3", null, "Saved recordings"), h("p", { class: "hint" }, "Each is deleted after a week."), ...m.clips.map(clipRow)]
        : []),
    );
    notes.replaceChildren(
      ...(m.notes.length
        ? [...m.notes].reverse().map((n) => h("li", { class: n.kind === "went_wrong" ? "is-wrong" : "" }, h("time", null, time(n.at)), h("span", null, noteText(n))))
        : [h("li", { class: "hint" }, "Nothing yet. Talk to Jarvis, then look here.")]),
    );
    clear.hidden = !m.notes.length;
  };

  const off = conn.on((m) => {
    if (m.t === "jarvis.history") draw(m);
    else if (m.t === "jarvis.clip_saved") conn.send({ t: "jarvis_history" });
  });
  conn.send({ t: "jarvis_history" });
  void openSheet(
    h("h2", null, "Jarvis history"),
    clips,
    h("h3", null, "The last day, newest first"),
    notes,
    h("div", { class: "sheet-actions" }, clear),
  ).done.then(off);
}
