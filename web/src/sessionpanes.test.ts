import assert from "node:assert/strict";
import { test } from "node:test";
import {
  endsWholeSession,
  endTargetsForSession,
  freeableShell,
  movableScreen,
  nestShellTarget,
  sessionPanes,
  startReqFromPane,
} from "./sessionpanes.ts";
import type { Agent, Pane, Session } from "./types.ts";

function pane(key: string, agent = false): Pane {
  return {
    key,
    agent: agent ? ({ kind: "test" } as Agent) : undefined,
  } as Pane;
}

function session(windows: { index: number; panes: Pane[] }[]): Session {
  return {
    windows: windows.map(({ index, panes }) => ({ index, name: `window-${index}`, panes })),
  } as Session;
}

test("the first agent represents a session and every other pane nests in tmux order", () => {
  const layout = sessionPanes(
    session([
      { index: 0, panes: [pane("shell-0"), pane("main", true)] },
      { index: 1, panes: [pane("second", true), pane("shell-1")] },
      { index: 2, panes: [pane("third", true)] },
    ]),
  );

  assert.equal(layout.primary?.pane.key, "main");
  assert.deepEqual(
    layout.nested.map(({ pane }) => pane.key),
    ["shell-0", "second", "shell-1", "third"],
  );
});

test("a shell-only session has no primary or nested panes", () => {
  const layout = sessionPanes(session([{ index: 0, panes: [pane("one"), pane("two")] }]));

  assert.equal(layout.primary, null);
  assert.deepEqual(
    layout.all.map(({ pane }) => pane.key),
    ["one", "two"],
  );
  assert.deepEqual(layout.nested, []);
});

test("Free applies to shells nested in an agent session, not free-standing shells", () => {
  const shellOnly = session([
    { index: 0, panes: [pane("one")] },
    { index: 1, panes: [pane("two")] },
  ]);
  assert.equal(freeableShell(shellOnly, shellOnly.windows[0].panes[0]), false);

  const agent = session([
    { index: 0, panes: [pane("primary", true), pane("split-shell")] },
    { index: 1, panes: [pane("secondary", true), pane("secondary-shell")] },
  ]);
  assert.equal(freeableShell(agent, agent.windows[0].panes[0]), false);
  assert.equal(freeableShell(agent, agent.windows[0].panes[1]), true);
  assert.equal(freeableShell(agent, agent.windows[1].panes[0]), false);
  assert.equal(freeableShell(agent, agent.windows[1].panes[1]), true);
  assert.equal(freeableShell(agent, { key: "missing" } as Pane), false);

  for (const aux of [{ ...agent, aside: true }, { ...agent, parent: "server/parent" }, { ...agent, reviewer: { run: "run", name: "review" } }]) {
    assert.equal(freeableShell(aux, aux.windows[0].panes[1]), false);
  }
});

test("shell-only windows and secondary agent windows can move, but not the primary window", () => {
  const shell = session([
    { index: 0, panes: [pane("one"), pane("two")] },
    { index: 1, panes: [pane("three")] },
  ]);
  assert.equal(movableScreen(shell, shell.windows[0].panes[0]), true);
  assert.equal(movableScreen(shell, shell.windows[1].panes[0]), true);

  const agent = session([
    { index: 0, panes: [pane("primary", true), pane("same-window-shell")] },
    { index: 1, panes: [pane("secondary", true), pane("secondary-shell")] },
  ]);
  const [primaryWindow, secondaryWindow] = agent.windows;
  assert.equal(movableScreen(agent, primaryWindow.panes[0]), false);
  assert.equal(movableScreen(agent, primaryWindow.panes[1]), false);
  assert.equal(movableScreen(agent, secondaryWindow.panes[0]), true);
  assert.equal(movableScreen(agent, secondaryWindow.panes[1]), true);
  assert.equal(movableScreen(agent, { key: "not-in-session" } as Pane), false);

  for (const aux of [{ ...shell, aside: true }, { ...shell, parent: "server/parent" }, { ...shell, reviewer: { run: "run", name: "review" } }]) {
    assert.equal(movableScreen(aux, aux.windows[0].panes[0]), false);
  }
});

test("only a primary agent or sole pane ends the whole session; nested and multi-pane shells end just their pane", () => {
  const singleAgent = session([{ index: 0, panes: [pane("main", true)] }]);
  assert.equal(endsWholeSession(singleAgent, singleAgent.windows[0].panes[0]), true);

  const singleShell = session([{ index: 0, panes: [pane("only")] }]);
  assert.equal(endsWholeSession(singleShell, singleShell.windows[0].panes[0]), true);

  const multiShell = session([
    { index: 0, panes: [pane("one")] },
    { index: 1, panes: [pane("two")] },
  ]);
  assert.equal(endsWholeSession(multiShell, multiShell.windows[0].panes[0]), false);
  assert.equal(endsWholeSession(multiShell, multiShell.windows[1].panes[0]), false);

  const agentWithNested = session([
    { index: 0, panes: [pane("early-shell"), pane("primary", true)] },
    { index: 1, panes: [pane("nested-shell"), pane("nested-agent", true)] },
  ]);
  assert.equal(endsWholeSession(agentWithNested, agentWithNested.windows[0].panes[0]), false);
  assert.equal(endsWholeSession(agentWithNested, agentWithNested.windows[0].panes[1]), true);
  assert.equal(endsWholeSession(agentWithNested, agentWithNested.windows[1].panes[0]), false);
  assert.equal(endsWholeSession(agentWithNested, agentWithNested.windows[1].panes[1]), false);
  assert.equal(endsWholeSession(agentWithNested, { key: "missing" } as Pane), false);
});

