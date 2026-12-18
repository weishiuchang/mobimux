// Pure status and summary helpers for Settings -> Voice.

export type VoiceKind = "local" | "hosted";

export interface VoiceInfoLike {
  kind?: VoiceKind;
  ready: boolean;
  voices: string[];
  default_voice: string;
}

export interface VoiceStatusView {
  kind: VoiceKind;
  healthy: boolean;
  source: "Local" | "Hosted";
  label: string;
  fallbackHint: string | null;
}

export function formatVoiceName(name: string): string {
  return name
    .split(/[_\s-]+/)
    .filter(Boolean)
    .map((part) => part[0].toUpperCase() + part.slice(1))
    .join(" ");
}

export function activeServiceVoice(voice: VoiceInfoLike | undefined, savedVoice?: string): string {
  if (!voice?.ready || !voice.voices.length) return "";
  const saved = (savedVoice ?? "").trim().toLowerCase();
  if (saved && voice.voices.includes(saved)) return saved;
  if (voice.default_voice && voice.voices.includes(voice.default_voice)) return voice.default_voice;
  return voice.voices[0];
}

/** Returns green/red health metadata when a local or hosted voice service is configured, or null
 * when neither is configured (browser speech only). */
export function voiceStatus(voice: VoiceInfoLike | undefined): VoiceStatusView | null {
  if (!voice) return null;
  const kind: VoiceKind = voice.kind === "hosted" ? "hosted" : "local";
  const healthy = Boolean(voice.ready && voice.voices.length);
  if (kind === "hosted") {
    return {
      kind,
      healthy,
      source: "Hosted",
      label: healthy ? "Hosted voice · Healthy" : "Hosted voice · Offline",
      fallbackHint: healthy ? null : "Hosted voice is offline — using browser speech.",
    };
  }
  return {
    kind,
    healthy,
    source: "Local",
    label: healthy ? "Local voice models · Healthy" : "Local voice models · Offline",
    fallbackHint: healthy ? null : "Local voice models are offline — using browser speech.",
  };
}

export function voiceRowSummary(
  voice: VoiceInfoLike | undefined,
  savedVoice: string | undefined,
  browserAvailable: boolean,
  rate: number,
): string {
  const status = voiceStatus(voice);
  if (status) {
    if (status.healthy) {
      const picked = activeServiceVoice(voice, savedVoice);
      return picked ? `${status.source} · ${formatVoiceName(picked)}` : `${status.source} · Healthy`;
    }
    return `${status.source} · Offline`;
  }
  return browserAvailable ? `Speed ${rate.toFixed(1)}×` : "Not available in this browser";
}
