import assert from "node:assert/strict";
import { test } from "node:test";
import { asHandsFreePrompt, isStopHandsFree, optionSaid, splitHandsFreePrompt, voiceQuestion } from "./voiceinput.ts";
import { pronounce } from "./speak.ts";

const options = [
  { n: 1, label: "Yes", description: "", picked: false, check: false, free: false },
  { n: 2, label: "Yes, and don't ask again", description: "", picked: false, check: false, free: false },
  { n: 3, label: "No", description: "", picked: false, check: false, free: false },
];

test("voice answers match affirmations, ordinals, labels and denial", () => {
  assert.equal(optionSaid("yes", options), 1);
  assert.equal(optionSaid("always", options), 2);
  assert.equal(optionSaid("option two", options), 2);
  assert.equal(optionSaid("the third", options), 3);
  assert.equal(optionSaid("deny", options), 3);
  assert.equal(optionSaid("something else", options), null);
});

test("permission speech is concise and questions retain their options", () => {
  const base = { options, sig: "test", steps: [], nav: false };
  assert.equal(voiceQuestion({ ...base, question: "Run this command?\nA very long command" }), "Run this command? A very long command Approve or deny?");
  assert.match(voiceQuestion({ ...base, question: "Which folder?" }), /1: Yes\. 2: Yes, and don't ask again\. 3: No\./);
});

test("spoken cleanup removes opaque identifiers and expands technical notation", () => {
  const said = pronounce("Fixed PR #42 in read_file; hash deadbeef and id toolu_123ABC. See ```npm test``` and /home/me/project/file.ts.");
  assert.match(said, /pull request forty two/);
  assert.match(said, /read file/);
  assert.doesNotMatch(said, /deadbeef|toolu_|home\/me|npm test/);
  assert.match(said, /look at the code block on screen/);
});

test("hands-free prompt prefix round-trips cleanly for display and editing", () => {
  const sent = asHandsFreePrompt("What failed in the tests?");
  assert.match(sent, /1–3 spoken sentences/);
  assert.deepEqual(splitHandsFreePrompt(sent), { text: "What failed in the tests?", handsFree: true });
  assert.deepEqual(splitHandsFreePrompt("Ordinary typed prompt"), { text: "Ordinary typed prompt", handsFree: false });
});

test("stop hands-free voice commands match exact exit phrases and ignore normal prompts", () => {
  for (const phrase of ["stop hands-free", "Turn off hands free.", "exit hands free", "hands-free off", "end hands free"]) {
    assert.equal(isStopHandsFree(phrase), true, phrase);
  }
  for (const phrase of ["stop", "fix the stop hands-free button", "don't stop hands free yet", "hello"]) {
    assert.equal(isStopHandsFree(phrase), false, phrase);
  }
});
