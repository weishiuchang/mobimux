import {
  JARVIS_RELEASE_NOTIFY_DISMISS_MS,
  JARVIS_RELEASE_NOTIFY_TAG,
  JARVIS_RELEASE_NOTIFY_TITLE,
  jarvisReleaseNotifyBody,
  jarvisReleaseNotifyEnabled,
  setJarvisReleaseNotifyEnabled,
  type JarvisAudioReleaseReason,
} from "./jarvisstate.js";

export {
  JARVIS_RELEASE_NOTIFY_DISMISS_MS,
  JARVIS_RELEASE_NOTIFY_TAG,
  JARVIS_RELEASE_NOTIFY_TITLE,
  jarvisReleaseNotifyBody,
  jarvisReleaseNotifyEnabled,
  setJarvisReleaseNotifyEnabled,
  type JarvisAudioReleaseReason,
};

export interface AudioElementLike {
  loop: boolean;
  volume: number;
  muted: boolean;
  preload: string;
  setAttribute?: (name: string, value: string) => void;
  play: () => void | Promise<void>;
}

export interface ReleaseNotificationLike {
  close: () => void;
}

export interface ServiceWorkerRegistrationLike {
  active?: unknown;
  showNotification?: (title: string, options?: NotificationOptions) => Promise<void>;
  getNotifications?: (filter?: { tag?: string }) => Promise<ReleaseNotificationLike[]>;
}

export interface ReleaseNotifyEnv {
  enabled?: () => boolean;
  permission?: () => NotificationPermission | "unsupported";
  getRegistration?: () => Promise<ServiceWorkerRegistrationLike | null | undefined>;
  waitForReadyRegistration?: () => Promise<ServiceWorkerRegistrationLike | null | undefined>;
  createNotification?: (title: string, options: NotificationOptions) => ReleaseNotificationLike;
  dismissMs?: number;
  setTimer?: (fn: () => void, ms: number) => ReturnType<typeof setTimeout>;
  clearTimer?: (id: ReturnType<typeof setTimeout>) => void;
}

let releaseNotifySeq = 0;
let releaseCloseTimer: ReturnType<typeof setTimeout> | null = null;
let releaseClearTimer: ((id: ReturnType<typeof setTimeout>) => void) | null = null;
let activeFallbackNotification: ReleaseNotificationLike | null = null;
let activeSwRegistration: ServiceWorkerRegistrationLike | null = null;
let hasActiveReleaseNotification = false;

function defaultGetRegistration(): Promise<ServiceWorkerRegistrationLike | null | undefined> {
  if (typeof navigator === "undefined" || !("serviceWorker" in navigator)) {
    return Promise.resolve(null);
  }
  try {
    return navigator.serviceWorker.getRegistration();
  } catch {
    return Promise.resolve(null);
  }
}

function defaultWaitForReadyRegistration(): Promise<ServiceWorkerRegistrationLike | null | undefined> {
  if (typeof navigator === "undefined" || !("serviceWorker" in navigator)) {
    return Promise.resolve(null);
  }
  try {
    return navigator.serviceWorker.ready;
  } catch {
    return Promise.resolve(null);
  }
}

function defaultPermission(): NotificationPermission | "unsupported" {
  return typeof Notification === "undefined" ? "unsupported" : Notification.permission;
}

function clearPendingCloseTimer() {
  if (releaseCloseTimer !== null) {
    (releaseClearTimer ?? clearTimeout)(releaseCloseTimer);
    releaseCloseTimer = null;
    releaseClearTimer = null;
  }
}

async function resolveActiveRegistration(
  env: ReleaseNotifyEnv,
): Promise<ServiceWorkerRegistrationLike | null> {
  const getReg = env.getRegistration ?? defaultGetRegistration;
  const reg = await getReg();
  if (!reg) return null;
  if (reg.active) return reg;
  // On first load (especially Android Chrome, where `new Notification()` throws TypeError),
  // `getRegistration()` can return an installing worker before activation; only wait on `ready`
  // when a registration already exists so non-SW environments never hang.
  const waitReady = env.waitForReadyRegistration ?? defaultWaitForReadyRegistration;
  return (await waitReady()) ?? null;
}

async function closeRegistrationNotifications(
  reg: ServiceWorkerRegistrationLike | null | undefined,
  expectedSeq: number,
) {
  if (!reg?.getNotifications || expectedSeq !== releaseNotifySeq) return;
  try {
    const list = await reg.getNotifications({ tag: JARVIS_RELEASE_NOTIFY_TAG });
    if (expectedSeq !== releaseNotifySeq) return;
    for (const item of list) {
      try {
        item.close();
      } catch {
        // Ignore notifications already dismissed by the OS.
      }
    }
    if (expectedSeq === releaseNotifySeq) {
      hasActiveReleaseNotification = false;
      if (activeSwRegistration === reg) activeSwRegistration = null;
    }
  } catch {
    // Best-effort cleanup only.
  }
}

/** Dismisses any active Jarvis audio-release notification and cancels pending auto-close timers. */
export function cancelJarvisReleaseNotification(env: ReleaseNotifyEnv = {}): void {
  const hadActive = hasActiveReleaseNotification;
  const prevReg = activeSwRegistration;
  const seq = ++releaseNotifySeq;
  hasActiveReleaseNotification = false;
  activeSwRegistration = null;
  clearPendingCloseTimer();
  const fallback = activeFallbackNotification;
  activeFallbackNotification = null;
  try {
    fallback?.close();
  } catch {
    // Ignore close errors.
  }
  const isEnabled = env.enabled ?? jarvisReleaseNotifyEnabled;
  if (!hadActive && !prevReg && !isEnabled()) return;
  if (prevReg) {
    void closeRegistrationNotifications(prevReg, seq);
    return;
  }
  void resolveActiveRegistration(env)
    .then((reg) => closeRegistrationNotifications(reg, seq))
    .catch(() => {});
}

