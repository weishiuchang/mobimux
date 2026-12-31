// Jarvis's history in words.
import type { JarvisNote } from "./types.js";

const DID: Record<string, string> = {
  stop: "Took it as “stop”",
  interrupt: "Stopped the agent",
  send_prompt: "Sent it to the agent",
  steer: "Sent it to the agent, which was working",
  none: "Answered without the agent",
  ignore: "Took it as talk in the room, and did nothing",
  sleep: "Took it as goodbye",
  check_in: "Was not sure it was for Jarvis, and asked",
  answer_dialog: "Answered the agent's question",
  dialog_next: "Went to the agent's next question",
  dialog_back: "Went back a question",
  dialog_cancel: "Closed the agent's question",
  clock: "Took it as about alarms or timers",
};

const IGNORED: Record<string, string> = {
  over_speech: "ignored: Jarvis was speaking, and it held no stop or wake phrase",
  echo: "ignored: taken for Jarvis's own voice",
  busy: "ignored: a single word while Jarvis was thinking",
};

const PLAIN: Record<string, string> = {
  started: "Jarvis turned on",
  ended: "Jarvis turned off",
  standby: "Back to waiting for the wake phrase",
  sound_media: "Sound: as for music",
  sound_call: "Sound: as for a call, on this device",
  tap_stop: "You tapped Stop",
  tap_mute: "You tapped Mute",
  tap_unmute: "You tapped Unmute",
  went_wrong: "You tapped “That went wrong”",
};

/** One line telling what a note says. */
export function noteText(note: JarvisNote): string {
  const why = note.why ?? "";
  const words = note.text ? `“${note.text}”` : "";
  switch (note.kind) {
    case "woke":
      return `Heard ${words} and woke up`;
    case "cut":
      return `Heard ${words} and went quiet`;
    case "heard":
      return `Heard ${words}`;
    case "ignored":
      return words ? `Heard ${words}, ${IGNORED[why] ?? "ignored"}` : "Heard a sound with no words in it";
    case "said":
      return why === "cut" ? `Began to say ${words}` : `Said ${words}`;
    case "did":
      if (why === "switch_session") return `Asked to switch to ${words}`;
      if (why === "start_session") return `Asked to start ${words}`;
      if (why === "board") return `Moved the board: ${words}`;
      return DID[why] ?? why;
    default:
      return PLAIN[note.kind] ?? note.kind;
  }
}
