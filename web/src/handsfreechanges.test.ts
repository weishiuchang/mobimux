import assert from "node:assert/strict";
import { test } from "node:test";
import { HandsFreeChanges, ListenRearm } from "./handsfreechanges.ts";

test("consecutive asking dialogs each advance the hands-free controller", () => {
  let question = "First question?";
  const spoken: string[] = [];
  const pending: Array<() => void> = [];
  const changes = new HandsFreeChanges(
    (read) => {
      if (read) spoken.push(question);
    },
    (callback) => {
      pending.push(callback);
      return pending.length;
    },
    () => {},
  );
  changes.changed("asking");
  pending.pop()!();
  question = "Second question?";
  changes.changed("asking");
  pending.pop()!();
  assert.deepEqual(spoken, ["First question?", "Second question?"]);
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
