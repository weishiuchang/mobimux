// Lightweight main-bundle host for the floating Jarvis overlay. Lazy-loads `./jarvis` on first
// activation so views that never use Jarvis pay zero parse or audio-pipeline cost.

import { conn } from "./conn";
import { toast } from "./dom";
import type { JarvisViewMode } from "./jarvisstate";
import type { AudioChange } from "./jarvisaudio";
import { createUnlockedAudioContext, isAndroidDevice, startingAudioMode } from "./voiceaudio";

export const ORB_POS_STORAGE_KEY = "mobimux.jarvis.pos";

export interface JarvisPublicState {
  active: boolean;
  pane: string | null;
  mode: JarvisViewMode | null;
}

export interface JarvisOverlayController {
  activateForPane(pane: string, preCtx: AudioContext | null): void;
  attachOnOpen(pane: string, preCtx: AudioContext | null): void;
  routeChanged(): void;
  interruptForReadAloud(): void;
  audioChanged(change: AudioChange): void;
}

let state: JarvisPublicState = { active: false, pane: null, mode: null };
const watchers = new Set<(s: JarvisPublicState) => void>();
let controller: JarvisOverlayController | null = null;
let loading: Promise<JarvisOverlayController> | null = null;
let readAloudStopper: (() => void) | null = null;

// Full page reload always starts fresh with no stale dragged orb position.
try {
  sessionStorage.removeItem(ORB_POS_STORAGE_KEY);
} catch {
  // ignore storage errors
}

function closeUnusedCtx(ctx: AudioContext | null) {
  if (ctx && ctx.state !== "closed") void ctx.close().catch(() => {});
}

export function jarvisState(): JarvisPublicState {
  return state;
}

export function watchJarvis(fn: (s: JarvisPublicState) => void): () => void {
  watchers.add(fn);
  fn(state);
  return () => watchers.delete(fn);
}

/** Called by `./jarvis` whenever its public state changes. */
export function publishJarvisState(next: JarvisPublicState): void {
  if (
    state.active === next.active &&
    state.pane === next.pane &&
    state.mode === next.mode
  ) {
    return;
  }
  state = next;
  for (const fn of watchers) fn(state);
}

/** Registers the active chat view's Read aloud stopper so Jarvis speech stops Read aloud. */
export function registerReadAloudStopper(fn: () => void): () => void {
  readAloudStopper = fn;
  return () => {
    if (readAloudStopper === fn) readAloudStopper = null;
  };
}

/** Stops any active chat Read aloud playback (called by `./jarvis` when Jarvis starts or speaks). */
export function stopActiveReadAloud(): void {
  readAloudStopper?.();
}

/** Called by chat Read aloud when playback begins so Jarvis does not talk over it. */
export function notifyReadAloudStarted(): void {
  controller?.interruptForReadAloud();
}

/** Called on hash route changes so the floating Jarvis overlay refreshes route-aware UI. */
export function notifyJarvisRouteChanged(): void {
  controller?.routeChanged();
}

/** Called when the sound is changed in Jarvis settings, so that a running Jarvis follows. */
export function notifyJarvisAudioChanged(change: AudioChange): void {
  controller?.audioChanged(change);
}

function ensureOverlay(): Promise<JarvisOverlayController> {
  if (controller) return Promise.resolve(controller);
  if (!loading) {
    loading = import("./jarvis")
      .then(({ createJarvisOverlay }) => {
        controller = createJarvisOverlay();
        return controller;
      })
      .catch((err) => {
        loading = null;
        throw err;
      });
  }
  return loading;
}

function withOverlay(
  pane: string,
  act: (ctrl: JarvisOverlayController, pane: string, preCtx: AudioContext | null) => void,
): void {
  const key = pane.trim();
  if (!key || conn.locked || document.hidden) return;
  const preCtx = state.active
    ? null
    : createUnlockedAudioContext(isAndroidDevice() && startingAudioMode() === "media");
  if (!state.active) stopActiveReadAloud();
  void ensureOverlay()
    .then((ctrl) => {
      if (conn.locked || document.hidden) {
        closeUnusedCtx(preCtx);
        return;
      }
      act(ctrl, key, preCtx);
    })
    .catch(() => {
      closeUnusedCtx(preCtx);
      toast("Could not load Jarvis mode. Reload mobimux and try again.", "error");
    });
}

/** Opens or interacts with Jarvis from a chat header button:
 * - Inactive: starts floating orb attached to `pane` in Standby (waiting for the wake phrase).
 * - Active on another pane: opens the hoverover sheet with a confirmation button to switch.
 * - Active on this same pane: expands the hoverover sheet. */
export function openJarvisFromChat(pane: string): void {
  withOverlay(pane, (ctrl, key, preCtx) => ctrl.activateForPane(key, preCtx));
}

/** Attaches Jarvis to a chat just opened whose session asks for it, without a confirmation: starts
 * him in Standby, or moves him here as he is. A muted Jarvis stays muted. */
export function attachJarvisOnOpen(pane: string): void {
  withOverlay(pane, (ctrl, key, preCtx) => ctrl.attachOnOpen(key, preCtx));
}
