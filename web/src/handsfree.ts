// Zero-tap hands-free for one chat: hear a prompt, send it after a pause, retell the next reply,
// and listen again. The controller replaces the composer only while it is on.

import { conn } from "./conn";
import { h, toast } from "./dom";
import { crossIcon, micIcon, speakerIcon, stopIcon } from "./icons";
import { speak, speechQueue, type SpeechQueue, stopSpeaking } from "./speak";
import { canListen, listen } from "./speech";
import { asHandsFreePrompt, bargeInAction, isStopHandsFree, optionSaid, voiceQuestion } from "./voiceinput";
import { HandsFreeChanges, ListenRearm } from "./handsfreechanges";
import type { Dialog } from "./types";
const CONNECTION_CUE_MS = 4000;
const CONNECTION_REPEAT_MS = 30000;
const REARM_MS = 300;
/** Silence after finalized / interim speech before submitting a hands-free prompt. */
const LISTEN_SILENCE_MS = 900;
const LISTEN_INTERIM_SILENCE_MS = 1250;
/** Brief pause after cancelling speech/barge-in STT so Android Chrome releases audio cleanly before opening STT. */
const BARGE_HANDOFF_MS = 250;
const AFTER_BARGE_MS = 150;

interface HandsFreeChat {
  /** Per-session, per-device persistence key. */
  storageKey: string;
  /** Shows this panel instead of the ordinary composer. */
  replaceComposer(on: boolean): void;
  state(): { state: string; dialog: Dialog | null };
  lastReply(): { index: number; text: string } | null;
  /** Whether a reply is being read by its own button. */
  reading(): boolean;
  send(text: string): void;
  answer(n: number, text?: string): void;
  nextQuestion(): void;
  /** Stops the current agent turn or dismisses its question. */
  stop(): void;
}

