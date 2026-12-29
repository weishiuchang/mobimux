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

export interface SpeechSegment {
  text: string;
  isFinal: boolean;
}

/** Listens continuously until `stop()` or `cancel()`, reporting each recognized segment (`text` and
 * `isFinal`) to `onSegments`, and calling `done` once stopped with a problem to show if any.
 * `cancel()` aborts immediately and suppresses any trailing final result the browser would
 * otherwise flush after `stop()`. */
export function listen(
  onSegments: (segments: readonly SpeechSegment[]) => void,
  done: (problem: string | null) => void,
): { stop(): void; cancel(): void } {
  const R = recognitionClass();
  if (!R) {
    done("This browser has no speech to text.");
    return { stop() {}, cancel() {} };
  }
  const r = new R();
  r.lang = navigator.language;
  r.continuous = true;
  r.interimResults = true;
  let problem: string | null = null;
  let finished = false;
  const segments: SpeechSegment[] = [];
  const finish = (p: string | null) => {
    if (finished) return;
    finished = true;
    done(p);
  };
  r.onresult = (e) => {
    if (finished) return;
    const segStart = Math.min(e.resultIndex, segments.length);
    segments.length = e.results.length;
    for (let i = segStart; i < e.results.length; i++) {
      segments[i] = { text: e.results[i][0].transcript, isFinal: e.results[i].isFinal };
    }
    onSegments(segments);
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
