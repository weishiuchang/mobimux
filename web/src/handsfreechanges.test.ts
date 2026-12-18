import assert from "node:assert/strict";
import { test } from "node:test";
import { HandsFreeChanges, ListenRearm } from "./handsfreechanges.ts";

test("consecutive asking dialogs each advance immediately without waiting on a timer", () => {
  let question = "First question?";
  const spoken: string[] = [];
  const pending: Array<{ cb: () => void; delay: number }> = [];
  const changes = new HandsFreeChanges(
    (read) => {
      if (read) spoken.push(question);
    },
    (callback, delay) => {
      pending.push({ cb: callback, delay });
      return pending.length;
    },
    () => {},
  );
  changes.changed("asking");
  assert.equal(pending.length, 0);
  question = "Second question?";
  changes.changed("asking");
  assert.equal(pending.length, 0);
  assert.deepEqual(spoken, ["First question?", "Second question?"]);

  // Idle with immediate advances at once; idle without immediate uses the brief 250 ms fallback.
  changes.changed("idle", { immediate: true });
  assert.equal(pending.length, 0);
  assert.equal(spoken.length, 3);
  changes.changed("idle");
  assert.equal(pending.length, 1);
  assert.equal(pending[0].delay, 250);
  pending.pop()!.cb();
  assert.equal(spoken.length, 4);
  changes.clear();
});

test("hands-free listening rearms across silence timeouts and stops on rapid refusals", () => {
  const rearm = new ListenRearm(500, 3);
  for (let i = 0; i < 10; i++) {
    assert.equal(rearm.onEmptyEnd(4000), true);
  }
  assert.equal(rearm.onEmptyEnd(50), true);
  assert.equal(rearm.onEmptyEnd(80), true);
  assert.equal(rearm.onEmptyEnd(90), false);
  rearm.reset();
  assert.equal(rearm.onEmptyEnd(50), true);
  // A normal silence timeout clears prior fast failures.
  assert.equal(rearm.onEmptyEnd(3000), true);
  assert.equal(rearm.onEmptyEnd(50), true);
  assert.equal(rearm.onEmptyEnd(50), true);
  assert.equal(rearm.onEmptyEnd(50), false);
});
