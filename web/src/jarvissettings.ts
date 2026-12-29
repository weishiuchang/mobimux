// Jarvis settings popup, pure state/banner helpers, and session-creation handoff hook.
// Shared between Settings -> Jarvis and the #/jarvis gear button.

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
import {
  activeJarvisSettings,
  armJarvisLaunch,
  consumeJarvisLaunch,
  jarvisBannerText,
  jarvisSettingsSearchText,
  jarvisSettingsSummary,
  DEFAULT_JARVIS_SETTINGS,
  nextJarvisModeOnMuteToggle,
  nextJarvisModeOnTeardown,
  type JarvisViewMode,
} from "./jarvisstate";
import { conn } from "./conn";
import { clearable, h, toast } from "./dom";
import { modelSelect } from "./modelselect";
import { pathCompletion } from "./pathcomplete";
import { openSheet } from "./sheet";
import { currentTree } from "./tree";
import type { JarvisSettings, ServerMsg } from "./types";
import {
  audioConstraintsForRoute,
  createUnlockedAudioContext,
  isAndroidDevice,
  setVoiceAudioRoute,
  voiceAudioRoute,
  type VoiceAudioRoute,
} from "./voiceaudio";
import { activeServiceVoice, formatVoiceName } from "./voicestatus";

export {
  activeJarvisSettings,
  consumeJarvisLaunch,
  jarvisBannerText,
  jarvisSettingsSearchText,
  jarvisSettingsSummary,
  DEFAULT_JARVIS_SETTINGS,
  nextJarvisModeOnMuteToggle,
  nextJarvisModeOnTeardown,
  type JarvisViewMode,
};

/** Opens Jarvis mode attached to `pane` and immediately begins listening. */
export function launchJarvisForPane(pane: string): void {
  const key = pane.trim();
  if (!key) return;
  try {
    localStorage.setItem("mobimux.jarvis.pane", key);
  } catch {
    // ignore storage errors
  }
  const { halfDuplex } = audioConstraintsForRoute(isAndroidDevice(), voiceAudioRoute());
  const preCtx = createUnlockedAudioContext(halfDuplex);
  armJarvisLaunch(key, true, Date.now(), preCtx);
  location.hash = "#/jarvis";
}

// One-shot hook so starting a new session from #/jarvis's "+ Start new…" sheet attaches it in
// Jarvis mode instead of navigating away to #/chat/<pane>.
let pendingCreateAttach: ((pane: string) => void) | null = null;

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

/** Opens the Jarvis settings sheet (shared between Settings -> Jarvis and #/jarvis gear). */
export function openJarvisSettings(onRouteChanged?: (route: VoiceAudioRoute) => void) {
  const tree = currentTree();
  const cfg = activeJarvisSettings(tree);
  const agents = tree?.agents ?? [];
  const allLabels = tree?.labels ?? [];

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

  // Device-local chime settings (saved immediately on this device).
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

  // Shared speaker voice selector (same global voice as Settings -> Voice; updates live).
  let voiceField: HTMLElement | null = null;
  const voiceInfo = tree?.voice;
  if (voiceInfo?.ready && voiceInfo.voices.length) {
    const activeVoice = activeServiceVoice(voiceInfo, tree?.settings.voice);
    const voiceSel = h(
      "select",
      { "aria-label": "Voice" },
      ...voiceInfo.voices.map((v) => h("option", { value: v, selected: v === activeVoice }, formatVoiceName(v))),
    ) as HTMLSelectElement;
    voiceSel.addEventListener("change", () => {
      conn.send({ t: "voice_set", voice: voiceSel.value });
    });
    voiceField = h("label", null, "Voice", voiceSel);
  }

  // Device-local Android audio route selector (Echo-cancelled full-duplex vs Loud speaker half-duplex).
  let routeField: HTMLElement | null = null;
  if (isAndroidDevice()) {
    const routeSel = h(
      "select",
      { "aria-label": "Android audio route" },
      h("option", { value: "earpiece", selected: voiceAudioRoute() === "earpiece" }, "Echo-cancelled (full-duplex)"),
      h("option", { value: "speaker", selected: voiceAudioRoute() === "speaker" }, "Loud speaker (half-duplex)"),
    ) as HTMLSelectElement;
    routeSel.addEventListener("change", () => {
      const next = setVoiceAudioRoute(routeSel.value === "speaker" ? "speaker" : "earpiece");
      onRouteChanged?.(next);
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

  // Explicit default start profile for voice session creation (`start new '<name>' session`).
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

  const offModels = conn.on((m: ServerMsg) => {
    if (m.t !== "models" || m.req !== modelReq) return;
    picker.setModels(m.models, chosenModel);
    picker.setDisabled(false);
  });

  const bare = (f: string) => f.replace(/\/+$/, "");
  const knownFolders = (typed: string) =>
    (tree?.folders ?? [])
      .map((f) => (typed.startsWith("~") && tree?.home && (f === tree.home || f.startsWith(`${tree.home}/`)) ? `~${f.slice(tree.home.length)}` : f))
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
    h("h2", null, "Jarvis settings"),
    voiceField,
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
    h("label", { class: "check-row" }, sleepToneBox, h("span", null, "Play subtle tone when returning to Standby")),
    routeField,
    h("h3", null, "Voice-created sessions"),
    h(
      "p",
      { class: "hint" },
      'Used when you say "start new <name> session". Leave off to allow switching only.',
    ),
    h("label", null, "Default agent", agentSel),
    profileFields,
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
    offModels();
    completion.stop();
  });
}
