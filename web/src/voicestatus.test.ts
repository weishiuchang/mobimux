import assert from "node:assert/strict";
import test from "node:test";

import { activeServiceVoice, formatVoiceName, voiceRowSummary, voiceStatus } from "./voicestatus.ts";

test("no configured voice service shows no status and falls back to browser summary", () => {
  assert.equal(voiceStatus(undefined), null);
  assert.equal(voiceRowSummary(undefined, undefined, true, 1.2), "Speed 1.2×");
  assert.equal(voiceRowSummary(undefined, undefined, false, 1.0), "Not available in this browser");
});

test("local voice service reports green healthy and red offline statuses", () => {
  const healthy = voiceStatus({
    kind: "local",
    ready: true,
    voices: ["eponine", "alba"],
    default_voice: "eponine",
  });
  assert.deepEqual(healthy, {
    kind: "local",
    healthy: true,
    source: "Local",
    label: "Local voice models · Healthy",
    fallbackHint: null,
  });
  assert.equal(
    voiceRowSummary({ ready: true, voices: ["eponine", "alba"], default_voice: "eponine" }, "alba", true, 1.0),
    "Local · Alba",
  );

  const offline = voiceStatus({
    ready: false,
    voices: [],
    default_voice: "eponine",
  });
  assert.deepEqual(offline, {
    kind: "local",
    healthy: false,
    source: "Local",
    label: "Local voice models · Offline",
    fallbackHint: "Local voice models are offline — using browser speech.",
  });
  assert.equal(
    voiceRowSummary({ ready: false, voices: [], default_voice: "eponine" }, "eponine", true, 1.0),
    "Local · Offline",
  );
});

test("hosted voice service labels status and summary as Hosted", () => {
  const healthy = voiceStatus({
    kind: "hosted",
    ready: true,
    voices: ["nova", "alloy"],
    default_voice: "nova",
  });
  assert.deepEqual(healthy, {
    kind: "hosted",
    healthy: true,
    source: "Hosted",
    label: "Hosted voice · Healthy",
    fallbackHint: null,
  });
  assert.equal(
    voiceRowSummary({ kind: "hosted", ready: true, voices: ["nova"], default_voice: "nova" }, "", true, 1.0),
    "Hosted · Nova",
  );

  const offline = voiceStatus({
    kind: "hosted",
    ready: false,
    voices: [],
    default_voice: "nova",
  });
  assert.deepEqual(offline, {
    kind: "hosted",
    healthy: false,
    source: "Hosted",
    label: "Hosted voice · Offline",
    fallbackHint: "Hosted voice is offline — using browser speech.",
  });
  assert.equal(
    voiceRowSummary({ kind: "hosted", ready: false, voices: [], default_voice: "nova" }, "nova", false, 1.0),
    "Hosted · Offline",
  );
});

test("ready without any voices is treated as unhealthy", () => {
  const empty = voiceStatus({ kind: "local", ready: true, voices: [], default_voice: "eponine" });
  assert.equal(empty?.healthy, false);
  assert.equal(activeServiceVoice({ ready: true, voices: [], default_voice: "eponine" }, "eponine"), "");
  assert.equal(formatVoiceName("custom_voice-one"), "Custom Voice One");
});
