// Reading a reply aloud with the phone's own voice (the browser's speech synthesis): nothing leaves
// the phone and nothing is paid for. Code blocks are named, not read out; one reply at a time.

/** Chrome on Android stops long utterances, so text is spoken in pieces of about this length. */
const PIECE = 220;

let current: ((problem: string | null) => void) | null = null;
/** When speech was last cancelled (`performance.now()`). */
let cancelled = -Infinity;

function cancel() {
  speechSynthesis.cancel();
  cancelled = performance.now();
}

export const canSpeak = () => "speechSynthesis" in window;

/** What of a rendered reply is worth hearing: its text, with code blocks and pictures named. */
export function speakable(rendered: HTMLElement): string {
  const copy = rendered.cloneNode(true) as HTMLElement;
  for (const el of copy.querySelectorAll(".zwrap, pre")) el.replaceWith(el.querySelector("table") ? " (a table) " : " (a code block) ");
  for (const el of copy.querySelectorAll("img")) el.replaceWith(" (a picture) ");
  for (const el of copy.querySelectorAll("p, li, h1, h2, h3, h4, tr, blockquote")) el.append(". ");
  return (copy.textContent ?? "").replace(/\s+/g, " ").replace(/(\.\s*){2,}/g, ". ").trim();
}

/** Splits text into pieces at sentence ends (or spaces), each at most about `PIECE` long. */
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

/** How long to wait after stopping speech before speaking again: desktop browsers drop an
 * utterance queued straight after `cancel()`. */
const AFTER_CANCEL_MS = 250;
/** How long speech may take to start before it is tried once more, then given up. */
const START_MS = 3000;

/** Why speaking failed, in words for the user, or null when it was only stopped. */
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

/** Stops whatever is being read. */
export function stopSpeaking() {
  const stop = current;
  current = null;
  cancel();
  stop?.(null);
}

/** Reads `text` aloud, stopping anything else first. `ended` runs when it finishes or is stopped,
 * with a problem to show if it failed. */
export function speak(text: string, ended: (problem: string | null) => void) {
  // Cancelled only when something is being read, so a reply read from silence starts at once.
  if (current || speechSynthesis.speaking || speechSynthesis.pending) stopSpeaking();
  const queue = pieces(text);
  if (!queue.length) return ended(null);
  let done = false;
  let timer = 0;
  const finish = (problem: string | null) => {
    if (done) return;
    done = true;
    clearTimeout(timer);
    if (current === finish) current = null;
    ended(problem);
  };
  current = finish;
  let started = false;
  const start = (tries: number) => {
    if (current !== finish) return;
    // A desktop browser can be left paused (a tab put in the background): speaking then waits.
    speechSynthesis.resume();
    queue.forEach((piece, i) => {
      const u = new SpeechSynthesisUtterance(piece);
      u.lang = document.documentElement.lang || navigator.language;
      u.onstart = () => (started = true);
      if (i === queue.length - 1) u.onend = () => finish(null);
      u.onerror = (e) => {
        if (current === finish) finish(trouble(e.error));
      };
      speechSynthesis.speak(u);
    });
    // Speech that never starts (queued in a stuck engine) is started again once, then reported.
    // Speaking counts as started: some browsers miss the start event after a cancel.
    timer = window.setTimeout(() => {
      if (started || speechSynthesis.speaking || current !== finish) return;
      cancel();
      if (tries) window.setTimeout(() => start(tries - 1), AFTER_CANCEL_MS);
      else finish("The browser's speech did not start. Check the computer's sound output, or reload the page.");
    }, START_MS);
  };
  window.setTimeout(() => start(1), Math.max(0, cancelled + AFTER_CANCEL_MS - performance.now()));
}
