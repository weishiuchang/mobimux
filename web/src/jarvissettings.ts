// Unified Jarvis & voice settings sheet, shared between Settings -> Jarvis and the Jarvis
// hoverover sheet's gear button, plus the one-shot session-creation attach hook.

import { openJarvisHistory } from "./jarvishistory";
import { conn } from "./conn";
import { askState } from "./connections";
import { clearable, h, toast } from "./dom";
import {
  clearCustomChime,
  customChimeName,
  playStandbyTone,
  playWakeChime,
  saveCustomChime,
  setSleepSoundEnabled,
  setWakeSoundPreset,
  sleepSoundEnabled,
  WAKE_SOUND_LABELS,
  wakeSoundPreset,
  type WakeSoundPreset,
} from "./jarvischime";
import { audioChoices } from "./jarvisaudio";
import { notifyJarvisAudioChanged } from "./jarvisoverlay";
import {
  activeJarvisSettings,
  jarvisReleaseNotifyEnabled,
  setJarvisReleaseNotifyEnabled,
} from "./jarvisstate";
import { modelSelect } from "./modelselect";
import { confirmPasskey, type GuardedAction } from "./passkey";
import { pathCompletion } from "./pathcomplete";
import { confirmSheet, openSheet } from "./sheet";
import { canSpeak, setVoiceRate, speak, voiceRate } from "./speak";
import { currentTree } from "./tree";
import { labelName } from "./labels";
import type { GatewayConnection, JarvisSettings, ServerMsg, TreeSpeaker } from "./types";
import {
  playPcm16Preview,
  VoiceClipRecorder,
  stopPcm16Preview,
  unlockPreviewAudio,
} from "./voiceaudio";
import { activeServiceVoice, formatVoiceName, voiceStatus } from "./voicestatus";

// One-shot hook so starting a new session from Jarvis's "+ Start new…" sheet attaches it in
// Jarvis mode instead of letting main.ts perform a plain navigation without attaching.
let pendingCreateAttach: ((pane: string) => void) | null = null;
// Shared generation across settings sheet instances so a deferred Notification.requestPermission()
// from a closed or superseded sheet can never commit stale state.
let releaseNotifyPromptGen = 0;

export function armJarvisCreate(onCreated: (pane: string) => void): () => void {
  pendingCreateAttach = onCreated;
  return () => {
    if (pendingCreateAttach === onCreated) pendingCreateAttach = null;
  };
}

export function consumeJarvisCreate(pane: string): boolean {
  const cb = pendingCreateAttach;
  if (!cb) return false;
  pendingCreateAttach = null;
  cb(pane);
  return true;
}

function parsePhraseList(raw: string): string[] {
  return raw
    .split(/[\n,]+/)
    .map((s) => s.trim())
    .filter(Boolean);
}

const SPEAKER_PROMPTS = [
  "Please remind me to water the plants when I get home this evening.",
  "I think the train leaves at half past nine, so we should meet outside the station.",
  "The kitchen smells wonderful tonight; did you use basil and roasted garlic in the sauce?",
  "Tomorrow morning, I want to walk by the lake before the shops get busy.",
  "Could you read that message back to me one more time, a little more slowly?",
  "My voice is my password.",
];

type SpeakerOperation = "confirm" | "enroll" | "test" | "delete" | "clear";
type ActiveClip = { recorder: VoiceClipRecorder; kind: "enroll" | "test"; maxMs: number };
type SpeakerTested = Extract<ServerMsg, { t: "voice.speaker_tested" }>;

class SpeakerRecognitionSettings {
  readonly el: HTMLElement;
  readonly enabledInput: HTMLInputElement;
  readonly thresholdInput: HTMLInputElement;

  private open = true;
  private busy: SpeakerOperation | null = null;
  private active: ActiveClip | null = null;
  private finishing = false;
  private deletingSampleId: string | null = null;
  private promptIndex = 0;
  private statusBox = h("div", { class: "jv-speaker-status", role: "status" });
  private promptText = h("p", { class: "jv-speaker-prompt-text" }, SPEAKER_PROMPTS[0]);
  private promptNext = h("button", { type: "button", class: "link jv-speaker-prompt-next", onclick: () => this.rotatePrompt() }, "Another sentence") as HTMLButtonElement;
  private levelFill = h("span", { class: "jv-speaker-level-fill" });
  private levelMeter = h(
    "div",
    { class: "jv-speaker-level", role: "meter", "aria-label": "Microphone level", "aria-valuemin": 0, "aria-valuemax": 100, "aria-valuenow": 0 },
    this.levelFill,
  );
  private elapsed = h("span", { class: "jv-speaker-elapsed" });
  private recordingBox = h("div", { class: "jv-speaker-recording", hidden: true }, this.levelMeter, this.elapsed);
  private recordBtn = h("button", { type: "button", class: "primary", onclick: () => void this.recordSample() }, "Record sample") as HTMLButtonElement;
  private testBtn = h("button", { type: "button", onclick: () => this.toggleRecording("test") }, "Test my voice") as HTMLButtonElement;
  private result = h("div", { class: "jv-speaker-result", role: "status", hidden: true });
  private samples = h("div", { class: "jv-speaker-samples" });
  private learnedText = h("span", { class: "hint" });
  private forgetBtn = h(
    "button",
    { type: "button", class: "link jv-speaker-prompt-next", onclick: () => conn.send({ t: "voice_speaker_forget" }) },
    "Forget",
  ) as HTMLButtonElement;
  private learnedRow = h("div", { class: "jv-speaker-learned", hidden: true }, this.learnedText, this.forgetBtn);
  private resetBtn = h(
    "button",
    {
      type: "button",
      class: "jv-speaker-reset",
      onclick: () =>
        confirmSheet("Reset voiceprint?", "Delete every enrolled sample and the stored voiceprint?", "Reset voiceprint", () => void this.clearVoiceprint()),
    },
    "Reset voiceprint",
  ) as HTMLButtonElement;

