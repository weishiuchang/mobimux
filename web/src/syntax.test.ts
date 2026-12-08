import assert from "node:assert/strict";
import { test } from "node:test";
import { SYNTAX_DEFAULT_MAX, setSyntaxEnabled, syntaxEnabled, syntaxLanguage } from "./syntax.ts";

const store = new Map<string, string>();
Object.defineProperty(globalThis, "localStorage", {
  configurable: true,
  value: {
    getItem: (key: string) => store.get(key) ?? null,
    setItem: (key: string, value: string) => void store.set(key, value),
    removeItem: (key: string) => void store.delete(key),
  },
});

test("file names map to their highlighting language", () => {
  assert.equal(syntaxLanguage("/tmp/main.rs"), "rust");
  assert.equal(syntaxLanguage("/tmp/app.tsx"), "typescript");
  assert.equal(syntaxLanguage("/tmp/change.patch"), "diff");
  assert.equal(syntaxLanguage("/tmp/Dockerfile"), "dockerfile");
  assert.equal(syntaxLanguage("/tmp/.bashrc"), "bash");
  assert.equal(syntaxLanguage("/tmp/unknown.zzz"), null);
});

test("syntax colors default by size and remember a per-file override", () => {
  store.clear();
  assert.equal(syntaxEnabled("small.rs", SYNTAX_DEFAULT_MAX), true);
  assert.equal(syntaxEnabled("large.rs", SYNTAX_DEFAULT_MAX + 1), false);

  setSyntaxEnabled("small.rs", false, 100);
  assert.equal(syntaxEnabled("small.rs", 100), false);
  setSyntaxEnabled("small.rs", true, 100);
  assert.equal(syntaxEnabled("small.rs", 100), true);

  setSyntaxEnabled("large.rs", true, SYNTAX_DEFAULT_MAX + 1);
  assert.equal(syntaxEnabled("large.rs", SYNTAX_DEFAULT_MAX + 1), true);
  setSyntaxEnabled("large.rs", false, SYNTAX_DEFAULT_MAX + 1);
  assert.equal(syntaxEnabled("large.rs", SYNTAX_DEFAULT_MAX + 1), false);
});
