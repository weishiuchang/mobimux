// Client-side model-list filtering: every whitespace-separated term must appear in the model's
// name, ignoring case. Nothing here leaves the page.

import { matchesQuery } from "./textsearch.js";

export function matchingModels(models: readonly string[], query: string): string[] {
  return models.filter((model) => matchesQuery(model, query));
}
