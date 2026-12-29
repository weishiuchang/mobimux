export interface AudioElementLike {
  loop: boolean;
  volume: number;
  muted: boolean;
  preload: string;
  currentTime: number;
  setAttribute?: (name: string, value: string) => void;
  play: () => void | Promise<void>;
  pause: () => void;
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
  }

  acquire() {
    this.wanted = true;
    const el = this.el;
    if (!el) return;
    el.loop = true;
    el.volume = 1;
    el.muted = false;
    el.preload = "auto";
    el.setAttribute?.("playsinline", "");
    try {
      const playing = el.play();
      if (playing) {
        void Promise.resolve(playing).then(
          () => {
            if (!this.wanted) el.pause();
          },
          () => {},
        );
      }
    } catch {
      // Autoplay policy can reject either synchronously or through the returned Promise.
    }
  }

  release() {
    this.wanted = false;
    if (!this.el) return;
    this.el.pause();
    try {
      this.el.currentTime = 0;
    } catch {
      // Some browsers reject seeks before media metadata is available.
    }
  }

  get active(): boolean {
    return this.wanted;
  }
}
