// Unified Jarvis & voice settings sheet, shared between Settings -> Jarvis and the Jarvis
// hoverover sheet's gear button, plus the one-shot session-creation attach hook.

import { conn } from "./conn";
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
import { notifyJarvisAudioRouteChanged } from "./jarvisoverlay";
import {
  activeJarvisSettings,
  jarvisReleaseNotifyEnabled,
  setJarvisReleaseNotifyEnabled,
} from "./jarvisstate";
import { modelSelect } from "./modelselect";
import { pathCompletion } from "./pathcomplete";
import { openSheet } from "./sheet";
import { canSpeak, setVoiceRate, speak, voiceRate } from "./speak";
import { currentTree } from "./tree";
import type { JarvisSettings, ServerMsg } from "./types";
import {
  isAndroidDevice,
  playPcm16Preview,
  setVoiceAudioRoute,
  stopPcm16Preview,
  unlockPreviewAudio,
  voiceAudioRoute,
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

/** Opens the unified Jarvis & voice settings sheet. */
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

  let routeField: HTMLElement | null = null;
  if (isAndroidDevice()) {
    const routeSel = h(
      "select",
      { "aria-label": "Android audio route" },
      h("option", { value: "earpiece", selected: voiceAudioRoute() === "earpiece" }, "Echo-cancelled (full-duplex)"),
      h("option", { value: "speaker", selected: voiceAudioRoute() === "speaker" }, "Loud speaker (half-duplex)"),
    ) as HTMLSelectElement;
    routeSel.addEventListener("change", () => {
      setVoiceAudioRoute(routeSel.value === "speaker" ? "speaker" : "earpiece");
      notifyJarvisAudioRouteChanged();
    });
    routeField = h(
      "label",
      null,
      "Audio route (this Android device)",
      routeSel,
      h(
        "span",
        { class: "hint" },
        "Echo-cancelled enables voice Stop barge-in (Android uses call volume); Loud speaker keeps phone loudspeaker & media volume.",
      ),
    );
  }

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
  });

  const profileFields = h("div", { class: "jv-profile-fields", hidden: !agentSel.value });
  const labelBoxes = allLabels.map((l) => {
    const box = h("input", {
      type: "checkbox",
      value: l,
      checked: Boolean(startProfile?.labels.includes(l)),
    }) as HTMLInputElement;
    return { l, box, row: h("label", { class: "check-row" }, box, h("span", null, l)) };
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
      return;
    }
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

  const errEl = h("p", { class: "form-error", role: "alert", hidden: true });

  const form = h(
    "form",
    {
      class: "sheet-form jv-settings-form",
      onsubmit: (e: Event) => {
        e.preventDefault();
        errEl.hidden = true;
        const wake_phrases = parsePhraseList(wakeInput.value);
        const sleep_phrases = parsePhraseList(sleepInput.value);
        const checkin_secs = Number(checkinInput.value);
        const chatter_cap_secs = Number(chatterInput.value);

        if (wake_phrases.length < 1 || wake_phrases.length > 8) {
          errEl.textContent = "Enter 1 to 8 wake phrases.";
          errEl.hidden = false;
          return;
        }
        if (sleep_phrases.length > 12) {
          errEl.textContent = "Enter at most 12 sleep phrases.";
          errEl.hidden = false;
          return;
        }
        if (!Number.isInteger(checkin_secs) || (checkin_secs !== 0 && (checkin_secs < 15 || checkin_secs > 180))) {
          errEl.textContent = "Check-in delay must be 0 (off) or 15–180 seconds.";
          errEl.hidden = false;
          return;
        }
        if (!Number.isInteger(chatter_cap_secs) || chatter_cap_secs < 60 || chatter_cap_secs > 600) {
          errEl.textContent = "Idle chatter cap must be 60–600 seconds.";
          errEl.hidden = false;
          return;
        }
        const agent = agentSel.value.trim();
        const dir = dirInput.value.trim();
        if (agent && !dir) {
          errEl.textContent = "Enter a folder for the default start profile.";
          errEl.hidden = false;
          return;
        }
        const next: JarvisSettings = {
          wake_phrases,
          sleep_phrases,
          checkin_secs,
          chatter_cap_secs,
          start: agent
            ? {
                agent,
                model: picker.value().trim(),
                dir,
                labels: labelBoxes.filter((b) => b.box.checked).map((b) => b.l),
              }
            : null,
        };
        conn.send({ t: "jarvis_settings_set", jarvis: next });
        void close();
      },
    },
    h("h2", null, "Jarvis"),
    statusBox,
    fallbackNote,
    voiceHint,
    voiceLabel,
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
    routeField,
    h("h3", null, "Voice-created sessions"),
    h(
      "p",
      { class: "hint" },
      'Used when you say "start new <name> session". Leave off to allow switching only.',
    ),
    h("label", null, "Default agent", agentSel),
    profileFields,
    h("h3", null, "Read aloud fallback"),
    speedHint,
    h("label", null, "Speed ", speedValue, speed),
    errEl,
    h(
      "div",
      { class: "sheet-actions" },
      h("button", { type: "button", onclick: () => void close() }, "Cancel"),
      h("button", { type: "submit", class: "primary" }, "Save"),
    ),
  );

  const close = openSheet(form);
  void close.done.then(() => {
    sheetOpen = false;
    releaseNotifyPromptGen++;
    testingService = false;
    offMsg();
    offTestStatus();
    offLockPreview();
    document.removeEventListener("visibilitychange", onHide);
    stopPcm16Preview();
    completion.stop();
    onClosed?.();
  });
}
