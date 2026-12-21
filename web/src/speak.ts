// Browser speech: code and identifiers become listening-friendly language, with one reader at a
// time. No audio or transcript is sent anywhere by this module.

const PIECE = 220;
const BETWEEN_PIECES_MS = 20;
const AFTER_CANCEL_MS = 250;
const START_MS = 3000;
const MAX_QUEUED_PIECES = 200;
const RATE_KEY = "mobimux.voiceRate";

let current: ((problem: string | null, wasCancelled: boolean) => void) | null = null;
let cancelled = -Infinity;

function cancel() {
  speechSynthesis.cancel();
  cancelled = performance.now();
}

export const canSpeak = () => "speechSynthesis" in window;

export function voiceRate(): number {
  const rate = Number(localStorage.getItem(RATE_KEY) ?? "1");
  return Number.isFinite(rate) ? Math.min(1.6, Math.max(0.6, rate)) : 1;
}

export function setVoiceRate(rate: number) {
  localStorage.setItem(RATE_KEY, String(Math.min(1.6, Math.max(0.6, rate))));
}

/** What of a rendered reply is worth hearing: its text, with code blocks and pictures named. */
export function speakable(rendered: HTMLElement): string {
  const copy = rendered.cloneNode(true) as HTMLElement;
  for (const el of copy.querySelectorAll(".zwrap, pre, .math-display")) {
    el.replaceWith(
      el.querySelector("table")
        ? " (look at the table on screen) "
        : el.classList.contains("math-display") || el.querySelector(".math-block")
          ? " (look at the formula on screen) "
          : " (look at the code block on screen) ",
    );
  }
  for (const el of copy.querySelectorAll("img")) el.replaceWith(" (a picture) ");
  for (const el of copy.querySelectorAll("p, li, h1, h2, h3, h4, tr, blockquote")) el.append(". ");
  return (copy.textContent ?? "")
    .replace(/\s+/g, " ")
    .replace(/([?!;:])\s*\./g, "$1")
    .replace(/(\.\s*){2,}/g, ". ")
    .trim();
}

const SMALL_NUMBERS = ["zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven", "twelve", "thirteen", "fourteen", "fifteen", "sixteen", "seventeen", "eighteen", "nineteen"];
const TENS = ["", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety"];

function numberWords(n: number): string {
  if (n < 20) return SMALL_NUMBERS[n];
  if (n < 100) return `${TENS[Math.floor(n / 10)]}${n % 10 ? ` ${SMALL_NUMBERS[n % 10]}` : ""}`;
  if (n < 1000) return `${SMALL_NUMBERS[Math.floor(n / 100)]} hundred${n % 100 ? ` ${numberWords(n % 100)}` : ""}`;
  if (n < 1_000_000) return `${numberWords(Math.floor(n / 1000))} thousand${n % 1000 ? ` ${numberWords(n % 1000)}` : ""}`;
  return String(n).split("").map((digit) => SMALL_NUMBERS[Number(digit)]).join(" ");
}

/** Normalizes technical text without attempting to read source, paths or opaque ids aloud. */
export function pronounce(text: string): string {
  return text
    .replace(/```[\s\S]*?```/g, " look at the code block on screen ")
    .replace(/\bPR\s*#\s*(\d+)\b/gi, (_, n: string) => ` pull request ${numberWords(Number(n))} `)
    .replace(/\b[0-9a-f]{8}-[0-9a-f]{4}-[1-5][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}\b/gi, " ")
    .replace(/\b(?:toolu|call|tool)_[\w-]+\b/g, " ")
    .replace(/\b[0-9a-f]{7,40}\b/gi, " ")
    .replace(/https?:\/\/\S+/g, " web address ")
    .replace(/(?:~|\/)[\w.~+-]*(?:\/[\w.~+-]+)+/g, " path on screen ")
    .replace(/(?:\b[\w.-]+\/){2,}[\w.-]+|\b[\w.-]+\/[\w.-]+\.[A-Za-z0-9]{1,6}\b/g, " path on screen ")
    .replace(/`[^`\n]+`/g, " code on screen ")
    .replace(/\b([A-Za-z]+)\/([A-Za-z]+)\b/g, "$1 or $2")
    .replace(/(?:^|\s)--([A-Za-z][\w-]*)/g, (_, flag: string) => ` ${flag.replaceAll("-", " ")}`)
    .replace(/\b([A-Za-z]+(?:_[A-Za-z0-9]+)+)\b/g, (_, name: string) => name.replaceAll("_", " "))
    .replace(/\s*[—–]\s*/g, ", ")
    .replace(/[→⇒]/g, " to ")
    .replace(/↔/g, " and ")
    .replace(/!=/g, " not equal to ")
    .replace(/>=/g, " at least ")
    .replace(/<=/g, " at most ")
    .replace(/\b\d+\b/g, (n) => numberWords(Number(n)))
    .replace(/&/g, " and ")
    .replace(/%/g, " percent ")
    .replace(/[\[\]{}|\\~^*#<>`]/g, " ")
    .replace(/\(\s*\)/g, " ")
    .replace(/\s+/g, " ")
    .replace(/([?!;:])\s*\./g, "$1")
    .replace(/,\s*\./g, ".")
    .replace(/(\.\s*){2,}/g, ". ")
    .trim();
}

