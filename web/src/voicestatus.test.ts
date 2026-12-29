import assert from "node:assert/strict";
import test from "node:test";

import { jarvisRowSummary } from "./jarvisstate.ts";
import { activeServiceVoice, formatVoiceName, voiceStatus } from "./voicestatus.ts";

test("no configured voice service shows no status and falls back to browser summary", () => {
  assert.equal(voiceStatus(undefined), null);
  assert.equal(jarvisRowSummary(null, true, 1.2), "Read aloud · 1.2×");
  assert.equal(jarvisRowSummary(null, false, 1.0), "Not available in this browser");
});

test("local voice service reports green healthy and red offline statuses", () => {
  const healthy = voiceStatus({
    kind: "local",
    ready: true,
    voices: ["eponine", "alba"],
    default_voice: "eponine",
  });
  assert.deepEqual(healthy, {
    healthy: true,
    source: "Local",
    label: "Local voice models · Healthy",
    fallbackHint: null,
  });
  assert.equal(
    activeServiceVoice({ ready: true, voices: ["eponine", "alba"], default_voice: "eponine" }, "alba"),
    "alba",
  );

  const offline = voiceStatus({
    ready: false,
    voices: [],
    default_voice: "eponine",
  });
  assert.deepEqual(offline, {
    healthy: false,
    source: "Local",
    label: "Local voice models · Offline",
    fallbackHint: "Local voice models are offline — using browser speech.",
  });
});

test("hosted voice service labels status as Hosted", () => {
  const healthy = voiceStatus({
    kind: "hosted",
    ready: true,
    voices: ["nova", "alloy"],
    default_voice: "nova",
  });
  assert.deepEqual(healthy, {
    healthy: true,
    source: "Hosted",
    label: "Hosted voice · Healthy",
    fallbackHint: null,
  });

  const offline = voiceStatus({
    kind: "hosted",
    ready: false,
    voices: [],
    default_voice: "nova",
  });
  assert.deepEqual(offline, {
    healthy: false,
    source: "Hosted",
    label: "Hosted voice · Offline",
    fallbackHint: "Hosted voice is offline — using browser speech.",
  });
});

test("ready without any voices is treated as unhealthy", () => {
  const empty = voiceStatus({ kind: "local", ready: true, voices: [], default_voice: "eponine" });
  assert.equal(empty?.healthy, false);
  assert.equal(activeServiceVoice({ ready: true, voices: [], default_voice: "eponine" }, "eponine"), "");
  assert.equal(formatVoiceName("custom_voice-one"), "Custom Voice One");
});
