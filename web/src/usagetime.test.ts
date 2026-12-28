import assert from "node:assert/strict";
import { test } from "node:test";
import {
  defaultCancelAgentTimer,
  formatCountdown,
  formatUsageBanner,
  formatUsageTag,
  parseLocalDateTimeInput,
  toLocalDateTimeInput,
} from "./usagetime.ts";

test("formatCountdown handles seconds, minutes, hours without 60m rollover, and days", () => {
  assert.equal(formatCountdown(45_000, 0), "45s");
  assert.equal(formatCountdown(120_000, 0), "2m");
  assert.equal(formatCountdown(3_590_000, 0), "1h");
  assert.equal(formatCountdown(3_660_000, 0), "1h 1m");
  assert.equal(formatCountdown(90_000_000, 0), "1d 1h");
  assert.equal(formatCountdown(0, 100), "0s");
});

test("formatUsageBanner and formatUsageTag include clock time, countdown, and agent timer state", () => {
  const nowSec = Math.floor(new Date(2026, 11, 28, 17, 50, 0).getTime() / 1000);
  const sixPm = new Date(2026, 11, 28, 18, 0, 0).getTime();
  const sixOhTwo = new Date(2026, 11, 28, 18, 2, 0).getTime();

  const plain = formatUsageBanner(
    { reset_at: sixOhTwo, custom: false, agent_timer: false, agent_timer_at: null },
    nowSec,
  );
  assert.match(plain, /^Usage limit — retrying at .+ \(in 12m\)$/);

  const withAgent = formatUsageBanner(
    { reset_at: sixOhTwo, custom: false, agent_timer: true, agent_timer_at: sixPm },
    nowSec,
  );
  assert.match(withAgent, /^Usage limit — agent at .+ · retry at .+ \(in 12m\)$/);

  const customWithAgent = formatUsageBanner(
    { reset_at: sixOhTwo, custom: true, agent_timer: true, agent_timer_at: sixPm },
    nowSec,
  );
  assert.match(customWithAgent, /^Usage limit — retrying at .+ \(in 12m\) · agent timer /);

  assert.equal(formatUsageTag(sixOhTwo, nowSec), "Usage limit · 12m");
});

test("local datetime input round-trips with skew and rejects impossible dates", () => {
  const localMs = new Date(2026, 11, 28, 18, 5, 0, 0).getTime();
  const skewMs = 15_000;
  const formatted = toLocalDateTimeInput(localMs + skewMs, skewMs);
  assert.equal(formatted, "2026-12-28T18:05");
  assert.equal(parseLocalDateTimeInput(formatted, skewMs), localMs + skewMs);
  assert.equal(parseLocalDateTimeInput("2026-02-30T12:00"), null);
  assert.equal(parseLocalDateTimeInput("not-a-date"), null);
});

test("defaultCancelAgentTimer stays off for default/earlier times and turns on for later custom times", () => {
  const base = {
    agent_timer: true,
    agent_timer_at: 1_000_000,
    can_cancel_agent_timer: true,
    default_reset_at: 1_120_000,
  };
  assert.equal(defaultCancelAgentTimer(base, 1_120_000), false);
  assert.equal(defaultCancelAgentTimer(base, 900_000), false);
  assert.equal(defaultCancelAgentTimer(base, 2_000_000), true);
  assert.equal(defaultCancelAgentTimer({ ...base, agent_timer_at: null }, 2_000_000), true);
  assert.equal(defaultCancelAgentTimer({ ...base, can_cancel_agent_timer: false }, 2_000_000), false);
  assert.equal(defaultCancelAgentTimer({ ...base, agent_timer: false }, 2_000_000), false);
});
