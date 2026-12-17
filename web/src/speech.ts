// Speaking a prompt: the browser's own speech recognition (Chrome's, which may send the audio to
// Google to transcribe) types into the composer as the user talks.

/** The parts of the Web Speech API used here; TypeScript's DOM types do not include it. */
interface Recognition {
  lang: string;
  continuous: boolean;
  interimResults: boolean;
  onresult: ((e: { resultIndex: number; results: ArrayLike<{ isFinal: boolean; 0: { transcript: string } }> }) => void) | null;
  onerror: ((e: { error: string }) => void) | null;
  onend: (() => void) | null;
  start(): void;
  stop(): void;
  abort(): void;
}
type RecognitionClass = new () => Recognition;

function recognitionClass(): RecognitionClass | null {
  const w = window as unknown as { SpeechRecognition?: RecognitionClass; webkitSpeechRecognition?: RecognitionClass };
  return w.SpeechRecognition ?? w.webkitSpeechRecognition ?? null;
}

export function canListen(): boolean {
  return recognitionClass() !== null;
}

/** Where a Mac also has to let Chrome use the microphone, when this is a Mac. */
function macNote(): string {
  return /Macintosh|Mac OS X/.test(navigator.userAgent)
    ? " On a Mac, also allow the browser in System Settings, Privacy & Security, Microphone, then restart it."
    : "";
}

/** Why listening stopped, in words for the user, or null for no trouble. */
function trouble(error: string): string | null {
  const phone = matchMedia("(pointer: coarse)").matches;
  switch (error) {
    case "not-allowed":
    case "service-not-allowed":
      return phone
        ? "The microphone is blocked for this site. In Chrome, tap the icon left of the address, then Permissions, then Microphone."
        : `The microphone is blocked for this site. In Chrome, click the icon left of the address, then Site settings, and allow Microphone.${macNote()}`;
    case "audio-capture":
      return `No microphone could be used.${macNote()}`;
    case "network":
      return "Speech to text needs the internet.";
    case "no-speech":
    case "aborted":
      return null;
    default:
      return `Speech to text stopped: ${error}`;
  }
}

/** Listens until `stop()` (or, with `once`, the first pause), calling `text` with what was said
 * so far (`said`: all results, or only the active `resultIndex` segment when `latestOnly` is set;
 * `latest`: only the results from `event.resultIndex` onward so continuous callers never
 * re-evaluate older finalized segments), and `done` once it stops, with a problem to show if any.
 * `cancel()` aborts immediately and suppresses any trailing final result the browser would
 * otherwise flush after `stop()`. */
export function listen(
  text: (said: string, latest: string) => void,
  done: (problem: string | null) => void,
  opts: { once?: boolean; latestOnly?: boolean } = {},
): { stop(): void; cancel(): void } {
  const R = recognitionClass();
  if (!R) {
    done("This browser has no speech to text.");
    return { stop() {}, cancel() {} };
  }
  const r = new R();
  r.lang = navigator.language;
  r.continuous = !opts.once;
  r.interimResults = true;
  let problem: string | null = null;
  let finished = false;
  let finalPrefix = "";
  let finalCount = 0;
  const finish = (p: string | null) => {
    if (finished) return;
    finished = true;
    done(p);
  };
  r.onresult = (e) => {
    if (finished) return;
    let latest = "";
    for (let i = e.resultIndex; i < e.results.length; i++) {
      latest += e.results[i][0].transcript;
    }
    if (opts.latestOnly) {
      text(latest, latest);
      return;
    }
    // Cache finalized prefix so long dictations do not rescan every prior result on each interim word.
    if (e.resultIndex < finalCount) {
      finalPrefix = "";
      finalCount = 0;
    }
    while (finalCount < e.resultIndex && finalCount < e.results.length) {
      finalPrefix += e.results[finalCount][0].transcript;
      finalCount++;
    }
    text(finalPrefix + latest, latest);
  };
  r.onerror = (e) => {
    if (!finished) problem = trouble(e.error);
  };
  r.onend = () => finish(problem);
  try {
    r.start();
  } catch (e) {
    // Already listening elsewhere, or refused outright: say so rather than nothing.
    finish(`Speech to text could not start: ${e instanceof Error ? e.message : String(e)}`);
    return { stop() {}, cancel() {} };
  }
  return {
    stop: () => r.stop(),
    cancel: () => {
      if (finished) return;
      finished = true;
      r.onresult = null;
      r.onerror = null;
      r.onend = null;
      try {
        r.abort();
      } catch {
        r.stop();
      }
      done(null);
    },
  };
}
