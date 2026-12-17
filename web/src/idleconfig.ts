import type { IdleDefaults, SessionIdle } from "./types.ts";

/** Fills only unset per-session choices from the global defaults; null follows the default. */
export function effectiveIdle(own: SessionIdle, global: IdleDefaults): IdleDefaults {
  return {
    enabled: own.enabled ?? global.enabled,
    idle_secs: own.idle_secs ?? global.idle_secs,
    prompt: own.prompt ?? global.prompt,
    max_consecutive: own.max_consecutive ?? global.max_consecutive,
    stop_without_tools: own.stop_without_tools ?? global.stop_without_tools,
  };
}
