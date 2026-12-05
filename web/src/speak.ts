// Reading a reply aloud with the phone's own voice (the browser's speech synthesis): nothing leaves
// the phone and nothing is paid for. Code blocks are named, not read out; one reply at a time.

/** Chrome on Android stops long utterances, so text is spoken in pieces of about this length. */
const PIECE = 220;

let current: (() => void) | null = null;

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

/** Stops whatever is being read. */
export function stopSpeaking() {
  const stop = current;
  current = null;
  speechSynthesis.cancel();
  stop?.();
}

/** Reads `text` aloud, stopping anything else first. `ended` runs when it finishes or is stopped. */
export function speak(text: string, ended: () => void) {
  stopSpeaking();
  const queue = pieces(text);
  if (!queue.length) return ended();
  let done = false;
  const finish = () => {
    if (done) return;
    done = true;
    if (current === finish) current = null;
    ended();
  };
  current = finish;
  queue.forEach((piece, i) => {
    const u = new SpeechSynthesisUtterance(piece);
    u.lang = document.documentElement.lang || navigator.language;
    if (i === queue.length - 1) u.onend = finish;
    u.onerror = finish;
    speechSynthesis.speak(u);
  });
}
