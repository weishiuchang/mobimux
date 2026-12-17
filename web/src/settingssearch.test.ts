import assert from "node:assert/strict";
import { test } from "node:test";
import { matchingPopupEntries, popupMatchSummary, type SettingsSearchEntry } from "./settingssearch.ts";

const entries: SettingsSearchEntry[] = [
  { label: "Reviewer: Code reviewer", text: "Reviewer Code reviewer correctness regressions security missing tests secrets prompt" },
  { label: "Action: git commit", text: "Action git commit Commit: mobimux follow-up {session}" },
  { label: "Idle delay", text: "Idle re-prompting delay seconds 60 Enabled by default off" },
  { label: "Other details", text: "Defaults for every session reviewers actions" },
];

test("settings search finds controls and prompts indexed inside popups", () => {
  assert.deepEqual(matchingPopupEntries(entries, "security").map((entry) => entry.label), ["Reviewer: Code reviewer"]);
  assert.deepEqual(matchingPopupEntries(entries, "MOBIMUX FOLLOW-UP").map((entry) => entry.label), ["Action: git commit"]);
  assert.deepEqual(matchingPopupEntries(entries, "seconds 60").map((entry) => entry.label), ["Idle delay"]);
  assert.deepEqual(matchingPopupEntries(entries, "not present"), []);
});

test("popup match hints are concise and only present for a query", () => {
  assert.equal(popupMatchSummary(entries, ""), "");
  assert.equal(popupMatchSummary(entries, "reviewers actions"), "Inside: Other details");
  assert.equal(
    popupMatchSummary(
      [
        { label: "One", text: "match" },
        { label: "Two", text: "match" },
        { label: "Three", text: "match" },
      ],
      "match",
    ),
    "Inside: One, Two +1 more",
  );
});
