import assert from "node:assert/strict";
import { test } from "node:test";
import { matchingModels } from "./modelsearch.ts";

const models = [
  "anthropic/claude-sonnet-4.5",
  "anthropic/claude-haiku-4.5",
  "openai/gpt-5",
  "google/gemini-2.5-pro",
];

test("an empty search keeps every model in order", () => {
  assert.deepEqual(matchingModels(models, ""), models);
  assert.deepEqual(matchingModels(models, "   "), models);
});

test("search is case-insensitive and matches any part of the name", () => {
  assert.deepEqual(matchingModels(models, "HAIKU"), ["anthropic/claude-haiku-4.5"]);
  assert.deepEqual(matchingModels(models, "2.5"), ["google/gemini-2.5-pro"]);
});

test("every whitespace-separated term must match, so provider and model can be typed", () => {
  assert.deepEqual(matchingModels(models, "openai gpt"), ["openai/gpt-5"]);
  assert.deepEqual(matchingModels(models, "anthropic sonnet"), ["anthropic/claude-sonnet-4.5"]);
  assert.deepEqual(matchingModels(models, "anthropic gpt"), []);
});