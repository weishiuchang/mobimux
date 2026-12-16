import assert from "node:assert/strict";
import { test } from "node:test";
import { freeableShell, movableScreen, sessionPanes } from "./sessionpanes.ts";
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
