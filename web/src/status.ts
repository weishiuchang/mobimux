// The connection status page: whether the phone reaches the server, who it is to the server,
// and how the server's machine is doing. It opens from the app's cache even when the server
// cannot be reached, which is when it offers the Tailscale button.

import { conn } from "./conn";
import { duration, h } from "./dom";
import type { ServerMsg, Status } from "./types";

const REFRESH_MS = 3000;
/** Opens the Tailscale app on Android at its main screen (its `tailscale://navigate` link, the
 * one way into the app Chrome allows from a page); without the app, Chrome opens its Play Store
 * page. */
const TAILSCALE_APP = "intent://navigate/main/devices#Intent;scheme=tailscale;package=com.tailscale.ipn;end";

const pct = (n: number | null) => (n === null ? "—" : `${n.toFixed(0)}%`);

/** A bar for a percentage, coloured by how full it is. */
function meter(n: number | null): HTMLElement {
  const v = Math.max(0, Math.min(100, n ?? 0));
  const level = v > 85 ? "bad" : v > 60 ? "warn" : "ok";
  return h("div", { class: "meter" }, h("div", { class: `meter-fill ${level}`, style: `width: ${v}%` }));
}

export function statusView(root: HTMLElement, back = "#/"): () => void {
  const header = h(
    "header",
    null,
    h("button", { class: "icon back", title: "Back", onclick: () => (location.hash = back) }, "‹"),
    h("div", { class: "titles" }, h("div", { class: "title" }, "Connection status")),
  );
  const conCard = h("section", { class: "card" });
  const phoneCard = h("section", { class: "card" });
  const serverCard = h("section", { class: "card" });
  const processCard = h("section", { class: "card" });
  const systemCard = h("section", { class: "card" });
  const page = h("div", { class: "page" }, conCard, phoneCard, serverCard, processCard, systemCard);
  root.append(header, page);
  let last: Status | null = null;
  let rtt: number | null = null;

  const row = (k: string, v: Node | string) => h("div", { class: "kv" }, h("span", { class: "k" }, k), h("span", { class: "v" }, v));

  function renderConnection() {
    const online = conn.online;
    conCard.replaceChildren(
      h("h3", null, h("span", { class: `dot${online ? " online" : ""}` }), online ? "Connected" : "Not connected"),
      online
        ? row("Round trip", rtt === null ? "—" : `${Math.round(rtt)} ms`)
        : h("p", { class: "hint" }, "The server cannot be reached. If Tailscale is off on this phone, turn it on in the Tailscale app, then come back."),
      ...(online
        ? []
        : [h("a", { class: "button wide primary", href: TAILSCALE_APP }, "Open Tailscale"), h("button", { class: "wide", onclick: () => conn.reconnect() }, "Try again now")]),
    );
  }

  function render() {
    renderConnection();
    const s = last;
    if (!s) {
      for (const c of [phoneCard, serverCard, processCard, systemCard]) c.replaceChildren();
      phoneCard.append(h("p", { class: "hint" }, conn.online ? "Asking the server…" : "Details appear once connected."));
      return;
    }
    phoneCard.replaceChildren(h("h3", null, "This phone"), row("Address", s.client), s.user ? row("Tailnet login", s.user) : "");
    serverCard.replaceChildren(
      h("h3", null, "Server"),
      row("Address", location.host),
      row("Listening on", s.listen.length ? s.listen.join(", ") : "no port of its own"),
      ...(s.relay ? [row("Relay", `${s.relay.url} (${s.relay.online ? "connected" : "not connected"})`)] : []),
      row("mobimux", `${s.version}, up ${duration(s.uptime_s)}`),
    );
    const p = s.process;
    const num = (n: number | null, unit: string, digits = 1) => (n === null ? "—" : `${n.toFixed(digits)} ${unit}`);
    processCard.replaceChildren(
      h("h3", null, "Mobimux service"),
      row("CPU", p.cpu === null ? "—" : `${p.cpu.toFixed(1)}% of a core`),
      row("Memory", num(p.rss_mb, "MB")),
      row("Threads, open files", `${p.threads ?? "—"}, ${p.open_files ?? "—"}`),
      row("Program on disk", num(p.binary_mb, "MB")),
      row("Labels and settings", num(p.state_kb, "KB")),
    );
    const sys = s.system;
    systemCard.replaceChildren(
      h("h3", null, "Machine"),
      row("CPU", pct(sys.cpu)),
      meter(sys.cpu),
      row("Memory", `${pct(sys.memory)}${sys.memory_total_mb ? ` of ${(sys.memory_total_mb / 1024).toFixed(1)} GB` : ""}`),
      meter(sys.memory),
      row("Load (1, 5, 15 min)", sys.load ? `${sys.load.map((l) => l.toFixed(2)).join("  ")}  · ${sys.cores} cores` : "—"),
      row("Up", sys.uptime_s === null ? "—" : duration(sys.uptime_s)),
    );
  }

  const ask = () => {
    if (!conn.online) return;
    conn.send({ t: "status" });
    conn.roundTrip().then((ms) => {
      rtt = ms;
      renderConnection();
    });
  };
  const off = conn.on((m: ServerMsg) => {
    if (m.t === "status") {
      last = m;
      render();
    }
  });
  const offStatus = conn.onStatus((online) => {
    render();
    if (online) ask();
  });
  const timer = window.setInterval(ask, REFRESH_MS);
  return () => {
    off();
    offStatus();
    clearInterval(timer);
  };
}
