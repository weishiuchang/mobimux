// Pure usage-limit time formatting and retry-picker helpers, shared by the banner and sheet.

import type { UsageLimitView } from "./types.ts";

export interface UsagePreset {
  label: string;
  minutes: number;
}

export const USAGE_PRESETS: readonly UsagePreset[] = [
  { label: "+5m", minutes: 5 },
  { label: "+15m", minutes: 15 },
  { label: "+30m", minutes: 30 },
  { label: "+1h", minutes: 60 },
  { label: "+3h", minutes: 180 },
];

export type UsageDisplay = Pick<
  UsageLimitView,
  "reset_at" | "custom" | "agent_timer" | "agent_timer_at"
>;

const TIME_FMT = new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit" });
const DATE_FMT = new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric" });
const DATE_YEAR_FMT = new Intl.DateTimeFormat(undefined, {
  month: "short",
  day: "numeric",
  year: "numeric",
});

export function localDayKey(serverMs: number, skewMs = 0): string {
  const d = new Date(serverMs - skewMs);
  return `${d.getFullYear()}-${d.getMonth()}-${d.getDate()}`;
}

export function formatCountdown(resetAtMs: number, nowSec: number): string {
  const seconds = Math.max(0, Math.ceil(resetAtMs / 1000 - nowSec));
  if (seconds < 60) return `${seconds}s`;
  const mins = Math.ceil(seconds / 60);
  if (mins < 60) return `${mins}m`;
  const hours = Math.floor(mins / 60);
  const remMins = mins % 60;
  if (hours < 24) return remMins ? `${hours}h ${remMins}m` : `${hours}h`;
  const days = Math.floor(hours / 24);
  const remHours = hours % 24;
  return remHours ? `${days}d ${remHours}h` : `${days}d`;
}

export function formatRetryClock(targetServerMs: number, nowServerMs: number, skewMs = 0): string {
  const at = new Date(targetServerMs - skewMs);
  const today = new Date(nowServerMs - skewMs);
  const time = TIME_FMT.format(at);
  if (
    at.getFullYear() === today.getFullYear() &&
    at.getMonth() === today.getMonth() &&
    at.getDate() === today.getDate()
  ) {
    return time;
  }
  const date = (at.getFullYear() === today.getFullYear() ? DATE_FMT : DATE_YEAR_FMT).format(at);
  return `${date}, ${time}`;
}

export function formatUsageBannerText(
  wait: UsageDisplay,
  nowSec: number,
  when: string,
  agentWhen: string | null,
): string {
  const left = formatCountdown(wait.reset_at, nowSec);
  if (wait.agent_timer && agentWhen !== null) {
    if (!wait.custom) return `Usage limit — agent at ${agentWhen} · retry at ${when} (in ${left})`;
    return `Usage limit — retrying at ${when} (in ${left}) · agent timer ${agentWhen}`;
  }
  if (wait.agent_timer) {
    return `Usage limit — retrying at ${when} (in ${left}) · agent timer on`;
  }
  return `Usage limit — retrying at ${when} (in ${left})`;
}

export function formatUsageBanner(wait: UsageDisplay, nowSec: number, skewMs = 0): string {
  const nowMs = nowSec * 1000;
  const when = formatRetryClock(wait.reset_at, nowMs, skewMs);
  const agentWhen =
    wait.agent_timer && wait.agent_timer_at !== null
      ? formatRetryClock(wait.agent_timer_at, nowMs, skewMs)
      : null;
  return formatUsageBannerText(wait, nowSec, when, agentWhen);
}

export function formatUsageTag(resetAtMs: number, nowSec: number): string {
  return `Usage limit · ${formatCountdown(resetAtMs, nowSec)}`;
}

const pad2 = (n: number) => String(n).padStart(2, "0");

export function toLocalDateTimeInput(serverMs: number, skewMs = 0): string {
  const d = new Date(serverMs - skewMs);
  if (Number.isNaN(d.getTime())) return "";
  return `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())}T${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
}

export function parseLocalDateTimeInput(value: string, skewMs = 0): number | null {
  const m = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})$/.exec(value.trim());
  if (!m) return null;
  const year = Number(m[1]);
  const month = Number(m[2]);
  const day = Number(m[3]);
  const hour = Number(m[4]);
  const minute = Number(m[5]);
  const d = new Date(year, month - 1, day, hour, minute, 0, 0);
  if (
    d.getFullYear() !== year ||
    d.getMonth() !== month - 1 ||
    d.getDate() !== day ||
    d.getHours() !== hour ||
    d.getMinutes() !== minute
  ) {
    return null;
  }
  return Math.round(d.getTime() + skewMs);
}

/** Default state for cancelling the agent's built-in timer when the user picks a retry time. */
export function defaultCancelAgentTimer(
  wait: Pick<UsageLimitView, "agent_timer" | "agent_timer_at" | "can_cancel_agent_timer" | "default_reset_at">,
  chosenMs: number,
): boolean {
  if (!wait.agent_timer || !wait.can_cancel_agent_timer) return false;
  if (wait.default_reset_at !== null && chosenMs === wait.default_reset_at) return false;
  if (wait.agent_timer_at === null) return true;
  return chosenMs > wait.agent_timer_at;
}