/** Posts a silent, best-effort auto-dismissing local notification when Jarvis explicitly releases
 * audio so device automation (Samsung Modes and Routines, Tasker, MacroDroid) can resume music. */
export async function notifyJarvisAudioReleased(
  reason: JarvisAudioReleaseReason,
  env: ReleaseNotifyEnv = {},
): Promise<boolean> {
  const isEnabled = env.enabled ?? jarvisReleaseNotifyEnabled;
  if (!isEnabled()) return false;
  const getPermission = env.permission ?? defaultPermission;
  if (getPermission() !== "granted") return false;

  const seq = ++releaseNotifySeq;
  hasActiveReleaseNotification = true;
  clearPendingCloseTimer();
  const prevFallback = activeFallbackNotification;
  activeFallbackNotification = null;
  try {
    prevFallback?.close();
  } catch {
    // Ignore close errors.
  }

  const options = {
    body: jarvisReleaseNotifyBody(reason),
    tag: JARVIS_RELEASE_NOTIFY_TAG,
    silent: true,
    renotify: true,
    icon: "/mobimux-192.png",
    badge: "/badge-96.png",
    data: { kind: "jarvis-release", reason },
  } as NotificationOptions;

  const dismissMs = env.dismissMs ?? JARVIS_RELEASE_NOTIFY_DISMISS_MS;
  const setTimerFn = env.setTimer ?? setTimeout;
  const clearTimerFn = env.clearTimer ?? clearTimeout;

  try {
    const reg = await resolveActiveRegistration(env);
    if (seq !== releaseNotifySeq) return false;
    if (reg?.active && typeof reg.showNotification === "function") {
      activeSwRegistration = reg;
      await reg.showNotification(JARVIS_RELEASE_NOTIFY_TITLE, options);
      if (seq !== releaseNotifySeq) {
        // Only dismiss if cancelled while in flight; if a newer release notification superseded
        // this one, closing the shared tag would wipe out the newer notification.
        if (!hasActiveReleaseNotification) {
          await closeRegistrationNotifications(reg, releaseNotifySeq);
        }
        return false;
      }
      releaseClearTimer = clearTimerFn;
      releaseCloseTimer = setTimerFn(() => {
        if (seq !== releaseNotifySeq) return;
        releaseCloseTimer = null;
        releaseClearTimer = null;
        void closeRegistrationNotifications(reg, seq);
      }, dismissMs);
      return true;
    }
  } catch {
    // Fall through to window Notification when ServiceWorker showNotification is unavailable.
  }

  if (seq !== releaseNotifySeq) return false;
  const createNotification =
    env.createNotification ??
    (typeof Notification === "function"
      ? (title: string, opts: NotificationOptions) => new Notification(title, opts)
      : null);
  if (!createNotification) {
    if (seq === releaseNotifySeq) hasActiveReleaseNotification = false;
    return false;
  }

  try {
    const notif = createNotification(JARVIS_RELEASE_NOTIFY_TITLE, options);
    if (seq !== releaseNotifySeq) {
      if (!hasActiveReleaseNotification) notif.close();
      return false;
    }
    activeFallbackNotification = notif;
    releaseClearTimer = clearTimerFn;
    releaseCloseTimer = setTimerFn(() => {
      if (seq !== releaseNotifySeq) return;
      releaseCloseTimer = null;
      releaseClearTimer = null;
      hasActiveReleaseNotification = false;
      if (activeFallbackNotification === notif) activeFallbackNotification = null;
      try {
        notif.close();
      } catch {
        // Ignore already-closed notification.
      }
    }, dismissMs);
    return true;
  } catch {
    if (seq === releaseNotifySeq) hasActiveReleaseNotification = false;
    return false;
  }
}

export class AudioFocusHolder {
  private readonly el: AudioElementLike | null;
  private wanted = false;

  constructor(options: { src?: string; createAudio?: (src: string) => AudioElementLike } = {}) {
    const src = options.src ?? "/jarvis-focus.wav";
    this.el = options.createAudio
      ? options.createAudio(src)
      : typeof Audio !== "undefined"
        ? new Audio(src)
        : null;
    // Loaded ahead, so that waking Jarvis stops the music without waiting for the network.
    if (this.el) this.el.preload = "auto";
  }

  acquire() {
    this.wanted = true;
    const el = this.el;
    if (!el) return;
    el.loop = true;
    el.volume = 1;
    el.muted = false;
    el.setAttribute?.("playsinline", "");
    try {
      const playing = el.play();
      if (playing) void Promise.resolve(playing).catch(() => {});
    } catch {
      // Autoplay policy can reject either synchronously or through the returned Promise.
    }
  }

  /** Lets the clip play to its end, at most its 0.2 s away. Chrome on Android gives the focus back
   * only then: it keeps it for a clip that is merely paused, and the music would not come back. */
  release() {
    this.wanted = false;
    if (this.el) this.el.loop = false;
  }

  get active(): boolean {
    return this.wanted;
  }
}
