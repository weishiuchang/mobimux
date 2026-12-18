// Client-side model-list filtering: every whitespace-separated term must appear in the model's
// name, ignoring case. Nothing here leaves the page.

import { matchesQuery } from "./textsearch.js";
import type { Agent } from "./types.js";

/** Enough of an agent to name its model. */
export type ModelAgent = Pick<Agent, "kind" | "model" | "provider">;

/** The model as the agent's command line names it: `provider/model` when a provider is reported,
 * else the model itself. */
export function modelLabel(agent: ModelAgent | null | undefined): string {
  const model = agent?.model?.trim();
  if (!model) return "";
  const provider = agent?.provider?.trim();
  return provider && !model.startsWith(`${provider}/`) ? `${provider}/${model}` : model;
}

export function matchingModels(models: readonly string[], query: string): string[] {
  return models.filter((model) => matchesQuery(model, query));
}
