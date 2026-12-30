import type { SpeakerStatus } from "./types.js";

const PREFIX = "[Voice prompt · speaker confidence: ";
const SUFFIX = "]\n\n";

export interface VoicePromptMeta {
  status: SpeakerStatus;
  confidence: number | null;
  note: string | null;
  rawHeader: string;
}

/** Removes the server's speaker-verification header, leaving only the words the speaker said. */
export function splitVoicePrompt(prompt: string): { text: string; voice: VoicePromptMeta | null } {
  const plain = { text: prompt, voice: null };
  if (!prompt.startsWith(PREFIX)) return plain;
  const end = prompt.indexOf(SUFFIX, PREFIX.length);
  if (end < 0) return plain;

  const header = prompt.slice(PREFIX.length, end);
  const match = /^(?:(\d{1,3})% \((high|medium|low)\)|(uncertain|unavailable))(?: — (.*))?$/.exec(header);
  if (!match) return plain;
  const confidence = match[1] === undefined ? null : Number(match[1]);
  if (confidence !== null && confidence > 100) return plain;
  const status = (match[2] ?? match[3]) as SpeakerStatus;
  return {
    text: prompt.slice(end + SUFFIX.length),
    voice: {
      status,
      confidence,
      note: match[4] ?? null,
      rawHeader: prompt.slice(0, end + 1),
    },
  };
}

export function voiceBadgeLabel(v: VoicePromptMeta): string {
  switch (v.status) {
    case "high":
    case "medium":
      return `${v.confidence}%`;
    case "low":
      return `${v.confidence}% · unverified`;
    case "uncertain":
      return "uncertain";
    case "unavailable":
      return "verification offline";
  }
}
