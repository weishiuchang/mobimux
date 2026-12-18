import assert from "node:assert/strict";
import { test } from "node:test";
import { asHandsFreePrompt, bargeInAction, isStopHandsFree, optionSaid, splitHandsFreePrompt, voiceQuestion } from "./voiceinput.ts";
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

  const tech = pronounce("Updated web/src/chat.ts — passes --voice-url & read/write → ready [ok]!");
  assert.match(tech, /path on screen/);
  assert.match(tech, /voice url/);
  assert.match(tech, /read or write to ready/);
  assert.doesNotMatch(tech, /[—→\[\]]|--/);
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

test("bargeInAction matches stop and exit commands while ignoring speaker echo and negations", () => {
  // Clean single-word and tail barge-in during playback without echo overlap.
  assert.equal(bargeInAction("stop", "The migration succeeded cleanly"), "stop");
  assert.equal(bargeInAction("migration succeeded stop", "The migration succeeded cleanly"), "stop");
  assert.equal(bargeInAction("stop cleanly", "The migration succeeded cleanly"), "stop");
  assert.equal(bargeInAction("cancel", "Checking all unit tests"), "stop");

  // Echo guard: ignore a single word when it is part of the currently spoken sentence.
  assert.equal(bargeInAction("the server will stop", "The server will stop listening"), null);
  assert.equal(bargeInAction("cancel", "I will cancel the timer"), null);

  // Multi-word commands cut through even when the spoken text contains "stop".
  assert.equal(bargeInAction("stop talking", "The server will stop listening"), "stop");
  assert.equal(bargeInAction("be quiet", "The server will stop listening"), "stop");
  assert.equal(bargeInAction("stop stop", "The server will stop listening"), "stop");

  // Exit hands-free takes precedence over plain stop, including with trailing speaker bleed
  // and whole-token echo checking ("nonstop hands free" must not suppress "stop hands free").
  assert.equal(bargeInAction("stop hands free", "The server will stop listening"), "exit");
  assert.equal(bargeInAction("stop hands free", "nonstop hands free mode"), "exit");
  assert.equal(bargeInAction("migration succeeded exit hands free", "The migration succeeded"), "exit");

  // Working mode (empty spoken text): explicit stop works, single & multi-word negations and chatter are ignored.
  assert.equal(bargeInAction("stop", ""), "stop");
  assert.equal(bargeInAction("abort", ""), "stop");
  assert.equal(bargeInAction("never mind", ""), "stop");
  assert.equal(bargeInAction("don't stop", ""), null);
  assert.equal(bargeInAction("do not cancel", ""), null);
  assert.equal(bargeInAction("don't stop talking", ""), null);
  assert.equal(bargeInAction("don't stop hands free", ""), null);
  assert.equal(bargeInAction("grab some coffee", ""), null);
});
