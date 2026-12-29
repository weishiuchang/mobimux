// Screen Wake Lock controller for keeping phones and tablets from locking while Jarvis listens.
// Re-acquires automatically when Android/browser chrome drops the sentinel on focus changes,
// notification-shade swipes, or transient startup errors, without ever leaking timers or sentinels.

export type WakeLockState = "idle" | "held" | "blocked" | "unsupported";

export interface WakeLockLike {
  request(type: "screen"): Promise<WakeLockSentinelLike>;
}

export interface WakeLockSentinelLike {
  readonly released?: boolean;
  release(): Promise<void>;
  addEventListener(type: "release", listener: () => void, options?: AddEventListenerOptions): void;
  removeEventListener?(type: "release", listener: () => void): void;
}

export interface ScreenWakeLockEnv {
  wakeLock?: WakeLockLike | null;
  isHidden: () => boolean;
  now?: () => number;
  addListener: (target: "window" | "document", type: string, fn: () => void, opts?: AddEventListenerOptions) => void;
  removeListener: (target: "window" | "document", type: string, fn: () => void) => void;
  setTimeout: (fn: () => void, ms: number) => number;
  clearTimeout: (id: number) => void;
}

const RETRY_DELAYS_MS = [300, 1000, 3000];
const STABLE_HOLD_MS = 10_000;

function defaultEnv(): ScreenWakeLockEnv {
  const nav = typeof navigator !== "undefined" ? (navigator as Navigator & { wakeLock?: WakeLockLike }) : undefined;
  return {
    wakeLock: nav?.wakeLock ?? null,
    isHidden: () => (typeof document !== "undefined" ? document.hidden : false),
    addListener: (target, type, fn, opts) => {
      if (target === "window" && typeof window !== "undefined") window.addEventListener(type, fn, opts);
      else if (target === "document" && typeof document !== "undefined") document.addEventListener(type, fn, opts);
    },
    removeListener: (target, type, fn) => {
      if (target === "window" && typeof window !== "undefined") window.removeEventListener(type, fn);
      else if (target === "document" && typeof document !== "undefined") document.removeEventListener(type, fn);
    },
    setTimeout: (fn, ms) => window.setTimeout(fn, ms),
    clearTimeout: (id) => window.clearTimeout(id),
  };
}

/** Holds a Screen Wake Lock while `acquire()` is active, re-acquiring on unexpected OS release,
 * window focus, visibility return, or user gesture until `release()` is called. */
export class ScreenWakeLock {
  private readonly env: ScreenWakeLockEnv;
  private readonly onChange?: (state: WakeLockState) => void;
  private wanted = false;
  private pending = false;
  private sentinel: WakeLockSentinelLike | null = null;
  private sentinelReleaseHandler: (() => void) | null = null;
  private acquiredAt = 0;
  private state: WakeLockState = "idle";
  private retryCount = 0;
  private retryTimer: number | null = null;
  private focusListenersAttached = false;
  private gestureListenersAttached = false;
  private epoch = 0;

  private readonly onRecovery = () => {
    if (!this.wanted || this.sentinel || this.pending || this.env.isHidden()) return;
    this.retryCount = 0;
    this.clearRetryTimer();
    void this.requestNow();
  };

  constructor(onChange?: (state: WakeLockState) => void, env?: ScreenWakeLockEnv) {
    this.onChange = onChange;
    this.env = env ?? defaultEnv();
  }

  get currentState(): WakeLockState {
    return this.state;
  }

  /** Requests the screen wake lock and keeps it held until `release()` is called. */
  acquire(): void {
    this.wanted = true;
    this.retryCount = 0;
    this.clearRetryTimer();
    if (!this.env.wakeLock?.request) {
      this.setState("unsupported");
      return;
    }
    this.attachFocusListeners();
    if (!this.sentinel && !this.pending && !this.env.isHidden()) {
      void this.requestNow();
    }
  }

