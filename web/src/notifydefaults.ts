// Notification defaults and auto-enable policy, kept browser-free so Node tests exercise it.

import type { PushPrefs } from "./types.ts";

/** Every notification is on by default except every reply. */
export const DEFAULT_PREFS: PushPrefs = {
  asking: true,
  replies: false,
  stopped: true,
  bell: true,
  followups: true,
};

export type AutoNotifyState = "off" | "dismissed" | null;
export type AutoNotifyAction = "skip" | "subscribe" | "wait-gesture";

export interface AutoEnableInput {
  supported: boolean;
  locked: boolean;
  online: boolean;
  hasPushKey: boolean;
  hasSubscription: boolean;
  autoState: AutoNotifyState;
  permission: NotificationPermission;
}

/** Decides whether a newly opened unlocked device should auto-enable notifications immediately,
 * wait for a user gesture so the browser shows its permission prompt cleanly, or skip. */
export function autoEnableAction(input: AutoEnableInput): AutoNotifyAction {
  if (!input.supported || input.locked || !input.online || !input.hasPushKey) return "skip";
  if (input.hasSubscription || input.autoState !== null) return "skip";
  if (input.permission === "granted") return "subscribe";
  if (input.permission === "default") return "wait-gesture";
  return "skip";
}
