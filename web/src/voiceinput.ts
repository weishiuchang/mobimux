import type { Dialog } from "./types.js";

const NUMBERS = ["zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine"];
const ORDINALS = ["", "first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth"];

const words = (s: string) =>
  s
    .toLowerCase()
    .replace(/['’]/g, "")
    .replace(/[^\p{L}\p{N}\s]/gu, " ")
    .split(/\s+/)
    .filter(Boolean);

/** Matches an option by ordinal, label, or the concise yes/always/no voice commands. */
export function optionSaid(said: string, options: Dialog["options"]): number | null {
  const heard = words(said);
  for (const w of heard) {
    const n = /^\d+$/.test(w) ? Number(w) : Math.max(NUMBERS.indexOf(w), ORDINALS.indexOf(w));
    if (n > 0 && options.some((o) => o.n === n)) return n;
  }
  const phrase = heard.join(" ");
  if (!phrase) return null;
  const label = (o: Dialog["options"][number]) => words(o.label).join(" ");
  if (/\balways\b/.test(phrase)) {
    const hit = options.find((o) => /always|dont ask/.test(label(o)));
    if (hit) return hit.n;
  }
  if (/\b(no|deny|denied)\b/.test(phrase)) {
    const hit = options.find((o) => /^(no|deny|denied)\b/.test(label(o)));
    if (hit) return hit.n;
  }
  if (/\byes\b/.test(phrase)) {
    const hit = options.find((o) => /^yes\b/.test(label(o)));
    if (hit) return hit.n;
  }
  const hit = options.find((o) => {
    const named = label(o);
    return named === phrase || named.startsWith(`${phrase} `) || phrase.startsWith(`${named} `);
  });
  return hit?.n ?? null;
}

const HANDS_FREE_MARK =
  "[Hands-free voice] Reply briefly in 1–3 spoken sentences, with no code blocks, paths, hashes, or tables unless asked.\n\n";

const STOP_HANDS_FREE = new Set([
  "stop hands free",
  "exit hands free",
  "end hands free",
  "turn off hands free",
  "disable hands free",
  "close hands free",
  "cancel hands free",
  "hands free off",
]);

/** Whether a spoken utterance is an explicit voice command to turn hands-free mode off. */
export function isStopHandsFree(said: string): boolean {
  return STOP_HANDS_FREE.has(words(said).join(" "));
}

const STOP_HANDS_FREE_TOKENS = [...STOP_HANDS_FREE].map((p) => p.split(" "));

const BARGE_IN_PHRASE_TOKENS = [
  "stop talking",
  "stop reading",
  "stop speaking",
  "stop agent",
  "stop working",
  "be quiet",
  "shut up",
  "hold on",
  "wait a second",
  "hey stop",
  "please stop",
  "stop stop",
  "never mind",
  "cancel that",
].map((p) => p.split(" "));

const BARGE_IN_WORDS = new Set(["stop", "cancel", "quiet", "silence", "abort", "halt", "hush"]);
const NEGATIONS = new Set(["dont", "not", "never", "wont"]);

function endsWithTokens(haystack: string[], needle: string[]): number {
  const start = haystack.length - needle.length;
  if (start < 0) return -1;
  for (let i = 0; i < needle.length; i++) {
    if (haystack[start + i] !== needle[i]) return -1;
  }
  return start;
}

function containsTokens(haystack: string[], needle: string[]): boolean {
  if (!needle.length || needle.length > haystack.length) return false;
  outer: for (let i = 0; i <= haystack.length - needle.length; i++) {
    for (let j = 0; j < needle.length; j++) {
      if (haystack[i + j] !== needle[j]) continue outer;
    }
    return true;
  }
  return false;
}

/** Checks whether interim speech heard while reading aloud or waiting for an agent should exit
 * hands-free ("exit") or interrupt playback/work and listen ("stop"). Ignores words/phrases that
 * appear as whole token sequences in `spoken` (speaker-echo guard) and negated phrases like
 * "don't stop" or "don't stop talking". */
export function bargeInAction(heard: string, spoken: string): "exit" | "stop" | null {
  const heardWords = words(heard);
  if (!heardWords.length) return null;
  const spokenWordList = words(spoken);
  const spokenWords = new Set(spokenWordList);

  const matchEndPhrase = (phrases: string[][]): "matched" | "negated" | null => {
    for (const phrase of phrases) {
      const idx = endsWithTokens(heardWords, phrase);
      if (idx < 0) continue;
      if (idx > 0 && NEGATIONS.has(heardWords[idx - 1])) return "negated";
      if (!containsTokens(spokenWordList, phrase)) return "matched";
    }
    return null;
  };

  const exitMatch = matchEndPhrase(STOP_HANDS_FREE_TOKENS);
  if (exitMatch === "matched") return "exit";
  if (exitMatch === "negated") return null;

  const stopMatch = matchEndPhrase(BARGE_IN_PHRASE_TOKENS);
  if (stopMatch === "matched") return "stop";
  if (stopMatch === "negated") return null;

  // Inspect only the tail (last 3 words) so batched speaker bleed right after "stop" still matches
  // immediately without matching stale words earlier in an utterance.
  const start = Math.max(0, heardWords.length - 3);
  for (let i = heardWords.length - 1; i >= start; i--) {
    const w = heardWords[i];
    if (!BARGE_IN_WORDS.has(w)) continue;
    if (spokenWords.has(w)) continue;
    if (i > 0 && NEGATIONS.has(heardWords[i - 1])) continue;
    return "stop";
  }
  return null;
}

/** Prefixes a spoken hands-free prompt so the agent keeps its reply concise and easy to listen to. */
export function asHandsFreePrompt(text: string): string {
  return `${HANDS_FREE_MARK}${text}`;
}

/** Strips the hands-free prefix from a sent prompt for chat display, copying and editing. */
export function splitHandsFreePrompt(prompt: string): { text: string; handsFree: boolean } {
  if (!prompt.startsWith(HANDS_FREE_MARK)) return { text: prompt, handsFree: false };
  return { text: prompt.slice(HANDS_FREE_MARK.length), handsFree: true };
}

/** Short permission language; other questions keep their wording and every option. */
export function voiceQuestion(dialog: Dialog): string {
  const labels = dialog.options.map((o) => words(o.label).join(" "));
  const approval = labels.some((l) => /^yes\b/.test(l)) && labels.some((l) => /^(no|deny)\b/.test(l));
  const question = dialog.question.trim() || "The agent is asking";
  if (approval && /permission|approve|allow|proceed|command|tool/i.test(question)) {
    const action = question.split(/\n+/).filter((l) => l.trim()).slice(0, 2).join(" ").slice(0, 240);
    return `${action} Approve or deny?`;
  }
  const options = dialog.options.map((o) => `${o.n}: ${o.label}.`).join(" ");
  return `${question} ${options}`;
}