  private onVisibility = () => {
    if (document.visibilityState === "hidden") this.abortRecording();
  };
  private offLock = conn.onLocked(() => {
    this.clearBusy();
    this.abortRecording();
    this.setResult(null);
  });
  private offStatus = conn.onStatus((online) => {
    if (!online) {
      this.abortRecording();
      if (this.busy) this.setResult("Connection lost — try again when mobimux is back online.", "error");
      this.clearBusy();
    }
    this.syncButtons();
  });

  constructor(cfg: JarvisSettings) {
    this.enabledInput = h("input", {
      type: "checkbox",
      checked: cfg.speaker_gate_enabled ?? true,
    }) as HTMLInputElement;
    this.thresholdInput = h("input", {
      type: "number",
      min: "30",
      max: "95",
      step: "5",
      value: String(cfg.speaker_gate_threshold ?? 60),
      "aria-label": "Minimum speaker confidence (%)",
    }) as HTMLInputElement;
    const syncGate = () => {
      this.thresholdInput.disabled = !this.enabledInput.checked;
    };
    this.enabledInput.addEventListener("change", syncGate);
    syncGate();

    this.el = h(
      "section",
      { class: "jv-speaker" },
      h("h3", null, "Voice recognition"),
      h("p", { class: "hint" }, "Enroll a few short clips so Jarvis can tell your voice from other speakers."),
      this.statusBox,
      h("div", { class: "jv-speaker-prompt" }, h("span", { class: "jv-speaker-prompt-label" }, "Read aloud"), this.promptText, this.promptNext),
      this.recordingBox,
      h("div", { class: "jv-speaker-actions" }, this.recordBtn, this.testBtn),
      this.result,
      this.samples,
      this.learnedRow,
      this.resetBtn,
      h(
        "label",
        { class: "check-row" },
        this.enabledInput,
        h("span", null, "Gate MCP connections & permission prompts on low speaker confidence"),
      ),
      h("label", null, "Minimum confidence (%)", this.thresholdInput),
      h("p", { class: "hint" }, "Low-confidence spoken requests need approval before connections or permission prompts can proceed. Up to three words, such as yes or save now, pass for 10 minutes after a prompt that was surely yours."),
    );
    document.addEventListener("visibilitychange", this.onVisibility);
    this.handleTree();
  }

  private speaker(): TreeSpeaker | undefined {
    return currentTree()?.voice?.speaker;
  }

  private rotatePrompt() {
    this.promptIndex = (this.promptIndex + 1) % SPEAKER_PROMPTS.length;
    this.promptText.textContent = SPEAKER_PROMPTS[this.promptIndex];
  }

  private setResult(
    text: string | null,
    kind: "high" | "medium" | "low" | "uncertain" | "unavailable" | "info" | "error" = "info",
  ) {
    this.result.hidden = !text;
    this.result.className = `jv-speaker-result is-${kind}`;
    this.result.textContent = text ?? "";
  }

  private clearBusy() {
    this.busy = null;
    this.deletingSampleId = null;
    this.syncButtons();
  }

  private syncStatus(speaker: TreeSpeaker | undefined) {
    let text: string;
    let warning = false;
    if (speaker?.corrupt) {
      text = "Voiceprint corrupt — reset it and enroll again.";
      warning = true;
    } else if (speaker?.model_mismatch) {
      text = "Speaker model changed — reset the voiceprint and enroll again.";
      warning = true;
    } else if (!speaker?.ready) {
      text = "Speaker model offline";
      warning = true;
    } else if (!speaker.enrolled) {
      text = "Not enrolled — record a few short samples.";
    } else {
      const count = speaker.samples.length;
      text = `Enrolled · ${count} sample${count === 1 ? "" : "s"}`;
    }
    this.statusBox.textContent = text;
    this.statusBox.classList.toggle("is-warning", warning);
  }

  private syncButtons() {
    const speaker = this.speaker();
    const active = this.active;
    const idle = this.open && conn.online && !this.busy && !this.finishing && !active;
    const modelReady = Boolean(speaker?.ready && !speaker.model_mismatch && !speaker.corrupt);
    this.recordBtn.disabled = active?.kind === "enroll" ? this.finishing : !(idle && modelReady);
    this.testBtn.disabled = active?.kind === "test" ? this.finishing : !(idle && modelReady && speaker?.enrolled);
    this.recordBtn.textContent = active?.kind === "enroll" ? "Stop" : this.busy === "enroll" ? "Saving…" : "Record sample";
    this.testBtn.textContent = active?.kind === "test" ? "Stop" : this.busy === "test" ? "Testing…" : "Test my voice";
    this.recordingBox.hidden = !active;
    this.promptNext.disabled = Boolean(active) || this.finishing;
    this.resetBtn.hidden = !(speaker?.enrolled || speaker?.corrupt);
    this.resetBtn.disabled = !idle;
    this.forgetBtn.disabled = !idle;
    this.resetBtn.textContent = this.busy === "clear" ? "Resetting…" : "Reset voiceprint";
    for (const button of this.samples.querySelectorAll<HTMLButtonElement>("button")) button.disabled = !idle;
  }