function pieces(text: string): string[] {
  const out: string[] = [];
  let rest = text;
  while (rest.length > PIECE) {
    const window = rest.slice(0, PIECE);
    let cut = Math.max(window.lastIndexOf(". "), window.lastIndexOf("? "), window.lastIndexOf("! "));
    if (cut < PIECE / 3) cut = window.lastIndexOf(" ");
    if (cut <= 0) cut = PIECE - 1;
    out.push(rest.slice(0, cut + 1).trim());
    rest = rest.slice(cut + 1);
  }
  if (rest.trim()) out.push(rest.trim());
  return out;
}

function trouble(error: string): string | null {
  switch (error) {
    case "interrupted":
    case "canceled":
      return null;
    case "not-allowed":
      return "The browser lets a page speak only after it is tapped or clicked: tap the page, then try again.";
    case "audio-busy":
    case "audio-hardware":
      return "No sound output could be used for speaking.";
    case "synthesis-unavailable":
    case "synthesis-failed":
    case "voice-unavailable":
    case "language-unavailable":
      return "This browser has no voice to read with.";
    default:
      return `Reading aloud stopped: ${error}`;
  }
}

export function stopSpeaking() {
  const stop = current;
  current = null;
  if (stop || ("speechSynthesis" in window && (speechSynthesis.speaking || speechSynthesis.pending))) {
    cancel();
  }
  stop?.(null, true);
}

export interface SpeechQueue {
  /** Appends text to the playback queue without interrupting speech already playing. Returns false
   * if the text had nothing speakable. */
  push(text: string): boolean;
  /** Whether this queue is currently speaking or scheduled to speak. */
  readonly active: boolean;
  /** Cancels playback immediately and discards any queued pieces. */
  cancel(): void;
}

/** Incremental speech queue: speaks sentence-sized pieces one at a time and lets callers append
 * newly arrived reply blocks without cancelling playback already under way. Shares the single-reader
 * slot with `speak()` so only one reader runs at a time. */
export function speechQueue(
  opts: {
    onStart?: () => void;
    onPiece?: (piece: string) => void;
    onDone?: (problem: string | null, wasCancelled: boolean) => void;
  } = {},
): SpeechQueue {
  let queue: string[] = [];
  let index = 0;
  let playing = false;
  let started = false;
  let timer = 0;
  let pause = 0;

  const finish = (problem: string | null, wasCancelled = false) => {
    if (!playing) return;
    playing = false;
    clearTimeout(timer);
    clearTimeout(pause);
    timer = 0;
    pause = 0;
    queue = [];
    index = 0;
    if (current === finish) current = null;
    opts.onDone?.(problem, wasCancelled);
  };

  const start = (tries: number) => {
    if (current !== finish || !playing) return;
    if (document.visibilityState !== "visible") return finish(null, true);
    speechSynthesis.resume();
    const next = () => {
      if (current !== finish || !playing) return;
      if (document.visibilityState !== "visible") return finish(null, true);
      if (index >= queue.length) return finish(null, false);
      const piece = queue[index];
      opts.onPiece?.(piece);
      const u = new SpeechSynthesisUtterance(piece);
      u.lang = navigator.language || document.documentElement.lang;
      u.rate = voiceRate();
      u.onstart = () => {
        if (!started) {
          started = true;
          opts.onStart?.();
        }
      };
      u.onend = () => {
        if (current !== finish || !playing) return;
        index++;
        if (index >= queue.length) finish(null, false);
        else {
          if (index >= 32) {
            queue = queue.slice(index);
            index = 0;
          }
          pause = window.setTimeout(next, BETWEEN_PIECES_MS);
        }
      };
      u.onerror = (e) => {
        if (current === finish && playing) finish(trouble(e.error), false);
      };
      speechSynthesis.speak(u);
    };
    next();
    timer = window.setTimeout(() => {
      if (started || speechSynthesis.speaking || current !== finish || !playing) return;
      cancel();
      if (tries) pause = window.setTimeout(() => start(tries - 1), AFTER_CANCEL_MS);
      else finish("The browser's speech did not start. Check the computer's sound output, or reload the page.", false);
    }, START_MS);
  };

  return {
    push(text: string): boolean {
      const more = pieces(pronounce(text));
      if (!more.length) return false;
      if (playing && current === finish) {
        // Drop already-finished pieces before capping so long hands-free sessions stay bounded.
        if (index > 0) {
          queue = queue.slice(index);
          index = 0;
        }
        const room = Math.max(0, MAX_QUEUED_PIECES - queue.length);
        if (room > 0) queue.push(...more.slice(0, room));
        return true;
      }
      if (current || speechSynthesis.speaking || speechSynthesis.pending) stopSpeaking();
      queue = more.slice(0, MAX_QUEUED_PIECES);
      index = 0;
      started = false;
      playing = true;
      current = finish;
      const delay = Math.max(0, cancelled + AFTER_CANCEL_MS - performance.now());
      if (delay === 0) start(1);
      else pause = window.setTimeout(() => start(1), delay);
      return true;
    },
    get active(): boolean {
      return playing && current === finish;
    },
    cancel() {
      if (current === finish) stopSpeaking();
      else if (playing) finish(null, true);
    },
  };
}

/** Speaks one sentence-sized piece at a time, with a short pause and the device voice/rate. */
export function speak(
  text: string,
  ended: (problem: string | null, wasCancelled?: boolean) => void,
  opts: { onStart?: () => void; onPiece?: (piece: string) => void } = {},
) {
  const q = speechQueue({ ...opts, onDone: ended });
  if (!q.push(text)) ended(null, false);
}

if (typeof document !== "undefined") {
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState !== "visible" && current) stopSpeaking();
  });
}
