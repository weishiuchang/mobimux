// mobimux receipt: tells mobimux which session file this pi process uses, so mobimux can show its
// conversation as a chat, and whether pi is working. pi itself records no link from a process to
// its session file.
//
// Writes <dir>/<pid>.json with the session file, the process's start time (which mobimux checks,
// so a receipt from an earlier process with the same pid is never trusted: clock ticks since boot
// from /proc on Linux, `ps -o lstart` in UTC on macOS, as Claude Code records it), and `status`:
// "working" from `agent_start` until `agent_settled`, when pi will not go on by itself (after its
// retries, compactions and queued follow-ups), else "idle"; and `smallModel`, the cheapest model of
// the selected model's provider that pi can use now, for mobimux's suggested prompts. <dir> is
// /run/user/<uid>/mobimux-pi, or /tmp/mobimux-<uid>-pi without a runtime directory; it must match
// receipt_dir() in ../mod.rs.

import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";

function receiptDir(): string {
  const uid = process.getuid?.() ?? 0;
  const run = `/run/user/${uid}`;
  return existsSync(run) ? join(run, "mobimux-pi") : `/tmp/mobimux-${uid}-pi`;
}

type RenameRequest = { sessionFile?: string; name?: string };
type RenameState = {
  installed: boolean;
  dir: string;
  listeners: Set<(request: RenameRequest) => boolean>;
};

// One SIGUSR2 listener per process, however many sessions (including in-memory SDK sessions)
// load this extension. mobimux writes <pid>.rename and signals; the listener of the session the
// request names applies it and removes the file. A signal to a process without this extension
// would terminate it, so mobimux only signals receipts that advertise `rename`.
function renameState(dir: string): RenameState {
  const key = Symbol.for("mobimux.rename.v1");
  const global = globalThis as unknown as Record<symbol, RenameState | undefined>;
  const state = (global[key] ??= { installed: false, dir, listeners: new Set() });
  if (!state.installed) {
    state.installed = true;
    process.on("SIGUSR2", () => {
      const file = join(state.dir, `${process.pid}.rename`);
      let request: RenameRequest;
      try {
        request = JSON.parse(readFileSync(file, "utf8"));
      } catch {
        return;
      }
      let handled = false;
      for (const listener of [...state.listeners]) {
        try {
          handled = listener(request) || handled;
        } catch {
          // A listener that fails must not stop the others.
        }
      }
      if (handled) {
        try {
          rmSync(file, { force: true });
        } catch {
          // A later rename overwrites it.
        }
      }
    });
  }
  return state;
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

/** The provider's cheapest model that takes text, by input price, among the models pi has a login
 * for, as `provider/id`. pi's own list, so models an extension adds count too. A price of 0 often
 * means none is known (a model missing from an extension's price list), so priced models come
 * first; with none priced, the first. Never throws: the rest of the receipt matters more. */
function smallModel(ctx: ExtensionContext): string | undefined {
  try {
    const provider = ctx.model?.provider;
    const models = ctx.modelRegistry
      .getAvailable()
      .filter((m) => m.provider === provider && m.input.includes("text"));
    const priced = models.filter((m) => m.cost.input > 0);
    const pool = priced.length > 0 ? priced : models;
    if (pool.length === 0) return undefined;
    const best = pool.reduce((a, b) => (b.cost.input < a.cost.input ? b : a));
    return `${best.provider}/${best.id}`;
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
  const renames = renameState(dir);
  const renameListener = (request: RenameRequest): boolean => {
    if (!sessionFile || request.sessionFile !== sessionFile) return false;
    const name = request.name?.trim();
    if (!name) return false;
    pi.setSessionName(name);
    return true;
  };
  renames.listeners.add(renameListener);
  const write = (ctx: ExtensionContext) => {
    if (!sessionFile || start === undefined) return;
    try {
      mkdirSync(dir, { recursive: true, mode: 0o700 });
      const tmp = `${file}.tmp`;
      const receipt = { pid: process.pid, procStart: start, sessionFile, status, smallModel: smallModel(ctx), rename: true };
      writeFileSync(tmp, JSON.stringify(receipt), { mode: 0o600 });
      renameSync(tmp, file);
    } catch {
      // mobimux falls back to reading the screen; pi must never fail because of this.
    }
  };

  pi.on("session_start", (_event, ctx) => {
    sessionFile = ctx.sessionManager.getSessionFile();
    write(ctx);
  });
  pi.on("agent_start", (_event, ctx) => {
    status = "working";
    write(ctx);
  });
  pi.on("agent_settled", (_event, ctx) => {
    status = "idle";
    write(ctx);
  });
  pi.on("model_select", (_event, ctx) => write(ctx));

  // Other extensions' in-memory SDK sessions (such as aside's) load this extension too, in this
  // process, and end with a "quit" shutdown. They have no session file, so they never wrote the
  // receipt, which is this pid's: removing it would unmatch the pi that is still running.
  pi.on("session_shutdown", (event) => {
    renames.listeners.delete(renameListener);
    if (event.reason === "quit" && sessionFile) rmSync(file, { force: true });
  });
}
