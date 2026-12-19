// Zero-tap hands-free for one chat: hear a prompt, send it after a pause, retell the next reply,
// and listen again. The controller replaces the composer only while it is on.

import { conn } from "./conn";
import { h, toast } from "./dom";
import { crossIcon, earpieceIcon, micIcon, speakerIcon, stopIcon } from "./icons";
import { canSpeak, speak, speechQueue, type SpeechQueue, stopSpeaking } from "./speak";
import { canListen, listen } from "./speech";
import { currentTree } from "./tree";
import {
  canStreamVoiceAudio,
  isAndroidDevice,
  setVoiceAudioRoute,
  VoiceAudioTransport,
  voiceAudioRoute,
  type VoiceAudioRoute,
} from "./voiceaudio";
import { asHandsFreePrompt, bargeInAction, isStopHandsFree, optionSaid, voiceQuestion } from "./voiceinput";
import { CheckboxAdvance, HandsFreeChanges, ListenRearm } from "./handsfreechanges";
import type { Dialog, ServerMsg } from "./types";

/** Whether hands-free can run via either the optional local voice concierge or browser speech. */
export function handsFreeSupported(): boolean {
  return Boolean((currentTree()?.voice?.ready && canStreamVoiceAudio()) || (canListen() && canSpeak()));
}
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
  /** Connector-qualified pane key, used when bridging to the optional local voice daemon. */
  pane: string;
  /** Per-session, per-device persistence key. */
  storageKey: string;
  /** Shows this panel instead of the ordinary composer. */
  replaceComposer(on: boolean): void;
  state(): { state: string; dialog: Dialog | null };
  lastReply(): { index: number; text: string } | null;
  /** Whether a reply is being read by its own button. */
  reading(): boolean;
  /** Stops any active per-reply Read aloud stream before hands-free takes over audio. */
  stopReading(): void;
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
  let usingLocal = false;
  let localStarted = false;
  let localBeforeOffline = false;
  let localAudio: VoiceAudioTransport | null = null;
  let localSeq = 0;
  let route: VoiceAudioRoute = voiceAudioRoute();
  let routeSwitching = false;
  let lastLocalPhase = "listening";
  const MAX_WS_AUDIO_BUFFER = 64 * 1024;
  const ROUTE_SWITCH_SETTLE_MS = 120;
  const pendingTools = new Set<string>();
  const rearm = new ListenRearm();
  const bargeRearm = new ListenRearm();
  const changes = new HandsFreeChanges(
    (read) => next_(read),
    (callback, delay) => window.setTimeout(callback, delay),
    (timer) => clearTimeout(timer),
  );
  const checkboxAdvance = new CheckboxAdvance(
    (callback, delay) => window.setTimeout(callback, delay),
    (timer) => clearTimeout(timer),
  );

  const localVoiceReady = () => Boolean(currentTree()?.voice?.ready && canStreamVoiceAudio());

  const status = h("span", { class: "hands-status", "aria-live": "polite" });
  const heardText = h("div", { class: "hands-heard", "aria-live": "polite" });
  const spokenText = h("div", { class: "hands-spoken" });
  const again = h(
    "button",
    {
      class: "hands-action",
      disabled: true,
      onclick: () => {
        if (!lastSpoken) return;
        if (usingLocal) conn.send({ t: "voice_replay" });
        else say(lastSpoken, hear);
      },
    },
    speakerIcon(),
    "Say again",
  );
  const stop = h("button", {
    class: "hands-action",
    onclick: () => {
      paused = true;
      lastSpokenIndex = Math.max(lastSpokenIndex, queuedIndex);
      if (usingLocal) localAudio?.interruptPlayback();
      quiet();
      chat.stop();
      show("Stopped. Tap Talk to continue.", true);
    },
  }, stopIcon(), "Stop / Cancel");
  const routeBtn = h("button", {
    class: "hands-action hands-route",
    hidden: true,
    onclick: () => void toggleAudioRoute(),
  }) as HTMLButtonElement;
  const off = h("button", { class: "icon hands-off", title: "Turn hands-free off", "aria-label": "Turn hands-free off", onclick: () => set(false) }, crossIcon());
  const talk = h("button", { class: "hands-talk", hidden: true, onclick: () => resumeOrHear() }, "Talk");
  const bigMic = h("button", { class: "hands-mic", title: "Talk", "aria-label": "Talk", onclick: () => resumeOrHear() }, micIcon());
  let micActive = false;
  function setMicActive(active: boolean) {
    if (micActive === active) return;
    micActive = active;
    bigMic.classList.toggle("on", active);
    bigMic.replaceChildren(active ? stopIcon() : micIcon());
    bigMic.title = active ? "Stop listening" : "Talk";
    bigMic.setAttribute("aria-label", active ? "Stop listening" : "Talk");
  }
  let renderedRouteVisible: boolean | null = null;
  let renderedRouteVal: VoiceAudioRoute | null = null;
  let renderedRouteDisabled: boolean | null = null;
  function syncRouteBtn() {
    const visible = isAndroidDevice() && (usingLocal || localVoiceReady());
    if (
      visible === renderedRouteVisible &&
      route === renderedRouteVal &&
      routeSwitching === renderedRouteDisabled
    ) {
      return;
    }
    renderedRouteVisible = visible;
    renderedRouteVal = route;
    renderedRouteDisabled = routeSwitching;
    routeBtn.hidden = !visible;
    routeBtn.disabled = routeSwitching;
    if (!visible) return;
    const isSpeaker = route === "speaker";
    routeBtn.classList.toggle("on", isSpeaker);
    routeBtn.setAttribute("aria-pressed", String(isSpeaker));
    routeBtn.replaceChildren(isSpeaker ? speakerIcon() : earpieceIcon(), isSpeaker ? "Speaker" : "Earpiece");
    routeBtn.title = isSpeaker
      ? "Playing on phone speaker — tap to switch to earpiece"
      : "Playing on earpiece — tap to switch to phone speaker";
    routeBtn.setAttribute(
      "aria-label",
      isSpeaker ? "Audio output: Speaker. Tap for earpiece" : "Audio output: Earpiece. Tap for speaker",
    );
  }
  syncRouteBtn();
  const bar = h(
    "section",
    { class: "hands-panel", hidden: true, "aria-label": "Hands-free" },
    h("div", { class: "hands-top" }, h("b", null, "Hands-free"), status, off),
    h("div", { class: "hands-main" }, bigMic, h("div", { class: "hands-display" }, spokenText, heardText)),
    h("div", { class: "hands-controls" }, again, stop, routeBtn, talk),
  );

  function show(text: string, canTalk = false) {
    status.textContent = text;
    talk.hidden = !canTalk;
    again.disabled = !lastSpoken;
    syncRouteBtn();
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
    setMicActive(false);
  }

  function scheduleAfterBarge(fn: () => void, delayMs: number) {
    clearBargeHandoff();
    bargeHandoffTimer = window.setTimeout(() => {
      bargeHandoffTimer = 0;
      if (!on || paused || restored || conn.locked || document.visibilityState !== "visible") return;
      fn();
    }, delayMs);
  }

  function stopLocal(notifyServer = true) {
    localSeq++;
    const wasLocal = usingLocal;
    usingLocal = false;
    localStarted = false;
    routeSwitching = false;
    void localAudio?.stop();
    localAudio = null;
    if (wasLocal && notifyServer) conn.send({ t: "voice_stop" });
    setMicActive(false);
    syncRouteBtn();
  }

  function showLocalPhase(phase: string, heard?: string | null) {
    lastLocalPhase = phase;
    if (phase === "hearing") show(heard ? `Heard: ${heard}` : "Listening…");
    else if (phase === "thinking") show("Thinking…");
    else if (phase === "speaking") {
      show(localAudio?.halfDuplex ? "Speaking… (tap stop to interrupt)" : "Speaking… (talk anytime to interrupt)");
    } else if (phase === "waiting") show("Waiting for the agent… (talk anytime to interrupt)");
    else show("Listening…");
  }

  function makeLocalAudioCallback(mine: number) {
    return (pcm16: string) => {
      // Real-time backpressure: drop mic frames if the WebSocket backlog exceeds 64 KiB so
      // slow cellular links never queue stale audio or starve control messages.
      if (mine === localSeq && usingLocal && on && !paused && !conn.locked && conn.buffered() <= MAX_WS_AUDIO_BUFFER) {
        conn.send({ t: "voice_audio", pcm16 });
      }
    };
  }

  /** Switches live between Android phone speaker and earpiece without dropping the daemon session. */
  async function toggleAudioRoute() {
    if (routeSwitching) return;
    route = setVoiceAudioRoute(route === "speaker" ? "earpiece" : "speaker");
    syncRouteBtn();
    if (!usingLocal || !on || paused || conn.locked || document.visibilityState !== "visible") return;
    if (!localStarted) {
      startLocal();
      return;
    }
    routeSwitching = true;
    syncRouteBtn();
    const mine = localSeq;
    const old = localAudio;
    localAudio = null;
    show(route === "speaker" ? "Switching to speaker…" : "Switching to earpiece…");
    try {
      // Close the old mic track and AudioContext first so Android AudioManager releases or enters
      // MODE_IN_COMMUNICATION cleanly before opening the replacement capture stream.
      if (old) await old.stop();
      await new Promise((r) => window.setTimeout(r, ROUTE_SWITCH_SETTLE_MS));
      if (mine !== localSeq || !usingLocal || !on || paused || conn.locked) return;
      const nextTransport = new VoiceAudioTransport(route);
      localAudio = nextTransport;
      await nextTransport.start(makeLocalAudioCallback(mine));
      if (mine !== localSeq || !usingLocal || !on || paused || conn.locked) {
        void nextTransport.stop();
        return;
      }
      setMicActive(true);
      showLocalPhase(lastLocalPhase);
    } catch (err) {
      if (mine !== localSeq) return;
      stopLocal(true);
      const msg = err instanceof Error ? err.message : "Could not switch audio output";
      toast(msg, "error");
      show("Tap Talk to try again", true);
    } finally {
      if (mine === localSeq) {
        routeSwitching = false;
        syncRouteBtn();
      }
    }
  }

  function startLocal() {
    if (!on || restored || paused || conn.locked || document.visibilityState !== "visible") return;
    if (!conn.online) {
      localBeforeOffline = true;
      show("Connection lost. Waiting to reconnect…");
      return;
    }
    chat.stopReading();
    stopLocal(false);
    localBeforeOffline = false;
    usingLocal = true;
    localStarted = false;
    lastLocalPhase = "listening";
    const mine = ++localSeq;
    const transport = new VoiceAudioTransport(route);
    localAudio = transport;
    show("Starting local voice…");
    void transport
      .start(makeLocalAudioCallback(mine))
      .then(
        () => {
          if (mine !== localSeq || !usingLocal || !on || paused || conn.locked) {
            void transport.stop();
            return;
          }
          localStarted = true;
          conn.send({ t: "voice_start", pane: chat.pane, sid: mine });
          show("Listening…");
          setMicActive(true);
        },
        (err) => {
          if (mine !== localSeq) return;
          stopLocal(false);
          const msg = err instanceof Error ? err.message : "Microphone unavailable";
          if (canListen() && canSpeak()) {
            toast(`Local voice mic failed (${msg}); using browser speech`, "error");
            next_(false);
          } else {
            toast(msg, "error");
            show("Tap Talk to try again", true);
          }
        },
      );
  }

  function quiet() {
    changes.clear();
    checkboxAdvance.clear();
    clearBargeHandoff();
    stopLocal(true);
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
    if (next) chat.stopReading();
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
    if (existing && existing.index > lastSpokenIndex) {
      lastSpokenIndex = existing.index;
      queuedIndex = existing.index;
    }
    wakeLock();
    if (localVoiceReady()) startLocal();
    else next_(false);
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
      if (localVoiceReady()) {
        startLocal();
        return;
      }
      // This tap unlocks browser speech after a reload before automatic listening begins.
      say("Hands-free on", () => next_(false), false);
    } else if (usingLocal) {
      paused = true;
      stopLocal(true);
      show("Listening paused. Tap Talk to resume.", true);
    } else if (paused && localVoiceReady()) {
      paused = false;
      startLocal();
    } else if (hearing || rearmTimer) {
      paused = true;
      quiet();
      show("Listening paused. Tap Talk to resume.", true);
    } else {
      paused = false;
      rearm.reset();
      lastSpokenIndex = Math.max(lastSpokenIndex, queuedIndex);
      quiet();
      if (localVoiceReady()) startLocal();
      else hear();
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
    setMicActive(true);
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
          setMicActive(false);
          return;
        }
        if (problem) {
          setMicActive(false);
          toast(problem, "error");
          return show("Tap Talk to try again", true);
        }
        const spoken = text.trim();
        if (spoken) {
          setMicActive(false);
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
        setMicActive(false);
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
      // Single-choice picks already advance navigable forms; only checkbox steps wait for the
      // post-toggle signature and then advance to the next step.
      if (dialog.nav && dialog.options.some((o) => o.check) && dialog.steps.some((step) => !step.done)) {
        checkboxAdvance.arm(dialog.question, dialog.sig);
      }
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
    if (!restored && !paused) {
      if (localVoiceReady()) startLocal();
      else next_(read);
    }
  };
  document.addEventListener("visibilitychange", onVisible);

  const offVoice = conn.on((m: ServerMsg) => {
    if (!usingLocal || !on) return;
    if (
      m.t === "voice.ready" ||
      m.t === "voice.audio" ||
      m.t === "voice.audio_end" ||
      m.t === "voice.interrupt_audio" ||
      m.t === "voice.status" ||
      m.t === "voice.exit" ||
      m.t === "voice.error"
    ) {
      if (m.pane !== chat.pane) return;
      if (m.sid !== undefined && m.sid !== localSeq) return;
    }
    if (m.t === "voice.ready") {
      show("Listening…");
      setMicActive(true);
      return;
    }
    if (m.t === "voice.audio") {
      localAudio?.enqueuePcm16(m.pcm16, m.sample_rate);
      return;
    }
    if (m.t === "voice.audio_end") {
      localAudio?.markUtteranceEnd();
      return;
    }
    if (m.t === "voice.interrupt_audio") {
      localAudio?.interruptPlayback();
      return;
    }
    if (m.t === "voice.status") {
      if (m.heard) heardText.textContent = m.heard;
      if (m.spoken) {
        lastSpoken = m.spoken;
        spokenText.textContent = m.spoken;
      }
      setMicActive(true);
      showLocalPhase(m.phase, m.heard);
      return;
    }
    if (m.t === "voice.exit") {
      set(false);
      return;
    }
    if (m.t === "voice.error") {
      stopLocal(false);
      if (canListen() && canSpeak()) {
        toast(`Local voice unavailable (${m.text}); using browser speech`, "error");
        next_(false);
      } else {
        toast(m.text, "error");
        show("Tap Talk to try again", true);
      }
    }
  });

  const offLocked = conn.onLocked(() => {
    if (on) set(false, false);
  });

  const offStatus = conn.onStatus((online) => {
    if (!on || restored) return;
    clearTimeout(connectionTimer);
    if (!online) {
      offlineAt = Date.now();
      if (usingLocal) {
        // Mobimux aborts its per-connection voice task on disconnect; stop capture immediately
        // so reconnect cleanly starts a fresh voice session instead of stranding the mic.
        localBeforeOffline = true;
        stopLocal(false);
        show("Connection lost. Waiting to reconnect…");
      }
      connectionTimer = window.setTimeout(() => {
        if (!on || conn.online || Date.now() - lastConnectionCue < CONNECTION_REPEAT_MS) return;
        lastConnectionCue = Date.now();
        if (!localBeforeOffline && canSpeak()) say("Connection lost", () => {}, false);
      }, CONNECTION_CUE_MS);
      return;
    }
    if (!offlineAt && !localBeforeOffline) return;
    const droppedFor = offlineAt ? Date.now() - offlineAt : 0;
    offlineAt = 0;
    const resumeAfterReconnect = () => {
      const wasLocal = localBeforeOffline;
      localBeforeOffline = false;
      if (paused) return;
      if ((wasLocal || localVoiceReady()) && localVoiceReady()) startLocal();
      else next_(missed);
    };
    if (localBeforeOffline || localVoiceReady()) {
      resumeAfterReconnect();
    } else if (droppedFor < CONNECTION_CUE_MS) {
      next_(missed);
    } else if (Date.now() - lastConnectionCue >= CONNECTION_REPEAT_MS) {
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
    /** Pauses active hands-free listening/audio (e.g. when the user taps per-reply Read aloud). */
    pause() {
      if (!on || paused) return;
      paused = true;
      quiet();
      show("Paused while reading aloud. Tap Talk to resume.", true);
    },
    changed(state: string) {
      if (!on || usingLocal) return;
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
        if (checkboxAdvance.onDialog(chat.state().dialog)) {
          chat.nextQuestion();
          return;
        }
        pendingTools.clear();
        spokeInTurn = false;
        changes.changed("asking", { immediate: true });
        return;
      }
      checkboxAdvance.clear();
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
      if (usingLocal) return;
      speakReply(index, text);
    },
    close() {
      // Leaving the view suspends, rather than clearing, this session's remembered choice.
      set(false, false);
      document.removeEventListener("visibilitychange", onVisible);
      offVoice();
      offLocked();
      offStatus();
    },
  };
}
