import assert from "node:assert/strict";
import { test } from "node:test";
import { effectiveIdle } from "./idleconfig.ts";
import type { IdleDefaults, SessionIdle } from "./types.ts";

test("idle defaults stay opt-in and per-session nulls follow them", () => {
  const defaults: IdleDefaults = { enabled: false, idle_secs: 60, prompt: "continue", max_consecutive: 3, stop_without_tools: true };
  const unset: SessionIdle = { enabled: null, idle_secs: null, prompt: null, max_consecutive: null, stop_without_tools: null };
  assert.deepEqual(effectiveIdle(unset, defaults), defaults);
  assert.deepEqual(effectiveIdle({ ...unset, enabled: true, idle_secs: 5 }, defaults), {
    ...defaults,
    enabled: true,
    idle_secs: 5,
  });
});

test("every idle override is independent of the others", () => {
  const defaults: IdleDefaults = { enabled: true, idle_secs: 30, prompt: "go", max_consecutive: 2, stop_without_tools: false };
  const own: SessionIdle = { enabled: null, idle_secs: null, prompt: "fix it", max_consecutive: 7, stop_without_tools: true };
  assert.deepEqual(effectiveIdle(own, defaults), { ...defaults, prompt: "fix it", max_consecutive: 7, stop_without_tools: true });
});
