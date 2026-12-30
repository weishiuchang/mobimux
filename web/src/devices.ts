// The connected devices page, from the drawer: every device connected now, and the last ten that
// were, each with its address, browser, how long it stayed, and the passkey it unlocked with,
// which can be removed from here when it may have leaked.

import { conn } from "./conn";
import { duration, h } from "./dom";
import { sendConfirmed } from "./passkey";
import { confirmSheet } from "./sheet";
import type { DeviceConn, ServerMsg } from "./types";

const REFRESH_MS = 3000;

/** "Chrome 131 on Android" from a user agent, or null when it names nothing known. */
function browserOf(ua: string): string | null {
  const version = (re: RegExp) => re.exec(ua)?.[1]?.split(".")[0];
  const browser =
    ua.includes("Edg/") ? `Edge ${version(/Edg\/([\d.]+)/)}`
    : ua.includes("OPR/") ? `Opera ${version(/OPR\/([\d.]+)/)}`
    : ua.includes("SamsungBrowser/") ? `Samsung Internet ${version(/SamsungBrowser\/([\d.]+)/)}`
    : ua.includes("Firefox/") ? `Firefox ${version(/Firefox\/([\d.]+)/)}`
    : ua.includes("CriOS/") ? `Chrome ${version(/CriOS\/([\d.]+)/)}`
    : ua.includes("Chrome/") ? `Chrome ${version(/Chrome\/([\d.]+)/)}`
    : ua.includes("Safari/") && ua.includes("Version/") ? `Safari ${version(/Version\/([\d.]+)/)}`
    : null;
  const os =
    /Android/.test(ua) ? "Android"
    : /iPhone|iPad|iPod/.test(ua) ? "iOS"
    : /CrOS/.test(ua) ? "ChromeOS"
    : /Windows/.test(ua) ? "Windows"
    : /Mac OS X|Macintosh/.test(ua) ? "macOS"
    : /Linux/.test(ua) ? "Linux"
    : null;
  if (!browser && !os) return null;
  return [browser, os].filter(Boolean).join(" on ");
}

/** A passkey's id as people compare it: its first 8 characters, as the server's log has it. */
export const shortKey = (id: string) => id.slice(0, 8);

/** A time of day, with the date when it is not today: "14:03", "3 Dec 14:03". */
function when(secs: number): string {
  const d = new Date(secs * 1000);
  const time = d.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });
  return d.toDateString() === new Date().toDateString() ? time : `${d.toLocaleDateString(undefined, { day: "numeric", month: "short" })} ${time}`;
}

export function devicesView(root: HTMLElement): () => void {
  const header = h(
    "header",
    null,
    h("button", { class: "icon back", title: "Back", onclick: () => (location.hash = "#/") }, "‹"),
    h("div", { class: "titles" }, h("div", { class: "title" }, "Connected devices")),
  );
  const nowCard = h("section", { class: "card" }, h("p", { class: "hint" }, "Asking the server…"));
  const pastCard = h("section", { class: "card" });
  root.append(header, h("div", { class: "page" }, nowCard, pastCard));
  let last: Extract<ServerMsg, { t: "devices" }> | null = null;

  function row(c: DeviceConn, open: boolean) {
    // The server's clock: the phone's may be off.
    const end = c.until ?? Math.floor(conn.serverNow());
    const span = duration(Math.max(0, end - c.since));
    const browser = browserOf(c.user_agent);
    return h(
      "div",
      { class: "device-row" },
      h(
        "div",
        { class: "device-head" },
        h("span", { class: "device-name" }, c.device ?? "Unnamed device"),
        last && open && c.id === last.this ? h("span", { class: "state unread" }, "this device") : null,
        h("span", { class: "device-time" }, open ? `for ${span}` : span),
      ),
      h("div", { class: "device-line" }, [browser, c.ip, c.user].filter(Boolean).join(" · ")),
      h("div", { class: "device-line hint" }, open ? `since ${when(c.since)}` : `${when(c.since)} – ${when(end)}`),
      c.key ? h("div", { class: "device-line hint" }, `Passkey ${shortKey(c.key)}${last?.keys.includes(c.key) ? "" : " · removed"}`) : null,
      c.user_agent ? h("div", { class: "device-agent" }, c.user_agent) : null,
      c.key && last?.keys.includes(c.key) ? removeButton(c, c.key) : null,
    );
  }

  /** Removes the passkey a connection unlocked with: every device using it is locked out. */
  function removeButton(c: DeviceConn, key: string) {
    const only = (last?.keys.length ?? 0) < 2;
    const mine = last?.live.some((x) => x.id === last?.this && x.key === key);
    return h(
      "button",
      {
        class: "device-remove danger",
        disabled: only,
        title: only ? "It is the only passkey: add another device first" : "",
        onclick: () =>
          confirmSheet(
            `Remove the passkey ${c.device ?? ""} (${shortKey(key)})?`,
            `Every device that unlocked with it is locked out within 20 seconds and needs a new setup code to get in again.${mine ? " That includes this device." : ""}`,
            "Remove passkey",
            () => {
              void sendConfirmed({ do: "passkey_remove", id: key }, { t: "auth_remove", id: key }).then(() => window.setTimeout(ask, 500));
            },
          ),
      },
      only ? "The only passkey: add another device to remove it" : "Remove this passkey",
    );
  }

  function render() {
    if (!last) return;
    nowCard.replaceChildren(
      h("h2", null, `Connected now · ${last.live.length}`),
      ...last.live.map((c) => row(c, true)),
    );
    pastCard.replaceChildren(
      h("h2", null, "Recently"),
      ...(last.past.length
        ? last.past.map((c) => row(c, false))
        : [h("p", { class: "hint" }, "No device has disconnected yet.")]),
      h("p", { class: "hint" }, "The last 10. A device that comes back within 5 minutes, from the same address and browser, continues its stay."),
    );
  }

  const ask = () => {
    if (conn.online) conn.send({ t: "devices" });
  };
  const off = conn.on((m: ServerMsg) => {
    if (m.t === "devices") {
      last = m;
      render();
    }
  });
  const offStatus = conn.onStatus((online) => {
    if (online) ask();
  });
  ask();
  const timer = window.setInterval(ask, REFRESH_MS);
  return () => {
    off();
    offStatus();
    clearInterval(timer);
  };
}
