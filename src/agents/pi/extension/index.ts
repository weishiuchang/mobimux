// mobimux receipt: tells mobimux which session file this pi process uses, so mobimux can show its
// conversation as a chat, and whether pi is working. pi itself records no link from a process to
// its session file.
//
// Writes <dir>/<pid>.json with the session file, the process's start time (which mobimux checks,
// so a receipt from an earlier process with the same pid is never trusted: clock ticks since boot
// from /proc on Linux, `ps -o lstart` in UTC on macOS, as Claude Code records it), and `status`:
// "working" from `agent_start` until `agent_settled`, when pi will not go on by itself (after its
// retries, compactions and queued follow-ups), else "idle". <dir> is
// /run/user/<uid>/mobimux-pi, or /tmp/mobimux-<uid>-pi without a runtime directory; it must match
// receipt_dir() in ../mod.rs.

import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";

function receiptDir(): string {
  const uid = process.getuid?.() ?? 0;
  const run = `/run/user/${uid}`;
  return existsSync(run) ? join(run, "mobimux-pi") : `/tmp/mobimux-${uid}-pi`;
}

/** When this process started, as mobimux reads it: on Linux field 22 of /proc/self/stat (clock
 * ticks since boot), on macOS `ps -o lstart=` in the C locale in UTC. */
function procStart(): number | string | undefined {
  try {
    if (process.platform === "darwin") {
      const out = execFileSync("ps", ["-o", "lstart=", "-p", String(process.pid)], {
        env: { ...process.env, LC_ALL: "C", TZ: "UTC" },
        encoding: "utf8",
        timeout: 2000,
      });
      return out.trim() || undefined;
    }
    const stat = readFileSync("/proc/self/stat", "utf8");
    const fields = stat.slice(stat.lastIndexOf(")") + 2).split(" ");
    const ticks = Number(fields[19]);
    return Number.isFinite(ticks) ? ticks : undefined;
  } catch {
    return undefined;
  }
}

export default function mobimuxReceipt(pi: ExtensionAPI) {
  const dir = receiptDir();
  const file = join(dir, `${process.pid}.json`);
  const start = procStart();

  let sessionFile: string | undefined;
  let status: "working" | "idle" = "idle";
  const write = () => {
    if (!sessionFile || start === undefined) return;
    try {
      mkdirSync(dir, { recursive: true, mode: 0o700 });
      const tmp = `${file}.tmp`;
      writeFileSync(tmp, JSON.stringify({ pid: process.pid, procStart: start, sessionFile, status }), { mode: 0o600 });
      renameSync(tmp, file);
    } catch {
      // mobimux falls back to reading the screen; pi must never fail because of this.
    }
  };

  pi.on("session_start", (_event, ctx) => {
    sessionFile = ctx.sessionManager.getSessionFile();
    write();
  });
  pi.on("agent_start", () => {
    status = "working";
    write();
  });
  pi.on("agent_settled", () => {
    status = "idle";
    write();
  });

  pi.on("session_shutdown", (event) => {
    if (event.reason === "quit") rmSync(file, { force: true });
  });
}
