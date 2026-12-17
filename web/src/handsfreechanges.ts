/** Decides whether an empty speech-recognition end should automatically rearm hands-free listening.
 * Normal silence timeouts rearm indefinitely; repeated immediate failures stop instead of spinning. */
export class ListenRearm {
  private fastEmpty = 0;

  constructor(
    private readonly fastMs = 500,
    private readonly maxFast = 3,
  ) {}

  reset() {
    this.fastEmpty = 0;
  }

  /** Returns true to rearm listening after a silence timeout, false to pause for a user tap. */
  onEmptyEnd(elapsedMs: number): boolean {
    if (elapsedMs < this.fastMs) {
      this.fastEmpty += 1;
      return this.fastEmpty < this.maxFast;
    }
    this.fastEmpty = 0;
    return true;
  }
}

export class HandsFreeChanges {
  private timer: number | null = null;

  constructor(
    private readonly advance: (read: boolean) => void,
    private readonly defer: (callback: () => void, delay: number) => number,
    private readonly cancel: (timer: number) => void,
  ) {}

  changed(state: string) {
    this.clear();
    if (state === "working") this.advance(false);
    else this.schedule(() => this.advance(true), 800);
  }

  schedule(callback: () => void, delay: number) {
    this.clear();
    this.timer = this.defer(() => {
      this.timer = null;
      callback();
    }, delay);
  }

  clear() {
    if (this.timer !== null) this.cancel(this.timer);
    this.timer = null;
  }
}
