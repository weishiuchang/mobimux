import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { splitVoicePrompt, voiceBadgeLabel, type VoicePromptMeta } from "./voiceprompt.js";

const PREFIX = "[Voice prompt · speaker confidence: ";

function parsed(header: string, text = "What is on my calendar?") {
  return splitVoicePrompt(`${PREFIX}${header}]\n\n${text}`);
}

describe("splitVoicePrompt", () => {
  it("leaves ordinary prompts and near-miss prefixes byte-for-byte unchanged", () => {
    const prompts = [
      "Tell me about the weather.",
      ` ${PREFIX}88% (high)]\n\nNot at the start`,
      `[Voice prompt - speaker confidence: 88% (high)]\n\nWrong separator`,
      `${PREFIX}88% (high)]\nOnly one newline`,
      `${PREFIX}88% (high)\n\nNo closing bracket`,
      `[voice prompt · speaker confidence: 88% (high)]\n\nWrong case`,
    ];
    for (const prompt of prompts) assert.deepEqual(splitVoicePrompt(prompt), { text: prompt, voice: null });
  });

  it("parses a high-confidence header and removes all header boilerplate", () => {
    assert.deepEqual(parsed("88% (high)", "First line\n\nSecond line"), {
      text: "First line\n\nSecond line",
      voice: {
        status: "high",
        confidence: 88,
        note: null,
        rawHeader: `${PREFIX}88% (high)]`,
      },
    });
  });

  it("parses medium and low matches with their notes", () => {
    assert.deepEqual(parsed("56% (medium) — Different microphone").voice, {
      status: "medium",
      confidence: 56,
      note: "Different microphone",
      rawHeader: `${PREFIX}56% (medium) — Different microphone]`,
    });
    assert.equal(parsed("56% (medium) — Different microphone").text, "What is on my calendar?");
    assert.deepEqual(parsed("22% (low) — Possible impersonation · re-record").voice, {
      status: "low",
      confidence: 22,
      note: "Possible impersonation · re-record",
      rawHeader: `${PREFIX}22% (low) — Possible impersonation · re-record]`,
    });
  });

  it("parses uncertain and unavailable results with or without notes", () => {
    for (const status of ["uncertain", "unavailable"] as const) {
      assert.deepEqual(parsed(status).voice, {
        status,
        confidence: null,
        note: null,
        rawHeader: `${PREFIX}${status}]`,
      });
      assert.deepEqual(parsed(`${status} — Too short — speak longer`, "").voice, {
        status,
        confidence: null,
        note: "Too short — speak longer",
        rawHeader: `${PREFIX}${status} — Too short — speak longer]`,
      });
    }
  });

  it("accepts boundary percentages and an empty clean prompt", () => {
    assert.equal(parsed("0% (low)", "").voice?.confidence, 0);
    assert.equal(parsed("0% (low)", "").text, "");
    assert.equal(parsed("100% (high)", "").voice?.confidence, 100);
  });

  it("rejects malformed confidence values, statuses, and trailing text", () => {
    const malformed = [
      "101% (high)",
      "-1% (low)",
      "88.5% (high)",
      "88%(high)",
      "88% (very-high)",
      "high",
      "88% (high) trailing",
      "uncertain trailing",
      "UNAVAILABLE",
    ];
    for (const header of malformed) {
      const prompt = `${PREFIX}${header}]\n\nDo not strip this`;
      assert.deepEqual(splitVoicePrompt(prompt), { text: prompt, voice: null });
    }
  });
});

describe("voiceBadgeLabel", () => {
  const meta = (status: VoicePromptMeta["status"], confidence: number | null): VoicePromptMeta => ({
    status,
    confidence,
    note: null,
    rawHeader: "",
  });

  it("labels every verification state compactly", () => {
    assert.equal(voiceBadgeLabel(meta("high", 88)), "88%");
    assert.equal(voiceBadgeLabel(meta("medium", 56)), "56%");
    assert.equal(voiceBadgeLabel(meta("low", 22)), "22% · unverified");
    assert.equal(voiceBadgeLabel(meta("uncertain", null)), "uncertain");
    assert.equal(voiceBadgeLabel(meta("unavailable", null)), "verification offline");
  });
});