  /** Immediately releases any active or in-flight wake lock and tears down all recovery hooks. */
  release(): void {
    this.wanted = false;
    this.epoch++;
    this.retryCount = 0;
    this.clearRetryTimer();
    this.detachFocusListeners();
    this.detachGestureListeners();
    const s = this.sentinel;
    const handler = this.sentinelReleaseHandler;
    this.sentinel = null;
    this.sentinelReleaseHandler = null;
    if (s) {
      if (handler && s.removeEventListener) s.removeEventListener("release", handler);
      void s.release().catch(() => {});
    }
    this.setState("idle");
  }

  private setState(next: WakeLockState): void {
    if (this.state === next) return;
    this.state = next;
    this.onChange?.(next);
  }

  private clearRetryTimer(): void {
    if (this.retryTimer !== null) {
      this.env.clearTimeout(this.retryTimer);
      this.retryTimer = null;
    }
  }

  private attachFocusListeners(): void {
    if (this.focusListenersAttached) return;
    this.focusListenersAttached = true;
    this.env.addListener("window", "focus", this.onRecovery);
    this.env.addListener("window", "pageshow", this.onRecovery);
    this.env.addListener("document", "visibilitychange", this.onRecovery);
  }

  private detachFocusListeners(): void {
    if (!this.focusListenersAttached) return;
    this.focusListenersAttached = false;
    this.env.removeListener("window", "focus", this.onRecovery);
    this.env.removeListener("window", "pageshow", this.onRecovery);
    this.env.removeListener("document", "visibilitychange", this.onRecovery);
  }

  private attachGestureListeners(): void {
    if (this.gestureListenersAttached) return;
    this.gestureListenersAttached = true;
    this.env.addListener("document", "pointerdown", this.onRecovery, { passive: true });
    this.env.addListener("document", "keydown", this.onRecovery, { passive: true });
  }

  private detachGestureListeners(): void {
    if (!this.gestureListenersAttached) return;
    this.gestureListenersAttached = false;
    this.env.removeListener("document", "pointerdown", this.onRecovery);
    this.env.removeListener("document", "keydown", this.onRecovery);
  }

  private scheduleRetry(): boolean {
    if (!this.wanted || this.sentinel || this.pending || this.env.isHidden()) return false;
    if (this.retryTimer !== null) return true;
    if (this.retryCount >= RETRY_DELAYS_MS.length) return false;
    const delay = RETRY_DELAYS_MS[this.retryCount++];
    this.retryTimer = this.env.setTimeout(() => {
      this.retryTimer = null;
      if (this.wanted && !this.sentinel && !this.pending && !this.env.isHidden()) {
        void this.requestNow();
      }
    }, delay);
    return true;
  }

  private async requestNow(): Promise<void> {
    if (!this.wanted || this.sentinel || this.pending || this.env.isHidden()) return;
    const api = this.env.wakeLock;
    if (!api?.request) {
      this.setState("unsupported");
      return;
    }
    this.pending = true;
    const myEpoch = this.epoch;
    try {
      const sentinel = await api.request("screen");
      this.pending = false;
      if (!this.wanted || myEpoch !== this.epoch || this.env.isHidden()) {
        void sentinel.release().catch(() => {});
        if (!this.wanted) this.setState("idle");
        return;
      }
      this.sentinel = sentinel;
      this.acquiredAt = (this.env.now ?? Date.now)();
      this.clearRetryTimer();
      this.detachGestureListeners();
      const onReleased = () => {
        if (this.sentinel !== sentinel) return;
        this.sentinel = null;
        this.sentinelReleaseHandler = null;
        if (!this.wanted) {
          this.setState("idle");
          return;
        }
        if ((this.env.now ?? Date.now)() - this.acquiredAt >= STABLE_HOLD_MS) {
          this.retryCount = 0;
        }
        // OS/browser dropped the sentinel while still listening (e.g. notification shade or focus
        // flicker on Android); re-acquire with bounded backoff and arm gesture recovery.
        this.attachGestureListeners();
        if (!this.scheduleRetry()) {
          this.setState("blocked");
        }
      };
      this.sentinelReleaseHandler = onReleased;
      sentinel.addEventListener("release", onReleased, { once: true });
      this.setState("held");
    } catch {
      this.pending = false;
      if (!this.wanted || myEpoch !== this.epoch) return;
      this.attachGestureListeners();
      this.setState("blocked");
      this.scheduleRetry();
    }
  }
}
