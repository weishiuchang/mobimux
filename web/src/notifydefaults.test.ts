import assert from "node:assert/strict";
import test from "node:test";

import { autoEnableAction, DEFAULT_PREFS, type AutoEnableInput } from "./notifydefaults.ts";

const base: AutoEnableInput = {
  supported: true,
  locked: false,
  online: true,
  hasPushKey: true,
  hasSubscription: false,
  autoState: null,
  permission: "default",
};

test("default preferences enable every notification except every reply", () => {
  assert.deepEqual(DEFAULT_PREFS, {
    asking: true,
    replies: false,
    stopped: true,
    bell: true,
    followups: true,
  });
});

test("brand-new unlocked device waits for a user gesture when permission is default", () => {
  assert.equal(autoEnableAction(base), "wait-gesture");
});

test("unlocked device with granted permission auto-subscribes immediately", () => {
  assert.equal(autoEnableAction({ ...base, permission: "granted" }), "subscribe");
});

test("locked, offline, unsupported, denied, subscribed, or opted-out devices skip auto-enable", () => {
  assert.equal(autoEnableAction({ ...base, locked: true }), "skip");
  assert.equal(autoEnableAction({ ...base, online: false }), "skip");
  assert.equal(autoEnableAction({ ...base, supported: false }), "skip");
  assert.equal(autoEnableAction({ ...base, hasPushKey: false }), "skip");
  assert.equal(autoEnableAction({ ...base, hasSubscription: true, permission: "granted" }), "skip");
  assert.equal(autoEnableAction({ ...base, autoState: "off", permission: "granted" }), "skip");
  assert.equal(autoEnableAction({ ...base, autoState: "dismissed" }), "skip");
  assert.equal(autoEnableAction({ ...base, permission: "denied" }), "skip");
});