test("selection-mode end targets preserve nested-only kills and promote when primary is also chosen", () => {
  const s = session([
    { index: 0, panes: [pane("early-shell"), pane("primary", true)] },
    { index: 1, panes: [pane("win-shell"), pane("win-agent", true)] },
  ]);
  assert.deepEqual(
    endTargetsForSession(s, new Set(["early-shell", "win-shell"])).map((p) => p.key),
    ["early-shell", "win-shell"],
  );
  // Even though early-shell is before primary in window order, selecting both ends the whole session once.
  assert.deepEqual(
    endTargetsForSession(s, new Set(["early-shell", "primary"])).map((p) => p.key),
    ["primary"],
  );
  assert.deepEqual(
    endTargetsForSession(s, new Set(["win-shell"])).map((p) => p.key),
    ["win-shell"],
  );
});

test("startReqFromPane pre-populates agent/shell, model, project folder and labels", () => {
  const labels = ["work", "backend"];
  const agentPane: Pane = {
    key: "default:%1",
    cwd: "/home/user/repo/subdir",
    agent: { kind: "test-agent", provider: "acme", model: "fast-1" } as Agent,
  } as Pane;
  const s: Session = {
    labels,
    followups: { project_dir: "/home/user/repo" } as Session["followups"],
    windows: [{ index: 0, name: "w", panes: [agentPane] }],
  } as Session;
  const req = startReqFromPane(agentPane, s);
  assert.deepEqual(req, {
    agent: "test-agent",
    dir: "/home/user/repo",
    session: "",
    labels: ["work", "backend"],
    prompt: "",
    model: "acme/fast-1",
  });
  // Cloned labels array must not alias the session's own array.
  req.labels.push("extra");
  assert.deepEqual(s.labels, ["work", "backend"]);

  // Falls back to pane cwd when project_dir is unset, and does not double-prefix provider/.
  const bareAgent: Pane = {
    key: "default:%2",
    cwd: "/home/user/other",
    agent: { kind: "test-agent", provider: "acme", model: "acme/pro-2" } as Agent,
  } as Pane;
  assert.deepEqual(
    startReqFromPane(bareAgent, {
      ...s,
      followups: { project_dir: "  " } as Session["followups"],
    }),
    {
      agent: "test-agent",
      dir: "/home/user/other",
      session: "",
      labels: ["work", "backend"],
      prompt: "",
      model: "acme/pro-2",
    },
  );

  // A nested shell uses its own cwd and starts a shell with no model, keeping the session's labels.
  const nestedShell: Pane = { key: "default:%3", cwd: "/tmp/scratch" } as Pane;
  assert.deepEqual(startReqFromPane(nestedShell, s), {
    agent: "shell",
    dir: "/tmp/scratch",
    session: "",
    labels: ["work", "backend"],
    prompt: "",
    model: "",
  });
});

test("nestShellTarget nests shells spawned from an agent session or any pane inside it", () => {
  const agentSession: Session = {
    ...session([
      { index: 0, panes: [pane("primary", true), pane("split-shell")] },
      { index: 1, panes: [pane("secondary", true), pane("win-shell")] },
    ]),
    name: "work",
  };
  assert.deepEqual(nestShellTarget(agentSession, agentSession.windows[0].panes[0]), {
    pane: "primary",
    session: "work",
  });
  assert.deepEqual(nestShellTarget(agentSession, agentSession.windows[0].panes[1]), {
    pane: "split-shell",
    session: "work",
  });
  assert.deepEqual(nestShellTarget(agentSession, agentSession.windows[1].panes[0]), {
    pane: "secondary",
    session: "work",
  });
  assert.deepEqual(nestShellTarget(agentSession, agentSession.windows[1].panes[1]), {
    pane: "win-shell",
    session: "work",
  });
  assert.equal(nestShellTarget(agentSession, { key: "missing" } as Pane), null);

  // A standalone shell-only session starts a standalone shell, not nested.
  const shellOnly: Session = {
    ...session([{ index: 0, panes: [pane("solo")] }]),
    name: "scratch",
  };
  assert.equal(nestShellTarget(shellOnly, shellOnly.windows[0].panes[0]), null);

  // Auxiliary sessions and non-startable/non-terminal panes never nest new shells.
  for (const aux of [
    { ...agentSession, aside: true },
    { ...agentSession, parent: "default/parent" },
    { ...agentSession, reviewer: { run: "r1", name: "code" } },
  ]) {
    assert.equal(nestShellTarget(aux, aux.windows[0].panes[0]), null);
  }
  const noTerm: Pane = {
    ...pane("primary", true),
    caps: { terminal: false, start: true } as Pane["caps"],
  };
  const restricted = { ...session([{ index: 0, panes: [noTerm] }]), name: "remote" };
  assert.equal(nestShellTarget(restricted, noTerm), null);
});