  handleTree() {
    const speaker = this.speaker();
    if (this.busy === "delete" && this.deletingSampleId && !speaker?.samples.some((s) => s.id === this.deletingSampleId)) {
      this.clearBusy();
      this.setResult("Sample deleted.");
    }
    if (this.busy === "clear" && speaker && !speaker.enrolled && !speaker.corrupt) {
      this.clearBusy();
      this.setResult("Voiceprint reset.");
    }
    this.syncStatus(speaker);
    const learned = speaker?.learned ?? 0;
    this.learnedRow.hidden = !speaker?.enrolled || speaker.model_mismatch;
    this.learnedText.textContent = learned
      ? `Learned from ${learned} spoken request${learned === 1 ? "" : "s"} so far.`
      : "Jarvis learns your voice a little with each request he is sure is yours.";
    this.forgetBtn.hidden = !learned;
    this.samples.replaceChildren(
      ...(speaker?.samples ?? []).map((sample) =>
        h(
          "div",
          { class: "jv-speaker-sample" },
          h("span", { class: "jv-speaker-sample-label" }, sample.label),
          h("span", { class: "jv-speaker-sample-duration" }, `${(sample.duration_ms / 1000).toFixed(1)}s`),
          h(
            "button",
            {
              type: "button",
              class: "jv-speaker-delete",
              title: `Delete ${sample.label}`,
              "aria-label": `Delete ${sample.label}`,
              onclick: () => void this.deleteSample(sample.id),
            },
            "✕",
          ),
        ),
      ),
    );
    this.syncButtons();
  }

  handleMessage(m: ServerMsg): boolean {
    if (m.t === "voice.speaker_enrolled") {
      this.clearBusy();
      this.setResult(`${m.sample.label} enrolled · ${(m.sample.duration_ms / 1000).toFixed(1)}s`, "high");
      return true;
    }
    if (m.t === "voice.speaker_tested") {
      this.clearBusy();
      this.showTestResult(m);
      return true;
    }
    if (m.t === "voice.speaker_error") {
      this.clearBusy();
      this.setResult(m.text, "error");
      return true;
    }
    return false;
  }

  private showTestResult(m: SpeakerTested) {
    if (m.reason && /too[ _-]short/i.test(m.reason)) {
      this.setResult("Too short — speak a little longer", "uncertain");
      return;
    }
    if (m.reason) {
      this.setResult(m.reason, m.status === "unavailable" ? "unavailable" : "uncertain");
      return;
    }
    const elapsed = m.duration_ms > 0 ? ` · ${(m.duration_ms / 1000).toFixed(1)}s` : "";
    if (m.confidence !== null) {
      const label = m.status === "low" ? "Low match" : "Match";
      this.setResult(`${label}: ${Math.round(m.confidence)}% (${m.status})${elapsed}`, m.status);
      return;
    }
    this.setResult(m.status === "unavailable" ? "Verification offline" : `Uncertain — try another sample${elapsed}`, m.status);
  }

