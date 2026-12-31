// The choice of how Jarvis sounds on this device, for Jarvis's own sheet and Settings → Jarvis.
import { h } from "./dom";
import { handsetIcon, micIcon, plusIcon, speakerIcon } from "./icons";
import {
  isAndroidDevice,
  listAudioOutputs,
  setVoiceAudioRoute,
  setVoiceOutputDeviceId,
  supportsAudioOutputSelection,
  type VoiceAudioRoute,
  voiceAudioRoute,
  voiceOutputDeviceId,
} from "./voiceaudio";

/** What was chosen: Android's audio mode, or an output device and its name. */
export type AudioChange = { kind: "route" } | { kind: "output"; id: string; label: string };

const ROUTES: Array<{ id: VoiceAudioRoute; label: string; sub: string; icon: () => SVGSVGElement }> = [
  {
    id: "auto",
    label: "Jarvis on this device",
    sub: "Music plays on your Bluetooth speaker. Jarvis answers from this device.",
    icon: micIcon,
  },
  {
    id: "media",
    label: "All on Bluetooth",
    sub: "Music and Jarvis both play on your Bluetooth speaker.",
    icon: speakerIcon,
  },
  {
    id: "call",
    label: "All on this device",
    sub: "Music and Jarvis both play on this device while Jarvis is on.",
    icon: handsetIcon,
  },
];

function row(icon: Node, label: string, sub: string | undefined, selected: boolean, onclick: () => void): HTMLElement {
  return h(
    "button",
    { type: "button", class: `jv-pick-row${selected ? " is-selected" : ""}`, "aria-pressed": String(selected), onclick },
    h("span", { class: "jv-pick-icon" }, icon),
    h(
      "span",
      { class: "jv-pick-text" },
      h("span", { class: "jv-pick-name" }, label),
      sub ? h("span", { class: "jv-pick-sub" }, sub) : null,
    ),
    selected ? h("span", { class: "jv-pick-check" }, "✓") : null,
  );
}

/** The list of choices, which saves the one tapped and then tells `onChange`. */
export function audioChoices(onChange: (change: AudioChange) => void): HTMLElement {
  const list = h("div", { class: "jv-pick-list" });
  const android = isAndroidDevice();
  const canPickSink = supportsAudioOutputSelection();

  const pickOutput = (id: string, label: string) => {
    setVoiceOutputDeviceId(id);
    void render();
    onChange({ kind: "output", id, label });
  };

  async function render() {
    const devices = canPickSink ? (await listAudioOutputs()).filter((d) => d.id) : [];
    const items: HTMLElement[] = [];
    if (android) {
      items.push(h("div", { class: "jv-pick-section" }, "Where sound plays"));
      for (const r of ROUTES) {
        items.push(
          row(r.icon(), r.label, r.sub, voiceAudioRoute() === r.id, () => {
            setVoiceAudioRoute(r.id);
            void render();
            onChange({ kind: "route" });
          }),
        );
      }
      items.push(h("p", { class: "hint" }, "With no Bluetooth speaker connected, everything plays on this device."));
    }
    // Chrome on Android has only the system default: a list of one is no choice.
    if (canPickSink && !(android && !devices.length)) {
      if (android) items.push(h("div", { class: "jv-pick-section" }, "Output device"));
      const current = voiceOutputDeviceId();
      const system = { id: "", label: "System default", sub: "Follows your OS or Bluetooth default output" };
      for (const d of [system, ...devices.map((d) => ({ ...d, sub: undefined }))]) {
        items.push(row(speakerIcon(), d.label, d.sub, current === d.id, () => pickOutput(d.id, d.label)));
      }
      const md = navigator.mediaDevices as MediaDevices & { selectAudioOutput?: () => Promise<MediaDeviceInfo> };
      if (typeof md?.selectAudioOutput === "function") {
        items.push(
          row(plusIcon(), "Choose another speaker…", undefined, false, () => {
            md.selectAudioOutput!().then(
              (d) => d.deviceId && pickOutput(d.deviceId, d.label || "Selected speaker"),
              () => {}, // The user closed the browser's own picker.
            );
          }),
        );
      }
      if (!devices.length) {
        items.push(h("p", { class: "hint" }, "Every speaker is listed once the microphone may be used."));
      }
    } else if (!android) {
      items.push(
        h(
          "p",
          { class: "hint" },
          "This browser follows your system or Bluetooth speaker output. Switch outputs from your device's audio menu.",
        ),
      );
    }
    list.replaceChildren(...items);
  }
  void render();
  return list;
}