export function handsFree(chat: HandsFreeChat) {
  let on = false;
  let restored = false;
  let paused = false;
  let wake: { release(): Promise<void> } | null = null;
  let hearing: { stop(): void; cancel(): void } | null = null;
  let bargeHearing: { stop(): void; cancel(): void } | null = null;
  let queue: SpeechQueue | null = null;
  let listenSeq = 0;
  let bargeSeq = 0;
  let rearmTimer = 0;
  let bargeTimer = 0;
  let bargeHandoffTimer = 0;
  let connectionTimer = 0;
  let said = 0;
  let speaking = false;
  let lastSpoken = "";
  let lastSpokenIndex = -1;
  let queuedIndex = -1;
  let spokeInTurn = false;
  let prevPiece = "";
  let curPiece = "";
  let missed = false;
  let suppressNextRead = false;
  let lastConnectionCue = -Infinity;
  let offlineAt = 0;
  const pendingTools = new Set<string>();
  const rearm = new ListenRearm();
  const bargeRearm = new ListenRearm();
  const changes = new HandsFreeChanges(
    (read) => next_(read),
    (callback, delay) => window.setTimeout(callback, delay),
    (timer) => clearTimeout(timer),
  );

  const status = h("span", { class: "hands-status", "aria-live": "polite" });
  const heardText = h("div", { class: "hands-heard", "aria-live": "polite" });
  const spokenText = h("div", { class: "hands-spoken" });
  const again = h("button", { class: "hands-action", disabled: true, onclick: () => lastSpoken && say(lastSpoken, hear) }, speakerIcon(), "Say again");
  const stop = h("button", {
    class: "hands-action",
    onclick: () => {
      paused = true;
      lastSpokenIndex = Math.max(lastSpokenIndex, queuedIndex);
      quiet();
      chat.stop();
      show("Stopped. Tap Talk to continue.", true);
    },
  }, stopIcon(), "Stop / Cancel");
  const off = h("button", { class: "icon hands-off", title: "Turn hands-free off", "aria-label": "Turn hands-free off", onclick: () => set(false) }, crossIcon());
  const talk = h("button", { class: "hands-talk", hidden: true, onclick: () => resumeOrHear() }, "Talk");
  const bigMic = h("button", { class: "hands-mic", title: "Talk", "aria-label": "Talk", onclick: () => resumeOrHear() }, micIcon());
  const bar = h(
    "section",
    { class: "hands-panel", hidden: true, "aria-label": "Hands-free" },
    h("div", { class: "hands-top" }, h("b", null, "Hands-free"), status, off),
    h("div", { class: "hands-main" }, bigMic, h("div", { class: "hands-display" }, spokenText, heardText)),
    h("div", { class: "hands-controls" }, again, stop, talk),
  );

  function show(text: string, canTalk = false) {
    status.textContent = text;
    talk.hidden = !canTalk;
    again.disabled = !lastSpoken;
  }

  function stopBargeIn(): boolean {
    clearTimeout(bargeTimer);
    bargeTimer = 0;
    bargeSeq++;
    const had = bargeHearing !== null;
    bargeHearing?.cancel();
    bargeHearing = null;
    return had;
  }

  function clearBargeHandoff() {
    clearTimeout(bargeHandoffTimer);
    bargeHandoffTimer = 0;
  }

  function stopListening() {
    clearTimeout(rearmTimer);
    rearmTimer = 0;
    listenSeq++;
    hearing?.cancel();
    hearing = null;
    bigMic.classList.remove("on");
  }

  function scheduleAfterBarge(fn: () => void, delayMs: number) {
    clearBargeHandoff();
    bargeHandoffTimer = window.setTimeout(() => {
      bargeHandoffTimer = 0;
      if (!on || paused || restored || conn.locked || document.visibilityState !== "visible") return;
      fn();
    }, delayMs);
  }

  function quiet() {
    changes.clear();
    clearBargeHandoff();
    stopBargeIn();
    stopListening();
    said++;
    speaking = false;
    queue?.cancel();
    queue = null;
    queuedIndex = lastSpokenIndex;
    stopSpeaking();
  }

  function wakeLock() {
    const nav = navigator as Navigator & { wakeLock?: { request(type: "screen"): Promise<{ release(): Promise<void> }> } };
    nav.wakeLock?.request("screen").then(
      (lock) => (on ? (wake = lock) : void lock.release()),
      () => {},
    );
  }

  function set(next: boolean, remember = true) {
    if (next === on && !next) return;
    on = next;
    restored = false;
    paused = false;
    suppressNextRead = false;
    spokeInTurn = false;
    pendingTools.clear();
    rearm.reset();
    bargeRearm.reset();
    bar.hidden = !on;
    chat.replaceComposer(on);
    quiet();
    if (remember) localStorage.setItem(chat.storageKey, on ? "1" : "0");
    if (!on) {
      clearTimeout(connectionTimer);
      void wake?.release();
      wake = null;
      heardText.textContent = "";
      spokenText.textContent = "";
      lastSpoken = "";
      return;
    }
    const existing = chat.lastReply();
    if (existing && existing.index > lastSpokenIndex) lastSpokenIndex = existing.index;
    wakeLock();
    next_(false);
  }

  function restore() {
    if (localStorage.getItem(chat.storageKey) !== "1") return;
    on = restored = true;
    paused = false;
    bar.hidden = false;
    chat.replaceComposer(true);
    wakeLock();
    show("Tap the microphone to start", true);
  }

  function resumeOrHear() {
    if (!on) return;
    if (restored) {
      restored = false;
      paused = false;
      rearm.reset();
      // This tap unlocks browser speech after a reload before automatic listening begins.
      say("Hands-free on", () => next_(false), false);
    } else if (hearing || rearmTimer) {
      paused = true;
      quiet();
      show("Listening paused. Tap Talk to resume.", true);
    } else {
      paused = false;
      rearm.reset();
      lastSpokenIndex = Math.max(lastSpokenIndex, queuedIndex);
      quiet();
      hear();
    }
  }

  /** Best-effort concurrent STT while reading aloud or waiting for a working agent. Never breaks
   * TTS playback if the browser refuses mic access while audio is playing. */
  function watchBargeIn(mode: "speaking" | "working", spokenWindow: () => string) {
    if (!on || restored || paused || conn.locked || !canListen() || document.visibilityState !== "visible") return;
    stopBargeIn();
    bargeRearm.reset();
    const startWatch = () => {
      if (!on || restored || paused || conn.locked || document.visibilityState !== "visible") return;
      if (mode === "working" && chat.state().state !== "working") return;
      const mine = ++bargeSeq;
      const startedAt = performance.now();
      show(
        mode === "speaking"
          ? 'Reading aloud… (say "stop" to interrupt)'
          : 'Waiting for the agent… (say "stop" to interrupt)',
      );
      bargeHearing = listen(
        (_full, latest) => {
          if (mine !== bargeSeq || !on || paused || conn.locked) return;
          const act = bargeInAction(latest, spokenWindow());
          if (!act) return;
          if (act === "exit") {
            lastSpokenIndex = Math.max(lastSpokenIndex, queuedIndex);
            quiet();
            heardText.textContent = latest.trim();
            show("Turning hands-free off…");
            say("Hands-free off", () => {
              if (on) set(false);
            }, false);
            return;
          }
          // Barge-in "stop": interrupt TTS (and the working agent if a turn is still running) and start listening.
          const stillWorking = mode === "working" || chat.state().state === "working" || pendingTools.size > 0;
          lastSpokenIndex = Math.max(lastSpokenIndex, queuedIndex);
          quiet();
          heardText.textContent = latest.trim();
          rearm.reset();
          spokeInTurn = false;
          if (stillWorking) {
            suppressNextRead = true;
            chat.stop();
            show("Stopping agent… Listening…");
          } else {
            show("Stopped. Listening…");
          }
          scheduleAfterBarge(hear, BARGE_HANDOFF_MS);
        },
        (problem) => {
          if (mine !== bargeSeq) return;
          bargeHearing = null;
          if (!on || paused || conn.locked) return;
          if (problem) {
            // Do not interrupt TTS or spam toasts if the platform blocks concurrent STT during playback.
            show(mode === "speaking" ? "Reading aloud… (mic unavailable during audio)" : "Waiting for the agent…");
            return;
          }
          if (document.visibilityState === "visible" && bargeRearm.onEmptyEnd(performance.now() - startedAt)) {
            bargeTimer = window.setTimeout(() => {
              bargeTimer = 0;
              if (mine === bargeSeq) startWatch();
            }, REARM_MS);
            return;
          }
          show(mode === "speaking" ? "Reading aloud… (mic paused during audio)" : "Waiting for the agent…");
        },
        { once: false, latestOnly: true },
      );
    };
    startWatch();
  }

  function say(text: string, then: () => void, allowBargeIn = true) {
    if (!on || conn.locked || document.visibilityState !== "visible") {
      missed = true;
      return;
    }
    clearBargeHandoff();
    stopBargeIn();
    stopListening();
    const mine = ++said;
    speaking = true;
    lastSpoken = text;
    spokenText.textContent = text;
    show("Reading aloud…");
    let prevPiece = "";
    let curPiece = "";
    speak(
      text,
      (problem, wasCancelled) => {
        if (!on || mine !== said) return;
        speaking = false;
        const hadBarge = stopBargeIn();
        if (problem) show(problem, true);
        else if (chat.reading()) show("Tap Talk when reading finishes", true);
        else if (wasCancelled || document.visibilityState !== "visible") {
          if (document.visibilityState !== "visible") missed = true;
        } else if (hadBarge) scheduleAfterBarge(then, AFTER_BARGE_MS);
        else then();
      },
      allowBargeIn
        ? {
            onPiece: (piece) => {
              prevPiece = curPiece;
              curPiece = piece;
            },
            onStart: () => {
              if (!on || mine !== said || paused || conn.locked) return;
              watchBargeIn("speaking", () => `${prevPiece} ${curPiece}`);
            },
          }
        : {},
    );
  }

  /** Speaks a newly appended reply block immediately via the incremental queue, without waiting
   * for `idle`; mic re-opening waits until the turn settles and no tool calls remain pending. */
  function speakReply(index: number, text: string) {
    if (!on || restored || paused || conn.locked) return;
    if (document.visibilityState !== "visible") {
      missed = true;
      return;
    }
    if (suppressNextRead || index <= queuedIndex) return;
    const clean = text.trim();
    if (!clean) return;
    changes.clear();
    clearBargeHandoff();
    stopListening();
    queuedIndex = Math.max(queuedIndex, index);
    spokeInTurn = true;
    if (queue?.active) {
      lastSpoken = lastSpoken ? `${lastSpoken} ${clean}`.slice(-4000) : clean;
      spokenText.textContent = clean;
      queue.push(clean);
      return;
    }
    stopBargeIn();
    const mine = ++said;
    speaking = true;
    prevPiece = "";
    curPiece = "";
    lastSpoken = clean;
    spokenText.textContent = clean;
    show("Reading aloud…");
    const q = speechQueue({
      onPiece: (piece) => {
        prevPiece = curPiece;
        curPiece = piece;
      },
      onStart: () => {
        if (!on || mine !== said || paused || conn.locked) return;
        watchBargeIn("speaking", () => `${prevPiece} ${curPiece}`);
      },
      onDone: (problem, wasCancelled) => {
        if (!on || mine !== said) return;
        if (queue === q) queue = null;
        speaking = false;
        const hadBarge = stopBargeIn();
        if (problem) {
          show(problem, true);
          return;
        }
        if (chat.reading()) {
          show("Tap Talk when reading finishes", true);
          return;
        }
        if (wasCancelled || document.visibilityState !== "visible") {
          if (document.visibilityState !== "visible") missed = true;
          return;
        }
        lastSpokenIndex = Math.max(lastSpokenIndex, queuedIndex);
        const cur = chat.state();
        if (cur.dialog) {
          next_(true);
          return;
        }
        if (cur.state === "working" || pendingTools.size > 0) {
          show("Waiting for the agent…");
          watchBargeIn("working", () => "");
          return;
        }
        spokeInTurn = false;
        if (hadBarge) scheduleAfterBarge(hear, AFTER_BARGE_MS);
        else hear();
      },
    });
    queue = q;
    if (!q.push(clean)) {
      queue = null;
      speaking = false;
      lastSpokenIndex = Math.max(lastSpokenIndex, queuedIndex);
    }
  }

  function next_(read: boolean) {
    if (!on || restored || paused || conn.locked) return;
    if (document.visibilityState !== "visible") {
      missed = true;
      return;
    }
    const { state, dialog } = chat.state();
    if (dialog) {
      suppressNextRead = false;
      return say(voiceQuestion(dialog), hear);
    }
    if (state === "working") {
      // If the user already said "stop" and we are listening for their next prompt while the
      // interrupt settles, keep listening instead of restarting working-mode watch.
      if (suppressNextRead && (hearing || bargeHandoffTimer)) return;
      if (speaking || queue?.active) return;
      quiet();
      show("Waiting for the agent…");
      watchBargeIn("working", () => "");
      return;
    }
    if (suppressNextRead) {
      suppressNextRead = false;
      if (speaking || hearing || bargeHandoffTimer) return;
      return hear();
    }
    const reply = read ? chat.lastReply() : null;
    if (reply && reply.index > lastSpokenIndex) {
      queuedIndex = Math.max(queuedIndex, reply.index);
      say(reply.text, () => {
        lastSpokenIndex = Math.max(lastSpokenIndex, reply.index);
        hear();
      });
    } else {
      hear();
    }
  }

  function hear() {
    if (!on || restored || paused || conn.locked || hearing || document.visibilityState !== "visible") return;
    // If working-mode barge-in STT is still open, cancel it and hand off after a short pause so
    // two recognizers never overlap.
    if (stopBargeIn()) {
      scheduleAfterBarge(hear, AFTER_BARGE_MS);
      return;
    }
    clearTimeout(rearmTimer);
    rearmTimer = 0;
    const mine = ++listenSeq;
    const startedAt = performance.now();
    heardText.textContent = "";
    show("Listening…");
    bigMic.classList.add("on");
    let text = "";
    hearing = listen(
      (s) => {
        if (mine !== listenSeq) return;
        text = s;
        heardText.textContent = s;
        show(`Heard: ${s}`);
      },
      (problem) => {
        if (mine !== listenSeq) return;
        hearing = null;
        if (!on || paused) {
          bigMic.classList.remove("on");
          return;
        }
        if (problem) {
          bigMic.classList.remove("on");
          toast(problem, "error");
          return show("Tap Talk to try again", true);
        }
        const spoken = text.trim();
        if (spoken) {
          bigMic.classList.remove("on");
          rearm.reset();
          if (isStopHandsFree(spoken)) {
            quiet();
            heardText.textContent = spoken;
            show("Turning hands-free off…");
            say("Hands-free off", () => {
              if (on) set(false);
            }, false);
            return;
          }
          return answer(spoken);
        }
        // Browser speech recognition ends after a few seconds of silence (`no-speech`); rearm
        // automatically so hands-free stays ready without tapping the microphone again.
        if (document.visibilityState === "visible" && chat.state().state !== "working" && rearm.onEmptyEnd(performance.now() - startedAt)) {
          rearmTimer = window.setTimeout(() => {
            rearmTimer = 0;
            hear();
          }, REARM_MS);
          return;
        }
        bigMic.classList.remove("on");
        show("Microphone paused by browser. Tap Talk to resume.", true);
      },
      { silenceMs: LISTEN_SILENCE_MS, interimSilenceMs: LISTEN_INTERIM_SILENCE_MS },
    );
  }

  function answer(text: string) {
    // User action wins immediately over speech already playing or queued.
    suppressNextRead = false;
    spokeInTurn = false;
    pendingTools.clear();
    lastSpokenIndex = Math.max(lastSpokenIndex, queuedIndex);
    quiet();
    const { dialog } = chat.state();
    if (dialog) {
      const free = dialog.options.length === 1 && dialog.options[0].free ? dialog.options[0] : null;
      const n = free?.n ?? optionSaid(text, dialog.options);
      if (n === null) return say(`"${text}" is not one of the answers. Say its number or label.`, hear);
      chat.answer(n, free ? text : undefined);
      if (dialog.nav && dialog.steps.some((step) => !step.done)) changes.schedule(() => on && chat.nextQuestion(), 350);
    } else {
      chat.send(asHandsFreePrompt(text));
    }
    heardText.textContent = text;
    show("Sent. Waiting for the agent…");
  }

  const onVisible = () => {
    if (!on) return;
    if (document.visibilityState !== "visible") {
      missed = true;
      quiet();
      return;
    }
    const read = missed;
    missed = false;
    if (!restored) next_(read);
  };
  document.addEventListener("visibilitychange", onVisible);

  const offLocked = conn.onLocked(() => {
    if (on) set(false, false);
  });

  const offStatus = conn.onStatus((online) => {
    if (!on || restored) return;
    clearTimeout(connectionTimer);
    if (!online) {
      offlineAt = Date.now();
      connectionTimer = window.setTimeout(() => {
        if (!on || conn.online || Date.now() - lastConnectionCue < CONNECTION_REPEAT_MS) return;
        lastConnectionCue = Date.now();
        say("Connection lost", () => {}, false);
      }, CONNECTION_CUE_MS);
      return;
    }
    if (!offlineAt) return;
    const droppedFor = Date.now() - offlineAt;
    offlineAt = 0;
    if (droppedFor < CONNECTION_CUE_MS) next_(missed);
    else if (Date.now() - lastConnectionCue >= CONNECTION_REPEAT_MS) {
      lastConnectionCue = Date.now();
      say("Connection restored", () => next_(true), false);
    }
  });

  return {
    bar,
    get on() {
      return on;
    },
    set,
    restore,
    changed(state: string) {
      if (!on) return;
      if (document.visibilityState !== "visible") {
        changes.clear();
        missed = true;
        return;
      }
      if (state === "working") {
        if (speaking || queue?.active) return;
        changes.changed("working");
        return;
      }
      if (state === "asking") {
        pendingTools.clear();
        spokeInTurn = false;
        changes.changed("asking", { immediate: true });
        return;
      }
      pendingTools.clear();
      if (suppressNextRead) {
        changes.clear();
        suppressNextRead = false;
        spokeInTurn = false;
        if (!speaking && !hearing && !bargeHandoffTimer) hear();
        return;
      }
      if (speaking || queue?.active) {
        changes.clear();
        return;
      }
      if (spokeInTurn) {
        spokeInTurn = false;
        changes.changed("idle", { immediate: true });
        return;
      }
      changes.changed("idle");
    },
    /** Aligns the spoken cursor with loaded history on open or branch reset so history is never
     * spoken automatically. */
    syncCursor(index: number, initial: boolean) {
      if (initial || index < Math.max(lastSpokenIndex, queuedIndex)) {
        lastSpokenIndex = index;
        queuedIndex = index;
      }
    },
    onTurnStart() {
      spokeInTurn = false;
      pendingTools.clear();
    },
    onTool(id: string) {
      if (id) pendingTools.add(id);
    },
    onToolResult(id: string) {
      if (id) pendingTools.delete(id);
    },
    onReply(index: number, text: string) {
      speakReply(index, text);
    },
    close() {
      // Leaving the view suspends, rather than clearing, this session's remembered choice.
      set(false, false);
      document.removeEventListener("visibilitychange", onVisible);
      offLocked();
      offStatus();
    },
  };
}