  /** Asks for the passkey again before a change to the voiceprint. False when it was not given, or
   * the sheet closed or the connection dropped meanwhile. */
  private async confirmed(action: GuardedAction): Promise<boolean> {
    if (this.busy || this.active || this.finishing || !conn.online || !this.open) return false;
    this.busy = "confirm";
    this.setResult("Confirm with your passkey…");
    this.syncButtons();
    let error: string | null = null;
    try {
      await confirmPasskey(action);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
    // A lost connection or a lock has already ended this, and said so.
    if (this.busy !== "confirm") return false;
    this.clearBusy();
    this.setResult(error, "error");
    return error === null && this.open && conn.online;
  }

  /** Records a sample, or stops the one being recorded. The passkey comes first, so a refusal
   * wastes no recording. */
  private async recordSample() {
    if (this.active || (await this.confirmed({ do: "voice_enroll" }))) this.toggleRecording("enroll");
  }

  private async deleteSample(id: string) {
    if (!(await this.confirmed({ do: "voice_delete", id }))) return;
    this.busy = "delete";
    this.deletingSampleId = id;
    this.setResult(null);
    this.syncButtons();
    conn.send({ t: "voice_speaker_delete", id });
  }

  private async clearVoiceprint() {
    if (!(await this.confirmed({ do: "voice_clear" }))) return;
    this.busy = "clear";
    this.setResult(null);
    this.syncButtons();
    conn.send({ t: "voice_speaker_clear" });
  }

  private setLevel(level: number) {
    const bounded = Math.max(0, Math.min(1, level));
    this.levelFill.style.transform = `scaleX(${bounded})`;
    this.levelMeter.setAttribute("aria-valuenow", String(Math.round(bounded * 100)));
  }

  private setElapsed(ms: number) {
    if (!this.active) return;
    this.elapsed.textContent = `${(ms / 1000).toFixed(1)}s / ${(this.active.maxMs / 1000).toFixed(1)}s`;
  }

  private toggleRecording(kind: "enroll" | "test") {
    if (this.active) {
      if (this.active.kind === kind) void this.finishRecording(this.active);
      return;
    }
    const speaker = this.speaker();
    if (
      !this.open ||
      !conn.online ||
      this.busy ||
      this.finishing ||
      !speaker?.ready ||
      speaker.model_mismatch ||
      speaker.corrupt ||
      (kind === "test" && !speaker.enrolled)
    ) {
      return;
    }

    const maxMs = kind === "enroll" ? 5000 : 4000;
    const recorder = new VoiceClipRecorder();
    const active: ActiveClip = { recorder, kind, maxMs };
    this.active = active;
    this.setResult(null);
    this.setLevel(0);
    this.setElapsed(0);
    this.syncButtons();
    void recorder
      .start({
        maxMs,
        onLevel: (level) => {
          if (this.active === active) this.setLevel(level);
        },
        onTick: (elapsed) => {
          if (this.active === active) this.setElapsed(elapsed);
        },
        onAutoStop: () => {
          if (this.active === active) void this.finishRecording(active);
        },
      })
      .catch((e: unknown) => {
        if (this.active !== active) return;
        this.active = null;
        recorder.abort();
        this.setResult(e instanceof Error ? e.message : "Could not use the microphone", "error");
        this.syncButtons();
      });
  }

  private async finishRecording(active: ActiveClip) {
    if (this.finishing || this.active !== active) return;
    this.finishing = true;
    this.syncButtons();
    try {
      const clip = await active.recorder.stop();
      if (this.active !== active || !this.open || document.visibilityState === "hidden" || !conn.online) return;
      this.active = null;
      this.busy = active.kind;
      this.rotatePrompt();
      this.syncButtons();
      if (active.kind === "enroll") {
        const label = `Sample ${(this.speaker()?.samples.length ?? 0) + 1}`;
        conn.send({ t: "voice_speaker_enroll", label, pcm16: clip.pcm16 });
      } else {
        conn.send({ t: "voice_speaker_test", pcm16: clip.pcm16 });
      }
    } catch (e) {
      if (this.active === active) this.active = null;
      this.clearBusy();
      this.setResult(e instanceof Error ? e.message : "Could not save the recording", "error");
    } finally {
      this.finishing = false;
      this.syncButtons();
    }
  }

  private abortRecording() {
    const active = this.active;
    this.active = null;
    this.finishing = false;
    active?.recorder.abort();
    this.setLevel(0);
    this.syncButtons();
  }

  dispose() {
    this.open = false;
    this.abortRecording();
    document.removeEventListener("visibilitychange", this.onVisibility);
    this.offLock();
    this.offStatus();
  }
}

/** Opens the unified Jarvis & voice settings sheet. */
/** The owner's connections, each with a switch that lets Jarvis use it. A switch applies at once,
 * as on the Connections page, so Save and Cancel leave it alone. */
function jarvisConnections(): HTMLElement {
  const list = h("div", { class: "check-list jv-connections" }, h("p", { class: "hint" }, "Loading…"));
  const row = (c: GatewayConnection): HTMLElement => {
    const box = h("input", { type: "checkbox", checked: c.jarvis.on, disabled: !c.jarvis.fits && !c.jarvis.on }) as HTMLInputElement;
    box.addEventListener("change", () => {
      box.disabled = true;
      load({ op: "offer", connection: c.name, agent: "Jarvis", on: box.checked });
    });
    const about = c.jarvis.fits ? c.description : "Jarvis can't use this one: ask your agent instead.";
    return h("label", { class: "check-row" }, box, h("span", null, c.name, about ? h("span", { class: "hint jv-connection-about" }, about) : null));
  };
  const show = (connections: GatewayConnection[]) =>
    list.replaceChildren(
      ...(connections.length
        ? connections.map(row)
        : [h("p", { class: "hint" }, "No connections yet. Add one in Settings → Connections.")]),
    );
  let shown: GatewayConnection[] | null = null;
  const load = (req: object) =>
    void askState(req).then(
      (s) => show((shown = s.connections)),
      (e: Error) => {
        // A switch that failed goes back to what the server last said.
        if (shown) {
          show(shown);
          toast(e.message, "error");
        } else {
          list.replaceChildren(h("p", { class: "hint" }, `Could not load your connections: ${e.message}`));
        }
      },
    );
  load({ op: "state" });
  return h(
    "div",
    null,
    h("h3", null, "Connections"),
    h("p", { class: "hint" }, "Let Jarvis set, change and check your alarms and timers itself, with no agent needed. Changes apply at once."),
    list,
  );
}

export function openJarvisSettings(onClosed?: () => void) {
  const initialTree = currentTree();
  const hasVoiceService = Boolean(initialTree?.voice);

  if (hasVoiceService && conn.online) {
    conn.send({ t: "voice_probe" });
  }

  let chosenVoice = activeServiceVoice(initialTree?.voice, initialTree?.settings.voice);
  let pendingVoice: string | null = null;
  let renderedVoicesKey = "";

  const statusDot = h("span", { class: "dot", "aria-hidden": "true" });
  const statusText = h("span", { class: "voice-status-text" });
  const statusBox = h("div", { class: "voice-status", role: "status", hidden: true }, statusDot, statusText);
  const fallbackNote = h("p", { class: "hint", hidden: true });
  const voiceHint = h("p", { class: "hint", hidden: true }, "Shared speaker voice for Jarvis mode and Read aloud across every session.");
  const voiceSelect = h("select", { "aria-label": "Voice" }) as HTMLSelectElement;
  const testVoiceBtn = h("button", { type: "button" }, "Test voice") as HTMLButtonElement;
  const voiceRow = h("div", { class: "jv-inline-row" }, voiceSelect, testVoiceBtn);
  const voiceLabel = h("div", { class: "jv-voice-field" }, h("span", { class: "field-label" }, "Voice"), voiceRow);

  voiceSelect.addEventListener("change", () => {
    chosenVoice = voiceSelect.value;
    pendingVoice = chosenVoice;
    conn.send({ t: "voice_set", voice: chosenVoice });
  });

  const speedHint = h("p", { class: "hint" });
  const speedValue = h("span", null, `${voiceRate().toFixed(1)}×`);
  const speed = h("input", {
    type: "range",
    min: "0.6",
    max: "1.6",
    step: "0.1",
    value: String(voiceRate()),
    "aria-label": "Speed",
  }) as HTMLInputElement;
  speed.addEventListener("input", () => {
    const value = Number(speed.value);
    setVoiceRate(value);
    speedValue.textContent = `${value.toFixed(1)}×`;
  });

  let testingService = false;
  const isServiceReady = () => Boolean(voiceStatus(currentTree()?.voice)?.healthy);
  const syncTestBtn = () => {
    if (testingService) {
      testVoiceBtn.disabled = true;
      testVoiceBtn.textContent = "Testing…";
    } else {
      testVoiceBtn.disabled = !isServiceReady() && !canSpeak();
      testVoiceBtn.textContent = "Test voice";
    }
  };

  const syncVoiceSection = () => {
    const tree = currentTree();
    const info = tree?.voice;
    const st = voiceStatus(info);
    if (st) {
      statusBox.hidden = false;
      statusDot.classList.toggle("online", st.healthy);
      statusText.textContent = st.label;
    } else {
      statusBox.hidden = true;
    }
    if (st?.fallbackHint) {
      fallbackNote.hidden = false;
      fallbackNote.textContent = st.fallbackHint;
    } else {
      fallbackNote.hidden = true;
    }
    const ready = Boolean(st?.healthy && info);
    voiceHint.hidden = !ready;
    voiceSelect.hidden = !ready;
    if (ready && info) {
      const nextKey = info.voices.join("\0");
      const active = activeServiceVoice(info, tree?.settings.voice);
      if (pendingVoice && active === pendingVoice) pendingVoice = null;
      if (nextKey !== renderedVoicesKey) {
        renderedVoicesKey = nextKey;
        chosenVoice = info.voices.includes(chosenVoice) ? chosenVoice : active;
        voiceSelect.replaceChildren(
          ...info.voices.map((v) => h("option", { value: v, selected: v === chosenVoice }, formatVoiceName(v))),
        );
        voiceSelect.value = chosenVoice;
      } else if (active && !pendingVoice && document.activeElement !== voiceSelect) {
        chosenVoice = active;
        voiceSelect.value = chosenVoice;
      }
    }
    speedHint.textContent = ready
      ? "Browser Read aloud speed (used when voice service is unavailable)."
      : hasVoiceService
        ? "Browser Read aloud speed (used while voice service is offline)."
        : "For this browser only. Used by Read aloud. Voice comes from your device's text-to-speech settings. Start mobimux with --voice-url to enable Jarvis mode.";
    syncTestBtn();
  };

  const resetTestBtn = () => {
    testingService = false;
    syncTestBtn();
  };

  testVoiceBtn.addEventListener("click", () => {
    if (isServiceReady() && chosenVoice) {
      if (!conn.online) {
        toast("Offline — cannot test voice service", "error");
        return;
      }
      unlockPreviewAudio();
      testingService = true;
      syncTestBtn();
      conn.send({ t: "voice_test", voice: chosenVoice });
    } else {
      speak("This is your voice preview. Pull request forty two is ready.", (problem) => problem && toast(problem, "error"));
    }
  });

  const offTestStatus = conn.onStatus((online) => {
    if (!online && testingService) {
      resetTestBtn();
      toast("Connection lost during voice test", "error");
    }
  });

  const onHide = () => {
    if (document.visibilityState !== "visible") stopPcm16Preview();
  };
  document.addEventListener("visibilitychange", onHide);
  const offLockPreview = conn.onLocked(() => stopPcm16Preview());

  // Browser-only mode (no `--voice-url` configured): Read aloud browser speed + Test voice.
  if (!hasVoiceService) {
    syncVoiceSection();
    const offSheet = conn.on((m: ServerMsg) => {
      if (m.t === "tree") syncVoiceSection();
    });
    const close = openSheet(
      h("h2", null, "Jarvis"),
      speedHint,
      h("label", null, "Speed ", speedValue, speed),
      h("div", { class: "sheet-actions" }, testVoiceBtn, h("button", { type: "button", class: "primary", onclick: () => void close() }, "Done")),
    );
    void close.done.then(() => {
      testingService = false;
      offSheet();
      offTestStatus();
      offLockPreview();
      document.removeEventListener("visibilitychange", onHide);
      stopPcm16Preview();
      onClosed?.();
    });
    return;
  }

  // Full Jarvis + Voice settings when `--voice-url` is configured.
  const cfg = activeJarvisSettings(initialTree);
  const speakerRecognition = new SpeakerRecognitionSettings(cfg);
  const agents = initialTree?.agents ?? [];
  const allLabels = initialTree?.labels ?? [];

  const wakeInput = h("textarea", {
    rows: 2,
    placeholder: "computer",
    "aria-label": "Wake phrases",
    autocapitalize: "off",
    spellcheck: "false",
  }) as HTMLTextAreaElement;
  wakeInput.value = cfg.wake_phrases.join(", ");

  const sleepInput = h("textarea", {
    rows: 3,
    placeholder: "thank you, thanks, that's all, stand by",
    "aria-label": "Sleep phrases",
    autocapitalize: "off",
    spellcheck: "false",
  }) as HTMLTextAreaElement;
  sleepInput.value = cfg.sleep_phrases.join(", ");

  const checkinInput = h("input", {
    type: "number",
    min: "0",
    max: "180",
    step: "5",
    value: String(cfg.checkin_secs),
    "aria-label": "Quiet check-in delay in seconds",
  }) as HTMLInputElement;

  const chatterInput = h("input", {
    type: "number",
    min: "60",
    max: "600",
    step: "15",
    value: String(cfg.chatter_cap_secs),
    "aria-label": "Idle chatter cap in seconds",
  }) as HTMLInputElement;

  let chosenSound: WakeSoundPreset = wakeSoundPreset();
  const soundSelect = h(
    "select",
    { "aria-label": "Wake chime" },
    ...WAKE_SOUND_LABELS.map((item) => h("option", { value: item.id, selected: item.id === chosenSound }, item.label)),
  ) as HTMLSelectElement;

  const testChimeBtn = h(
    "button",
    {
      type: "button",
      onclick: () => void playWakeChime(null, chosenSound),
    },
    "Test chime",
  ) as HTMLButtonElement;

  const customStatus = h("span", { class: "hint" }, "Checking saved clip…");
  const customInput = h("input", {
    type: "file",
    accept: "audio/*",
    "aria-label": "Custom wake chime audio file",
  }) as HTMLInputElement;
  const customClearBtn = h(
    "button",
    {
      type: "button",
      hidden: true,
      onclick: async () => {
        await clearCustomChime();
        customStatus.textContent = "No custom clip saved on this device (falls back to Star Trek chirp).";
        customClearBtn.hidden = true;
      },
    },
    "Remove clip",
  ) as HTMLButtonElement;

  const customBox = h(
    "div",
    { class: "jv-custom-clip", hidden: chosenSound !== "custom" },
    customStatus,
    h("div", { class: "jv-inline-row" }, customInput, customClearBtn),
  );

  void customChimeName().then((name) => {
    if (name) {
      customStatus.textContent = `Saved on this device: ${name}`;
      customClearBtn.hidden = false;
    } else {
      customStatus.textContent = "Pick an audio clip (≤ 256 KiB, ≤ 1.5 s) stored on this device.";
      customClearBtn.hidden = true;
    }
  });

  customInput.addEventListener("change", async () => {
    const file = customInput.files?.[0];
    if (!file) return;
    try {
      const name = await saveCustomChime(file);
      customStatus.textContent = `Saved on this device: ${name}`;
      customClearBtn.hidden = false;
      toast("Custom wake chime saved");
      void playWakeChime(null, "custom");
    } catch (e) {
      toast(e instanceof Error ? e.message : "Could not save custom chime", "error");
    } finally {
      customInput.value = "";
    }
  });

  soundSelect.addEventListener("change", () => {
    chosenSound = setWakeSoundPreset(soundSelect.value as WakeSoundPreset);
    customBox.hidden = chosenSound !== "custom";
    if (chosenSound !== "off") void playWakeChime(null, chosenSound);
  });

  const sleepToneBox = h("input", {
    type: "checkbox",
    checked: sleepSoundEnabled(),
  }) as HTMLInputElement;
  sleepToneBox.addEventListener("change", () => {
    setSleepSoundEnabled(sleepToneBox.checked);
    if (sleepToneBox.checked) playStandbyTone(null, true);
  });

  let sheetOpen = true;
  const releaseNotifyBox = h("input", {
    type: "checkbox",
    checked: jarvisReleaseNotifyEnabled(),
  }) as HTMLInputElement;
  releaseNotifyBox.addEventListener("change", async () => {
    const myGen = ++releaseNotifyPromptGen;
    if (!releaseNotifyBox.checked) {
      setJarvisReleaseNotifyEnabled(false);
      return;
    }
    if (typeof Notification === "undefined") {
      releaseNotifyBox.checked = false;
      setJarvisReleaseNotifyEnabled(false);
      toast("Notifications are not available in this browser", "error");
      return;
    }
    let perm: NotificationPermission = Notification.permission;
    if (perm === "default") {
      try {
        perm = await Notification.requestPermission();
      } catch {
        perm = "denied";
      }
      if (!sheetOpen || myGen !== releaseNotifyPromptGen || !releaseNotifyBox.checked) return;
    }
    if (perm !== "granted") {
      releaseNotifyBox.checked = false;
      setJarvisReleaseNotifyEnabled(false);
      toast("Allow browser notifications to enable audio-release automation", "error");
      return;
    }
    setJarvisReleaseNotifyEnabled(true);
  });

  const startProfile = cfg.start;
  const agentSel = h(
    "select",
    { "aria-label": "Default agent for voice-created sessions" },
    h("option", { value: "", selected: !startProfile?.agent }, "Off (require picking in UI)"),
    ...agents.map((a) => h("option", { value: a, selected: startProfile?.agent === a }, a)),
  ) as HTMLSelectElement;

  const dirInput = h("input", {
    type: "text",
    placeholder: "~ or /path/to/folder",
    value: startProfile?.dir ?? "",
    autocapitalize: "off",
    autocorrect: "off",
    spellcheck: "false",
  }) as HTMLInputElement;

  let chosenModel = startProfile?.model ?? "";
  let modelReq = 0;
  const picker = modelSelect((m) => {
    chosenModel = m;
    save();
  });

  const profileFields = h("div", { class: "jv-profile-fields", hidden: !agentSel.value });
  const labelBoxes = allLabels.map((l) => {
    const box = h("input", {
      type: "checkbox",
      value: l,
      checked: Boolean(startProfile?.labels.includes(l)),
    }) as HTMLInputElement;
    return { l, box, row: h("label", { class: "check-row" }, box, h("span", null, labelName(l))) };
  });

  function refreshModels() {
    const agent = agentSel.value;
    profileFields.hidden = !agent;
    if (!agent) {
      picker.setModels([], "", { resetSearch: true });
      picker.setDisabled(true);
      return;
    }
    const mine = ++modelReq;
    picker.setModels([], chosenModel, { defaultLabel: "Default (loading…)", resetSearch: true });
    picker.setDisabled(true);
    const folder = dirInput.value.trim();
    conn.send({
      t: "models",
      agent,
      req: mine,
      ...(folder ? { dir: folder } : {}),
      ...(chosenModel ? { model: chosenModel } : {}),
    });
  }

  const offMsg = conn.on((m: ServerMsg) => {
    if (m.t === "tree") {
      syncVoiceSection();
      speakerRecognition.handleTree();
      return;
    }
    if (speakerRecognition.handleMessage(m)) return;
    if (m.t === "models" && m.req === modelReq) {
      picker.setModels(m.models, chosenModel);
      picker.setDisabled(false);
      return;
    }
    if (!testingService) return;
    if (m.t === "voice.test_audio") {
      resetTestBtn();
      void playPcm16Preview(m.pcm16, m.sample_rate).catch((e) =>
        toast(e instanceof Error ? e.message : "Could not play voice preview", "error"),
      );
    } else if (m.t === "voice.test_error") {
      resetTestBtn();
      toast(m.text, "error");
      if (conn.online) conn.send({ t: "voice_probe" });
    }
  });

  const bare = (f: string) => f.replace(/\/+$/, "");
  const knownFolders = (typed: string) =>
    (initialTree?.folders ?? [])
      .map((f) => (typed.startsWith("~") && initialTree?.home && (f === initialTree.home || f.startsWith(`${initialTree.home}/`)) ? `~${f.slice(initialTree.home.length)}` : f))
      .filter((f) => f.toLowerCase().startsWith(typed.toLowerCase()) && bare(f) !== bare(typed))
      .map((f) => `${bare(f)}/`);

  const completion = pathCompletion(dirInput, { folder: { known: knownFolders } }, () => {
    if (agentSel.value) refreshModels();
    save();
  });

  agentSel.addEventListener("change", () => {
    chosenModel = "";
    if (agentSel.value && !dirInput.value.trim()) dirInput.value = "~";
    refreshModels();
  });
  dirInput.addEventListener("change", () => {
    if (agentSel.value) refreshModels();
  });
  refreshModels();
  syncVoiceSection();

  profileFields.append(
    h("label", null, "Model", picker.el),
    h("label", null, "Folder", clearable(dirInput), completion.box),
  );
  if (labelBoxes.length) {
    profileFields.append(
      h("div", { class: "jv-profile-labels" }, h("span", { class: "field-label" }, "Labels"), h("div", { class: "check-list" }, ...labelBoxes.map((b) => b.row))),
    );
  }

  const historyBox = h("input", { type: "checkbox", checked: cfg.history ?? false }) as HTMLInputElement;
  const historyBtn = h("button", { type: "button", hidden: !cfg.history, onclick: () => openJarvisHistory() }, "Open history");

  /** What the server was last given, so that only a change is sent. */
  let sent: JarvisSettings = {
    wake_phrases: cfg.wake_phrases,
    sleep_phrases: cfg.sleep_phrases,
    checkin_secs: cfg.checkin_secs,
    chatter_cap_secs: cfg.chatter_cap_secs,
    speaker_gate_enabled: speakerRecognition.enabledInput.checked,
    speaker_gate_threshold: Number(speakerRecognition.thresholdInput.value),
    start: startProfile ?? null,
    history: cfg.history ?? false,
  };
  const errors = new Map<HTMLElement, HTMLElement>();
  /** `value` if it is allowed; else says why not under its field, and gives the one in use. */
  function checked<T>(field: HTMLElement, value: T, ok: boolean, inUse: T, problem: string): T {
    errors.get(field)?.remove();
    errors.delete(field);
    if (ok) return value;
    const note = h("p", { class: "form-error", role: "alert" }, problem);
    errors.set(field, note);
    (field.closest(".jv-two-col") ?? field.closest("label") ?? field).after(note);
    return inUse;
  }

  function save() {
    const wake = parsePhraseList(wakeInput.value);
    const sleep = parsePhraseList(sleepInput.value);
    const checkin = Number(checkinInput.value);
    const chatter = Number(chatterInput.value);
    const threshold = Number(speakerRecognition.thresholdInput.value);
    const agent = agentSel.value;
    const dir = dirInput.value.trim();
    const within = (n: number, min: number, max: number) => Number.isInteger(n) && n >= min && n <= max;
    const next: JarvisSettings = {
      wake_phrases: checked(wakeInput, wake, within(wake.length, 1, 8), sent.wake_phrases, "Enter 1 to 8 wake phrases."),
      sleep_phrases: checked(sleepInput, sleep, sleep.length <= 12, sent.sleep_phrases, "Enter at most 12 sleep phrases."),
      checkin_secs: checked(
        checkinInput,
        checkin,
        checkinInput.value !== "" && (checkin === 0 || within(checkin, 15, 180)),
        sent.checkin_secs,
        "Check-in delay must be 0 (off) or 15–180 seconds.",
      ),
      chatter_cap_secs: checked(
        chatterInput,
        chatter,
        within(chatter, 60, 600),
        sent.chatter_cap_secs,
        "Idle chatter cap must be 60–600 seconds.",
      ),
      speaker_gate_enabled: speakerRecognition.enabledInput.checked,
      speaker_gate_threshold: checked(
        speakerRecognition.thresholdInput,
        threshold,
        within(threshold, 30, 95),
        sent.speaker_gate_threshold,
        "Minimum confidence must be 30–95%.",
      ),
      start: checked(
        dirInput,
        agent ? { agent, model: chosenModel, dir, labels: labelBoxes.filter((b) => b.box.checked).map((b) => b.l) } : null,
        !agent || dir !== "",
        sent.start,
        "Enter a folder for the default start profile.",
      ),
      history: historyBox.checked,
    };
    historyBtn.hidden = !historyBox.checked;
    if (JSON.stringify(next) === JSON.stringify(sent)) return;
    if (!conn.online) {
      toast("Not saved: mobimux is disconnected", "error");
      return;
    }
    sent = next;
    conn.send({ t: "jarvis_settings_set", jarvis: next });
  }

  const form = h(
    "form",
    {
      class: "sheet-form jv-settings-form",
      onchange: save,
      onsubmit: (e: Event) => {
        e.preventDefault();
        save();
      },
    },
    h("h2", null, "Jarvis"),
    statusBox,
    fallbackNote,
    h("h3", null, "Audio (this device)"),
    audioChoices(notifyJarvisAudioChanged),
    voiceHint,
    voiceLabel,
    speakerRecognition.el,
    h("label", null, "Wake phrases (comma or line separated)", clearable(wakeInput)),
    h("label", null, "Sleep phrases (comma or line separated)", clearable(sleepInput)),
    h(
      "div",
      { class: "jv-two-col" },
      h("label", null, "Quiet check-in (s, 0 = off)", checkinInput),
      h("label", null, "Chatter cap (s)", chatterInput),
    ),
    h("h3", null, "Chimes (this device)"),
    h("div", { class: "jv-inline-row" }, soundSelect, testChimeBtn),
    customBox,
    h("label", { class: "check-row" }, sleepToneBox, h("span", null, "Play subtle tones when Jarvis hears a prompt or returns to Standby")),
    h("label", { class: "check-row" }, releaseNotifyBox, h("span", null, "Notify when Jarvis releases audio (for device automation)")),
    h(
      "p",
      { class: "hint" },
      'Posts a silent, auto-clearing notification ("Jarvis audio released" · "Jarvis muted" or "Jarvis ended") when you tap Mute or End, so Samsung Modes and Routines or Android automation apps can resume music.',
    ),
    jarvisConnections(),
    h("h3", null, "Voice-created sessions"),
    h(
      "p",
      { class: "hint" },
      'Used when you say "start new <name> session". Leave off to allow switching only.',
    ),
    h("label", null, "Default agent", agentSel),
    profileFields,
    h("h3", null, "History"),
    h("label", { class: "check-row" }, historyBox, h("span", null, "Keep a history of what Jarvis hears and does")),
    h(
      "p",
      { class: "hint" },
      "For finding out why Jarvis got something wrong. The words are kept for a day, on your own mobimux only; switching this off deletes them. It also adds “That went wrong” to Jarvis, which saves the last half minute of sound for a week. No sound is saved unless you tap it.",
    ),
    h("div", { class: "jv-inline-row" }, historyBtn),
    h("h3", null, "Read aloud fallback"),
    speedHint,
    h("label", null, "Speed ", speedValue, speed),
  );

  void openSheet(form).done.then(() => {
    sheetOpen = false;
    releaseNotifyPromptGen++;
    testingService = false;
    offMsg();
    offTestStatus();
    offLockPreview();
    document.removeEventListener("visibilitychange", onHide);
    stopPcm16Preview();
    speakerRecognition.dispose();
    completion.stop();
    onClosed?.();
  });
}
