import assert from "node:assert/strict";
import { test } from "node:test";
import { CheckboxAdvance, HandsFreeChanges, ListenRearm } from "./handsfreechanges.ts";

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

test("CheckboxAdvance triggers once a fresh post-toggle signature arrives and expires cleanly on timeout", () => {
  const timers = new Map<number, () => void>();
  let nextId = 1;
  const adv = new CheckboxAdvance(
    (cb) => {
      const id = nextId++;
      timers.set(id, cb);
      return id;
    },
    (id) => {
      timers.delete(id);
    },
    2500,
  );

  const checkOpts = [{ check: true }];
  adv.arm("Which sizes?", "sig-1");
  // Same pre-toggle signature does not advance prematurely.
  assert.equal(adv.onDialog({ question: "Which sizes?", sig: "sig-1", options: checkOpts }), false);
  // Fresh post-toggle signature advances once and disarms.
  assert.equal(adv.onDialog({ question: "Which sizes?", sig: "sig-2", options: checkOpts }), true);
  assert.equal(adv.onDialog({ question: "Which sizes?", sig: "sig-3", options: checkOpts }), false);
  assert.equal(timers.size, 0);

  // If the dialog never updates before timeout, timer expiry clears pending advance cleanly.
  adv.arm("Which sizes?", "sig-3");
  assert.equal(timers.size, 1);
  const [[expiredId, expiredCb]] = [...timers.entries()];
  timers.delete(expiredId);
  expiredCb();
  assert.equal(adv.onDialog({ question: "Which sizes?", sig: "sig-4", options: checkOpts }), false);

  // Moving to a different question cancels the pending advance.
  adv.arm("Which sizes?", "sig-4");
  assert.equal(adv.onDialog({ question: "Which color?", sig: "sig-5", options: checkOpts }), false);
  assert.equal(timers.size, 0);
});
