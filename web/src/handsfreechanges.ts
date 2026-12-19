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

  /** Advances immediately for `working`, `asking` (dialogs ride in `chat.meta`), or when the
   * caller already has the reply (`immediate`). Otherwise waits a brief fallback grace (`delayMs`,
   * default 250 ms) in case `chat.append` arrives right after `chat.meta`. */
  changed(state: string, opts: { immediate?: boolean; delayMs?: number } = {}) {
    this.clear();
    if (state === "working") this.advance(false);
    else if (state === "asking" || opts.immediate) this.advance(true);
    else this.schedule(() => this.advance(true), opts.delayMs ?? 250);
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

/** Coordinates advancing a navigable checkbox step once the post-toggle dialog signature lands,
 * independent of HandsFreeChanges' narration timer so incoming dialog updates never cancel it. */
export class CheckboxAdvance {
  private pending: { question: string; prevSig: string } | null = null;
  private timer: number | null = null;

  constructor(
    private readonly defer: (callback: () => void, delay: number) => number,
    private readonly cancel: (timer: number) => void,
    private readonly timeoutMs = 2500,
  ) {}

  arm(question: string, prevSig: string) {
    this.clear();
    this.pending = { question, prevSig };
    this.timer = this.defer(() => {
      this.timer = null;
      this.pending = null;
    }, this.timeoutMs);
  }

  /** Returns true when the dialog updated to a fresh post-toggle signature on the same checkbox
   * question and the caller should advance to the next step instead of re-reading this one. */
  onDialog(dialog: { question: string; sig: string; options: Array<{ check: boolean }> } | null): boolean {
    if (!this.pending) return false;
    if (!dialog || dialog.question !== this.pending.question || !dialog.options.some((o) => o.check)) {
      this.clear();
      return false;
    }
    if (dialog.sig === this.pending.prevSig) return false;
    this.clear();
    return true;
  }

  clear() {
    if (this.timer !== null) this.cancel(this.timer);
    this.timer = null;
    this.pending = null;
  }
}
