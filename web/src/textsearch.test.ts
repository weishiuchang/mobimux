import assert from "node:assert/strict";
import { test } from "node:test";
import { matchesQuery } from "./textsearch.ts";

test("an empty query matches everything", () => {
  assert.equal(matchesQuery("api 14:05 (3h ago)", ""), true);
  assert.equal(matchesQuery("api 14:05 (3h ago)", "   "), true);
});

test("terms match case-insensitively across the supplied fields", () => {
  const card = "api-refactor\nDec 4 (2d ago)\nFix the config parser";
  assert.equal(matchesQuery(card, "API dec"), true);
  assert.equal(matchesQuery(card, "parser"), true);
  assert.equal(matchesQuery(card, "api missing"), false);
});