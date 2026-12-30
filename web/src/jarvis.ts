// Floating Jarvis overlay: draggable double-heart-beating mic orb + user-driven hoverover sheet.
// Mounted once on document.body so Jarvis stays live and attached across all routes.

import {
  AudioFocusHolder,
  cancelJarvisReleaseNotification,
  notifyJarvisAudioReleased,
} from "./audiofocus";
import { conn } from "./conn";
import { dialogView, openDialog, unlockDialog, updateDialogQuestion } from "./dialog";
import { h, toast } from "./dom";
import {
  chatIcon,
  earpieceIcon,
  gearIcon,
  micIcon,
  micOffIcon,
  minimizeIcon,
  plusIcon,
  powerIcon,
  speakerIcon,
  stopIcon,
} from "./icons";
import { HeardPip, playHeardPip, playStandbyTone, playWakeChime } from "./jarvischime";
import {
  ORB_POS_STORAGE_KEY,
  publishJarvisState,
  stopActiveReadAloud,
  type JarvisOverlayController,
} from "./jarvisoverlay";
import { armJarvisCreate, openJarvisSettings } from "./jarvissettings";
import {
  activeJarvisSettings,
  clampOrbPos,
  defaultOrbPos,
  findLiveAgentPane,
  formatWakeButtonLabel,
  isViewingPane,
  jarvisBannerText,
  jarvisHidePauseTarget,
  nextJarvisModeOnMuteToggle,
  nextJarvisModeOnTeardown,
  switchSessionPromptLabel,
  type JarvisViewMode,
  type LiveAgentTarget,
  type OrbPos,
} from "./jarvisstate";
import { renderMarkdown } from "./markdown";
import { openSheet } from "./sheet";
import { agentIcon, currentTree, openStartSessionSheet } from "./tree";
import type { Dialog, ServerMsg, Tree } from "./types";
import {
  createUnlockedAudioContext,
  isAndroidDevice,
  listAudioOutputs,
  setVoiceAudioRoute,
  setVoiceOutputDeviceId,
  supportsAudioOutputSelection,
  VoiceAudioTransport,
  voiceAudioRoute,
  voiceOutputDeviceId,
} from "./voiceaudio";
import { ScreenWakeLock, type WakeLockState } from "./wakelock";
import { disposeZoomBoxes } from "./zoom";

const ORB_SIZE = 68;
const DRAG_THRESHOLD_PX = 10;

function closeCtx(ctx: AudioContext | null | undefined) {
  if (ctx && ctx.state !== "closed") void ctx.close().catch(() => {});
}

function readStoredOrbPos(): OrbPos | null {
  try {
    const raw = sessionStorage.getItem(ORB_POS_STORAGE_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as Partial<OrbPos>;
    if (typeof parsed.x === "number" && typeof parsed.y === "number" && Number.isFinite(parsed.x) && Number.isFinite(parsed.y)) {
      return { x: parsed.x, y: parsed.y };
    }
  } catch {
    // ignore storage errors
  }
  return null;
}

function saveStoredOrbPos(pos: OrbPos | null) {
  try {
    if (pos) sessionStorage.setItem(ORB_POS_STORAGE_KEY, JSON.stringify(pos));
    else sessionStorage.removeItem(ORB_POS_STORAGE_KEY);
  } catch {
    // ignore storage errors
  }
}

function liveAgentTargets(tree: Tree | null): LiveAgentTarget[] {
  if (!tree) return [];
  const out: LiveAgentTarget[] = [];
  for (const srv of tree.servers) {
    for (const s of srv.sessions) {
      if (s.archived || s.aside || s.reviewer) continue;
      for (const w of s.windows) {
        const agentPane = w.panes.find((p) => p.agent);
        if (agentPane?.agent) {
          out.push({ pane: agentPane, session: s, agent: agentPane.agent });
          break;
        }
      }
    }
  }
  return out;
}

function measureComposerTop(): number | null {
  let top: number | null = null;
  for (const sel of [".composer", ".quick-prompts", ".attachments", ".edit-bar"]) {
    const el = document.querySelector<HTMLElement>(sel);
    if (!el || el.hidden) continue;
    const r = el.getBoundingClientRect();
    if (r.height > 0 && r.top > 0) top = top === null ? r.top : Math.min(top, r.top);
  }
  return top;
}

function viewportMetrics(): { vw: number; vh: number; safeTop: number; safeBottom: number } {
  const vv = window.visualViewport;
  const vw = Math.round(vv?.width ?? window.innerWidth);
  const vh = Math.round(vv?.height ?? window.innerHeight);
  const probe = getComputedStyle(document.documentElement);
  const safeTop = Number.parseFloat(probe.getPropertyValue("--sat")) || 0;
  const safeBottom = Number.parseFloat(probe.getPropertyValue("--sab")) || 0;
  return { vw, vh, safeTop, safeBottom };
}

export function createJarvisOverlay(): JarvisOverlayController {
  let tree: Tree | null = currentTree();
  let active = false;
  let expanded = false;
  let mode: JarvisViewMode = "paused";
  let phase = "listening";
  let awaitingSleep = false;
  let wantListening = false;
  let pausedByHide = false;
  let resumeEngaged = false;
  let resumeAfterReconnect = false;
  let starting = false;
  let startEpoch = 0;
  let sid = 0;
  let audio: VoiceAudioTransport | null = null;
  let audioPlaying = false;
  const heardPip = new HeardPip();
  let pendingAudio: VoiceAudioTransport | null = null;
  let wakeLockState: WakeLockState = "idle";
  let disarmCreate: (() => void) | null = null;
  let reconnectTimer: number | null = null;
  let reconnectAttempts = 0;
  let wasVoiceReady = Boolean(tree?.voice?.ready);
  let lastError = "";

  let attachedPane: string | null = null;
  let attachedName: string | null = null;
  let attachedDialog: Dialog | null = null;
  let pendingSwitch: { pane: string; name: string } | null = null;
  let justCreatedUntil = 0;
  let localReply: string | null = null;
  let heardText = "";
  let spokenText = "";

  let orbPos: OrbPos | null = null;
  let userDragged = false;

  // --- Floating Orb ---
  const orbIconWrap = h("span", { class: "jv-orb-ico", "aria-hidden": "true" }, micIcon());
  const orb = h(
    "button",
    {
      type: "button",
      class: "jv-orb",
      hidden: true,
      "aria-label": "Jarvis — tap to open controls, drag to move",
      "aria-expanded": "false",
    },
    orbIconWrap,
  ) as HTMLButtonElement;

  // --- Expanded Hoverover Sheet ---
  const minimizeBtn = h(
    "button",
    {
      type: "button",
      class: "jv-icon-btn jv-minimize-btn",
      title: "Minimize to orb",
      "aria-label": "Minimize Jarvis",
      onclick: () => setExpanded(false),
    },
    minimizeIcon(),
  );

  const sessionPillIcon = h("span", { class: "jv-pill-icon" });
  const sessionPillLabel = h("span", { class: "jv-pill-label" }, "No session");
  const sessionPillState = h("span", { class: "jv-pill-state", hidden: true });
  const sessionPillBtn = h(
    "button",
    {
      type: "button",
      class: "jv-session-pill",
      "aria-label": "Choose attached session",
      onclick: () => openSessionPicker(),
    },
    sessionPillIcon,
    sessionPillLabel,
    sessionPillState,
  );

  const gearBtn = h(
    "button",
    {
      type: "button",
      class: "jv-icon-btn",
      title: "Jarvis settings",
      "aria-label": "Jarvis settings",
      onclick: () => openJarvisSettings(),
    },
    gearIcon(),
  );

  const sheetHeader = h("div", { class: "jv-sheet-head" }, minimizeBtn, sessionPillBtn, gearBtn);

  const bannerDot = h("span", { class: "jv-banner-dot", "aria-hidden": "true" });
  const bannerText = h("span", { class: "jv-banner-text" });
  const micMeterFill = h("span", { class: "jv-mic-meter-fill" });
  const micMeter = h("div", { class: "jv-mic-meter", "aria-hidden": "true" }, micMeterFill);
  const bannerBar = h(
    "div",
    { class: "jv-banner", role: "status", "aria-live": "polite" },
    bannerDot,
    bannerText,
    micMeter,
  );
  const switchBannerBtn = h("button", {
    type: "button",
    class: "jv-banner jv-banner-switch",
    hidden: true,
    onclick: () => confirmPendingSwitch(),
  }) as HTMLButtonElement;

  const localCardBody = h("div", { class: "jv-local-body md" });
  const localCard = h(
    "aside",
    { class: "jv-local-card", hidden: true, "aria-label": "Quick answer" },
    h(
      "div",
      { class: "jv-local-head" },
      h("span", { class: "jv-local-tag" }, "Quick answer"),
      h(
        "button",
        {
          type: "button",
          class: "jv-local-dismiss",
          "aria-label": "Dismiss quick answer",
          onclick: () => {
            localReply = null;
            renderSheetBody();
          },
        },
        "×",
      ),
    ),
    localCardBody,
  );

  const dialogBox = h("div", { class: "jv-dialog-box", hidden: true });

  const captionHeard = h("p", { class: "jv-caption-heard", hidden: true });
  const captionSpoken = h("p", { class: "jv-caption-spoken", hidden: true });
  const captionBar = h("div", { class: "jv-caption", hidden: true, "aria-live": "polite" }, captionHeard, captionSpoken);

  const emptyHint = h("p", { class: "jv-empty" });
  const sheetBody = h("div", { class: "jv-sheet-body" }, localCard, dialogBox, captionBar, emptyHint);

  const muteBtn = h(
    "button",
    {
      type: "button",
      class: "jv-ctrl jv-ctrl-mute",
      onclick: () => onMuteTap(),
    },
    micIcon(),
    h("span", null, "Mute"),
  ) as HTMLButtonElement;

  const wakeStandbyBtn = h(
    "button",
    {
      type: "button",
      class: "jv-ctrl jv-ctrl-mode",
      disabled: true,
      onclick: () => onWakeOrStandbyTap(),
    },
    h("span", null, "Computer"),
  ) as HTMLButtonElement;

  const stopBtn = h(
    "button",
    {
      type: "button",
      class: "jv-ctrl jv-ctrl-stop",
      hidden: true,
      onclick: () => onStopTap(),
    },
    stopIcon(),
    h("span", null, "Stop"),
  ) as HTMLButtonElement;

  const outputBtn = h(
    "button",
    {
      type: "button",
      class: "jv-ctrl jv-ctrl-output",
      "aria-label": "Choose audio output",
      onclick: () => void openOutputPicker(),
    },
    speakerIcon(),
    h("span", null, "Audio"),
  ) as HTMLButtonElement;

  const openChatBtn = h(
    "button",
    {
      type: "button",
      class: "jv-ctrl jv-ctrl-chat",
      hidden: true,
      onclick: () => {
        if (!attachedPane) return;
        setExpanded(false);
        location.hash = `#/chat/${encodeURIComponent(attachedPane)}`;
      },
    },
    chatIcon(),
    h("span", null, "Chat"),
  ) as HTMLButtonElement;

  const endBtn = h(
    "button",
    {
      type: "button",
      class: "jv-ctrl jv-ctrl-end",
      onclick: () => endJarvis(),
    },
    powerIcon(),
    h("span", null, "End"),
  ) as HTMLButtonElement;

  const controls = h("div", { class: "jv-controls" }, muteBtn, wakeStandbyBtn, stopBtn, outputBtn, openChatBtn, endBtn);
  const awakeNote = h("div", { class: "jv-awake-note", role: "status", hidden: true });

  const sheetCard = h(
    "section",
    { class: "jv-sheet", role: "dialog", "aria-label": "Jarvis controls", "data-jarvis-mode": mode },
    sheetHeader,
    bannerBar,
    switchBannerBtn,
    sheetBody,
    controls,
    awakeNote,
  );
  const sheetBackdrop = h("div", { class: "jv-sheet-backdrop", hidden: true }, sheetCard);
  let expandedAt = 0;
  sheetBackdrop.addEventListener("click", (e) => {
    if (e.target === sheetBackdrop && Date.now() - expandedAt > 250) setExpanded(false);
  });

  document.body.append(orb, sheetBackdrop);

  // --- Orb Positioning & Dragging ---
  function applyOrbPos(pos: OrbPos) {
    if (orbPos && orbPos.x === pos.x && orbPos.y === pos.y) return;
    orbPos = pos;
    orb.style.transform = `translate3d(${pos.x}px, ${pos.y}px, 0)`;
  }

  function placeOrbInitial() {
    const stored = readStoredOrbPos();
    const { vw, vh, safeTop, safeBottom } = viewportMetrics();
    if (stored) {
      userDragged = true;
      applyOrbPos(clampOrbPos(stored, vw, vh, ORB_SIZE, safeTop, safeBottom));
      return;
    }
    userDragged = false;
    applyOrbPos(defaultOrbPos(vw, vh, ORB_SIZE, measureComposerTop(), safeTop, safeBottom));
  }

  function keepOrbInViewport() {
    if (!active) return;
    const { vw, vh, safeTop, safeBottom } = viewportMetrics();
    if (orbPos && userDragged) {
      const prev = orbPos;
      const clamped = clampOrbPos(orbPos, vw, vh, ORB_SIZE, safeTop, safeBottom);
      applyOrbPos(clamped);
      if (clamped.x !== prev.x || clamped.y !== prev.y) saveStoredOrbPos(clamped);
    } else {
      applyOrbPos(defaultOrbPos(vw, vh, ORB_SIZE, measureComposerTop(), safeTop, safeBottom));
    }
  }

  let drag: {
    id: number;
    startX: number;
    startY: number;
    origX: number;
    origY: number;
    moved: boolean;
    metrics: ReturnType<typeof viewportMetrics>;
    pendingPos: OrbPos | null;
  } | null = null;
  let dragRaf: number | null = null;
  let suppressClick = false;

  function flushDragPos() {
    if (dragRaf !== null) {
      window.cancelAnimationFrame(dragRaf);
      dragRaf = null;
    }
    if (drag?.pendingPos) {
      const next = drag.pendingPos;
      drag.pendingPos = null;
      applyOrbPos(next);
    }
  }

  orb.addEventListener("pointerdown", (e) => {
    if (e.button !== 0 || !active) return;
    if (!orbPos) placeOrbInitial();
    drag = {
      id: e.pointerId,
      startX: e.clientX,
      startY: e.clientY,
      origX: orbPos!.x,
      origY: orbPos!.y,
      moved: false,
      metrics: viewportMetrics(),
      pendingPos: null,
    };
  });

  orb.addEventListener("pointermove", (e) => {
    if (!drag || e.pointerId !== drag.id) return;
    const dx = e.clientX - drag.startX;
    const dy = e.clientY - drag.startY;
    if (!drag.moved && Math.hypot(dx, dy) >= DRAG_THRESHOLD_PX) {
      drag.moved = true;
      orb.classList.add("is-dragging");
      try {
        orb.setPointerCapture(e.pointerId);
      } catch {
        // ignore if pointer is no longer active
      }
    }
    if (!drag.moved) return;
    const { vw, vh, safeTop, safeBottom } = drag.metrics;
    drag.pendingPos = clampOrbPos({ x: drag.origX + dx, y: drag.origY + dy }, vw, vh, ORB_SIZE, safeTop, safeBottom);
    if (dragRaf === null) {
      dragRaf = window.requestAnimationFrame(() => {
        dragRaf = null;
        if (!drag?.pendingPos) return;
        const next = drag.pendingPos;
        drag.pendingPos = null;
        applyOrbPos(next);
      });
    }
  });

  const finishDrag = (e: PointerEvent) => {
    if (!drag || e.pointerId !== drag.id) return;
    flushDragPos();
    const wasMoved = drag.moved;
    drag = null;
    orb.classList.remove("is-dragging");
    try {
      if (orb.hasPointerCapture(e.pointerId)) orb.releasePointerCapture(e.pointerId);
    } catch {
      // ignore release errors
    }
    if (wasMoved && orbPos) {
      userDragged = true;
      saveStoredOrbPos(orbPos);
      suppressClick = true;
      window.setTimeout(() => {
        suppressClick = false;
      }, 300);
    }
  };

  orb.addEventListener("pointerup", (e) => finishDrag(e));
  orb.addEventListener("pointercancel", (e) => finishDrag(e));
  orb.addEventListener("click", () => {
    if (suppressClick) {
      suppressClick = false;
      return;
    }
    if (active) setExpanded(true);
  });

  window.addEventListener("resize", keepOrbInViewport);
  window.visualViewport?.addEventListener("resize", keepOrbInViewport);
  window.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && active && expanded && !document.querySelector(".sheet-backdrop")) {
      setExpanded(false);
    }
  });

  // --- Wake Lock ---
  const audioFocus = new AudioFocusHolder();
  const wakeLock = new ScreenWakeLock((next) => {
    wakeLockState = next;
    if (active && expanded) renderBannerAndControls();
  });

  function acquireWakeLock() {
    if (!active || document.hidden || conn.locked) return;
    wakeLock.acquire();
  }

  function releaseWakeLock() {
    wakeLock.release();
  }

  // --- Helpers & Rendering ---
  function publish() {
    publishJarvisState({
      active,
      pane: active ? attachedPane : null,
      mode: active ? mode : null,
    });
  }

  let lastRenderedMicLevel = 0;

  function renderMicMeter(level: number) {
    const clamped = Math.round(Math.max(0, Math.min(1, level)) * 200) / 200;
    if (clamped === lastRenderedMicLevel) return;
    lastRenderedMicLevel = clamped;
    micMeterFill.style.transform = `scaleX(${clamped})`;
  }

  function zeroMicMeter() {
    renderMicMeter(0);
  }

  function setExpanded(next: boolean) {
    if (!active) next = false;
    if (!next) pendingSwitch = null;
    if (expanded === next) return;
    expanded = next;
    if (!expanded) zeroMicMeter();
    if (expanded) expandedAt = Date.now();
    renderVisibility();
    if (expanded) renderAll();
    publish();
  }

  function firstWakePhrase(): string {
    return activeJarvisSettings(tree).wake_phrases[0] ?? "computer";
  }

  function attachedTarget(): LiveAgentTarget | null {
    return findLiveAgentPane(tree, attachedPane);
  }

  function renderVisibility() {
    orb.hidden = !active || expanded;
    orb.setAttribute("aria-expanded", String(active && expanded));
    sheetBackdrop.hidden = !active || !expanded;
  }

  let lastOrbIconKey = "";
  function renderOrb() {
    orb.dataset.jarvisMode = mode;
    orb.dataset.jarvisPhase = phase;
    const iconKey = mode === "muted" ? "off" : "on";
    if (iconKey !== lastOrbIconKey) {
      lastOrbIconKey = iconKey;
      orbIconWrap.replaceChildren(mode === "muted" ? micOffIcon() : micIcon());
    }
    const label =
      mode === "muted"
        ? "Jarvis muted — tap to open controls"
        : mode === "paused"
          ? "Jarvis paused — tap to open controls"
          : mode === "engaged"
            ? `Jarvis ${phase === "speaking" ? "speaking" : phase === "thinking" ? "thinking" : "listening"} — tap to open controls`
            : `Jarvis standby — say "${firstWakePhrase()}" or tap to open controls`;
    orb.setAttribute("aria-label", label);
    orb.title = label;
  }

  function renderHeader() {
    if (!expanded) return;
    const target = attachedTarget();
    sessionPillIcon.replaceChildren();
    if (attachedPane && (target || attachedName)) {
      if (target) sessionPillIcon.append(agentIcon(target.agent.kind));
      sessionPillLabel.textContent = target?.session.name ?? attachedName ?? "Session";
      const st = target?.agent.state;
      if (st && st !== "idle") {
        sessionPillState.textContent = st === "working" ? "working" : st === "asking" ? "asking" : st;
        sessionPillState.className = `jv-pill-state st-${st}`;
        sessionPillState.hidden = false;
      } else {
        sessionPillState.hidden = true;
      }
    } else {
      sessionPillLabel.textContent = "No session";
      sessionPillState.hidden = true;
    }
  }

  let lastMuteBtnKey = "";
  let lastModeBtnKey = "";

  function renderBannerAndControls() {
    renderOrb();
    if (!expanded) return;
    const voiceReady = Boolean(tree?.voice?.ready);
    const wakePhrase = firstWakePhrase();
    const wakeLabel = formatWakeButtonLabel(wakePhrase);
    sheetCard.dataset.jarvisMode = mode;

    if (!voiceReady) {
      bannerText.textContent = lastError || "Voice service offline";
    } else if (starting) {
      bannerText.textContent = "Connecting…";
    } else if (lastError && mode === "paused") {
      bannerText.textContent = lastError;
    } else {
      bannerText.textContent = jarvisBannerText(mode, phase, wakePhrase, awaitingSleep);
    }

    const showSwitch = Boolean(pendingSwitch && pendingSwitch.pane !== attachedPane);
    bannerBar.hidden = showSwitch;
    switchBannerBtn.hidden = !showSwitch;
    if (showSwitch && pendingSwitch) {
      const prompt = switchSessionPromptLabel(pendingSwitch.name);
      switchBannerBtn.textContent = prompt;
      switchBannerBtn.setAttribute("aria-label", prompt);
    }

    const isMutedOrPaused = mode === "muted" || mode === "paused";
    if (isMutedOrPaused) zeroMicMeter();
    const muteLabel = mode === "muted" ? "Unmute" : mode === "paused" ? "Resume" : "Mute";
    const muteKey = `${mode}:${starting}:${voiceReady}`;
    if (muteKey !== lastMuteBtnKey) {
      lastMuteBtnKey = muteKey;
      muteBtn.replaceChildren(mode === "muted" ? micOffIcon() : micIcon(), h("span", null, muteLabel));
    }
    muteBtn.classList.toggle("is-muted", mode === "muted");
    muteBtn.classList.toggle("is-resume", mode === "paused");
    muteBtn.disabled = starting || !voiceReady;

    const modeLabel = mode === "engaged" ? "Stand by" : wakeLabel;
    if (modeLabel !== lastModeBtnKey) {
      lastModeBtnKey = modeLabel;
      wakeStandbyBtn.replaceChildren(h("span", null, modeLabel));
    }
    wakeStandbyBtn.disabled = isMutedOrPaused || starting || !voiceReady;
    wakeStandbyBtn.classList.toggle("is-engaged", mode === "engaged");

    const agentWorking = Boolean(attachedTarget()?.agent.state === "working");
    stopBtn.hidden = !(audioPlaying || (mode === "engaged" && agentWorking));

    const viewingAttached = isViewingPane(location.hash, attachedPane);
    openChatBtn.hidden = !attachedPane || viewingAttached;

    const listeningNow = voiceReady && !starting && (mode === "standby" || mode === "engaged");
    if (listeningNow && wakeLockState === "held") {
      awakeNote.hidden = false;
      awakeNote.className = "jv-awake-note";
      awakeNote.textContent = "Keeping screen awake while listening";
    } else if (listeningNow && wakeLockState === "blocked") {
      awakeNote.hidden = false;
      awakeNote.className = "jv-awake-note is-warn";
      awakeNote.textContent = "Screen may still lock (blocked by browser or battery saver)";
    } else if (listeningNow && wakeLockState === "unsupported") {
      awakeNote.hidden = false;
      awakeNote.className = "jv-awake-note is-warn";
      awakeNote.textContent = "Screen may still lock (unsupported in this browser)";
    } else {
      awakeNote.hidden = true;
    }
  }

  let renderedLocalText: string | null = null;
  let renderedDialogKey = "";

  function renderCaptions() {
    const dupLocal = Boolean(localReply && spokenText && spokenText.trim() === localReply.trim());
    const shownSpoken = dupLocal ? "" : spokenText;
    const showCaptions = Boolean(heardText || shownSpoken);
    captionBar.hidden = !showCaptions;
    captionHeard.hidden = !heardText;
    captionHeard.textContent = heardText ? `You: ${heardText}` : "";
    captionSpoken.hidden = !shownSpoken;
    captionSpoken.textContent = shownSpoken ? `Jarvis: ${shownSpoken}` : "";
  }

  function renderSheetBody() {
    if (!expanded) return;
    // 1. Dismissible quick local answer card (timeless Q&A never sent to an agent chat).
    if (localReply) {
      localCard.hidden = false;
      if (renderedLocalText !== localReply) {
        renderedLocalText = localReply;
        disposeZoomBoxes(localCardBody);
        localCardBody.replaceChildren(renderMarkdown(localReply, () => sheetBody));
      }
    } else {
      if (renderedLocalText !== null) {
        disposeZoomBoxes(localCardBody);
        localCardBody.replaceChildren();
      }
      localCard.hidden = true;
      renderedLocalText = null;
    }

    // 2. Open interactive dialog from the attached session ONLY when viewing a different page.
    const viewingAttached = isViewingPane(location.hash, attachedPane);
    const activeDlg = attachedPane && !viewingAttached ? openDialog(attachedPane, attachedDialog) : null;
    const dialogKey = attachedPane && activeDlg ? `${attachedPane}::${activeDlg.sig}` : "";
    if (dialogKey !== renderedDialogKey) {
      renderedDialogKey = dialogKey;
      if (attachedPane && activeDlg) {
        dialogBox.hidden = false;
        dialogBox.replaceChildren(
          ...dialogView(
            attachedPane,
            activeDlg,
            () => {
              attachedDialog = null;
              renderedDialogKey = "";
              renderSheetBody();
            },
            false,
          ),
        );
      } else {
        dialogBox.hidden = true;
        dialogBox.replaceChildren();
      }
    } else if (activeDlg) updateDialogQuestion(dialogBox, activeDlg);

    renderCaptions();

    const hasContent = !localCard.hidden || !dialogBox.hidden || !captionBar.hidden;
    emptyHint.hidden = hasContent;
    if (!hasContent) {
      const wake = firstWakePhrase();
      const wakeBtn = formatWakeButtonLabel(wake);
      if (mode === "paused") {
        emptyHint.textContent = "Jarvis paused when mobimux hid or locked. Tap Resume to listen again.";
      } else if (mode === "muted") {
        emptyHint.textContent = "Microphone is muted. Tap Unmute when ready.";
      } else if (attachedPane) {
        const name = attachedTarget()?.session.name ?? attachedName ?? "this session";
        emptyHint.textContent =
          mode === "engaged"
            ? `Listening for ${name}. Agent replies appear in its chat.`
            : `Attached to ${name}. Say "${wake}" or tap ${wakeBtn} to speak.`;
      } else {
        emptyHint.textContent = `No session attached. Say "${wake}" for a quick answer, or pick a session above.`;
      }
    }
  }

  function renderAll() {
    renderVisibility();
    renderOrb();
    if (expanded) {
      renderHeader();
      renderBannerAndControls();
      renderSheetBody();
    }
    publish();
  }

  // --- Audio & Session Lifecycle ---
  function clearReconnectTimer() {
    if (reconnectTimer !== null) {
      window.clearTimeout(reconnectTimer);
      reconnectTimer = null;
    }
  }

  function stopAudioAndBackend(sendStop: boolean) {
    zeroMicMeter();
    heardPip.cancel();
    startEpoch++;
    starting = false;
    clearReconnectTimer();
    const activeSid = sid;
    sid = 0;
    const p = pendingAudio;
    pendingAudio = null;
    p?.stop();
    const t = audio;
    audio = null;
    t?.stop();
    releaseWakeLock();
    audioFocus.release();
    audioPlaying = false;
    if (sendStop && activeSid) {
      conn.send({ t: "jarvis_stop" });
    }
  }

  let requestedEngaged = true;

  async function startListening(
    engaged: boolean,
    preCtx: AudioContext | null = null,
    opts?: { supersede?: boolean },
  ) {
    if (!active || document.hidden || conn.locked) {
      closeCtx(preCtx);
      return;
    }
    if (starting && !opts?.supersede) {
      closeCtx(preCtx);
      return;
    }
    requestedEngaged = engaged;
    if (!conn.online) {
      closeCtx(preCtx);
      stopAudioAndBackend(false);
      wantListening = true;
      mode = "paused";
      phase = "paused";
      lastError = "Disconnected — waiting to reconnect…";
      renderAll();
      return;
    }
    if (!tree?.voice?.ready) {
      closeCtx(preCtx);
      stopAudioAndBackend(false);
      mode = "paused";
      phase = "paused";
      lastError = "Voice service is not ready yet";
      toast("Voice service is not ready yet", "error");
      renderAll();
      return;
    }

    const heldFocus = audioFocus.active;
    stopAudioAndBackend(Boolean(sid));
    starting = true;
    lastError = "";
    stopActiveReadAloud();
    // A restart keeps the focus, so music does not come back for a moment. A first start takes it
    // only once the microphone is open: sound playing as it opens cracks.
    if (heldFocus) audioFocus.acquire();
    cancelJarvisReleaseNotification();
    // Request Screen Wake Lock synchronously within the tap gesture so Android/mobile browsers
    // do not reject after the async getUserMedia/AudioWorklet startup completes.
    acquireWakeLock();
    renderAll();

    const myEpoch = ++startEpoch;
    const nextSid = (Date.now() & 0x7fffffff) || 1;
    const transport = new VoiceAudioTransport();
    pendingAudio = transport;
    let ok = true;
    try {
      await transport.start(
        (b64) => {
          if (!active || audio !== transport || sid !== nextSid || conn.locked || document.hidden) return;
          conn.send({ t: "voice_audio", pcm16: b64 });
        },
        preCtx,
        (playing) => {
          if (!active || audio !== transport) return;
          audioPlaying = playing;
          renderBannerAndControls();
        },
        (level) => {
          if (!expanded || !active || mode === "muted" || mode === "paused" || audio !== transport) return;
          renderMicMeter(level);
        },
      );
    } catch (e) {
      ok = false;
      const msg = e instanceof Error ? e.message : "Could not start microphone";
      if (myEpoch === startEpoch) {
        lastError = msg;
        toast(msg, "error");
      }
    }

    if (pendingAudio === transport) pendingAudio = null;
    if (myEpoch !== startEpoch) {
      transport.stop();
      return;
    }
    if (!ok || !active || document.hidden || conn.locked) {
      transport.stop();
      releaseWakeLock();
      audioFocus.release();
      starting = false;
      wantListening = false;
      mode = "paused";
      phase = "paused";
      renderAll();
      return;
    }
    if (!conn.online || !tree?.voice?.ready) {
      transport.stop();
      releaseWakeLock();
      audioFocus.release();
      starting = false;
      wantListening = true;
      mode = "paused";
      phase = "paused";
      lastError = !conn.online ? "Disconnected — waiting to reconnect…" : "Voice service offline";
      renderAll();
      scheduleReconnect();
      return;
    }

    if (!heldFocus) audioFocus.acquire();
    audio = transport;
    sid = nextSid;
    starting = false;
    wantListening = true;
    reconnectAttempts = 0;
    mode = engaged ? "engaged" : "standby";
    phase = engaged ? "listening" : "standby";
    awaitingSleep = false;
    // Send jarvis_start synchronously before ensuring wake lock so any subsequent End/lock/hide
    // teardown always orders jarvis_stop after jarvis_start with no async race window.
    conn.send({ t: "jarvis_start", pane: attachedPane, sid: nextSid, engaged });
    acquireWakeLock();
    renderAll();
  }

  async function restartSession(engaged: boolean) {
    if (!active) return;
    await startListening(engaged, null, { supersede: true });
  }

  function scheduleReconnect() {
    clearReconnectTimer();
    if (!active || !wantListening || mode === "muted") return;
    if (document.hidden || conn.locked || !conn.online || !tree?.voice?.ready) return;
    const delay = Math.min(8000, 1200 * 2 ** reconnectAttempts);
    reconnectAttempts = Math.min(reconnectAttempts + 1, 4);
    reconnectTimer = window.setTimeout(() => {
      reconnectTimer = null;
      if (!active || !wantListening || mode === "muted") return;
      if (document.hidden || conn.locked || !conn.online || !tree?.voice?.ready) return;
      const restoreAfterHide = resumeAfterReconnect;
      resumeAfterReconnect = false;
      // Auto-reconnect after a brief drop resumes calmly in Standby.
      void startListening(restoreAfterHide ? requestedEngaged : false);
    }, delay);
  }

  function teardownTo(nextMode: JarvisViewMode, sendStop: boolean) {
    wantListening = false;
    starting = false;
    stopAudioAndBackend(sendStop);
    mode = nextMode;
    phase = nextMode === "muted" ? "muted" : "paused";
    awaitingSleep = false;
    heardText = "";
    spokenText = "";
    renderAll();
  }

  function endJarvis() {
    const wasHoldingAudio = audioFocus.active;
    if (dragRaf !== null) {
      window.cancelAnimationFrame(dragRaf);
      dragRaf = null;
    }
    drag = null;
    orb.classList.remove("is-dragging");
    disarmCreate?.();
    disarmCreate = null;
    wantListening = false;
    pausedByHide = false;
    resumeAfterReconnect = false;
    starting = false;
    stopAudioAndBackend(true);
    if (wasHoldingAudio) void notifyJarvisAudioReleased("ended");
    active = false;
    expanded = false;
    mode = "paused";
    phase = "listening";
    awaitingSleep = false;
    lastError = "";
    attachedPane = null;
    attachedName = null;
    attachedDialog = null;
    pendingSwitch = null;
    justCreatedUntil = 0;
    localReply = null;
    heardText = "";
    spokenText = "";
    renderedLocalText = null;
    renderedDialogKey = "";
    disposeZoomBoxes(localCardBody);
    localCardBody.replaceChildren();
    dialogBox.replaceChildren();
    orbPos = null;
    userDragged = false;
    saveStoredOrbPos(null);
    renderVisibility();
    publish();
  }

  // --- Controls ---
  function onMuteTap() {
    pausedByHide = false;
    resumeAfterReconnect = false;
    const action = nextJarvisModeOnMuteToggle(mode);
    if (action === "mute") {
      const wasHoldingAudio = audioFocus.active;
      teardownTo("muted", true);
      if (wasHoldingAudio) void notifyJarvisAudioReleased("muted");
    } else {
      cancelJarvisReleaseNotification();
      void startListening(false);
    }
  }

  function onWakeOrStandbyTap() {
    pausedByHide = false;
    resumeAfterReconnect = false;
    if (mode === "engaged") {
      conn.send({ t: "jarvis_standby" });
    } else if (mode === "standby") {
      conn.send({ t: "jarvis_wake" });
    }
  }

  function onStopTap() {
    audio?.interruptPlayback();
    audioPlaying = false;
    conn.send({ t: "jarvis_interrupt" });
    const target = attachedTarget();
    if (attachedPane && target?.agent.state === "working") {
      conn.send({ t: "interrupt", pane: attachedPane });
    }
    renderBannerAndControls();
  }

  async function openOutputPicker() {
    const android = isAndroidDevice();
    const canPickSink = supportsAudioOutputSelection();
    const devices = canPickSink ? await listAudioOutputs() : [];
    const currentSink = voiceOutputDeviceId();
    const currentRoute = voiceAudioRoute();
    const items: HTMLElement[] = [];

    if (android) {
      items.push(h("div", { class: "jv-pick-section" }, "Android audio mode"));
      const routeRows: Array<{ id: "earpiece" | "speaker"; label: string; sub: string; icon: () => SVGSVGElement }> = [
        {
          id: "earpiece",
          label: "Echo-cancelled (full-duplex)",
          sub: "Voice Stop barge-in · uses Android call volume",
          icon: earpieceIcon,
        },
        {
          id: "speaker",
          label: "Loud speaker (half-duplex)",
          sub: "Full loudspeaker & media volume · tap Stop to cut in",
          icon: speakerIcon,
        },
      ];
      for (const r of routeRows) {
        const selected = currentRoute === r.id;
        items.push(
          h(
            "button",
            {
              type: "button",
              class: `jv-pick-row${selected ? " is-selected" : ""}`,
              onclick: () => {
                setVoiceAudioRoute(r.id);
                void close();
                renderBannerAndControls();
                if (wantListening && mode !== "muted" && mode !== "paused") {
                  void restartSession(mode === "engaged");
                }
              },
            },
            h("span", { class: "jv-pick-icon" }, r.icon()),
            h("span", { class: "jv-pick-text" }, h("span", { class: "jv-pick-name" }, r.label), h("span", { class: "jv-pick-sub" }, r.sub)),
            selected ? h("span", { class: "jv-pick-check" }, "✓") : null,
          ),
        );
      }
    }

    if (canPickSink) {
      if (android) items.push(h("div", { class: "jv-pick-section" }, "Output device"));
      const list: Array<{ id: string; label: string; sub?: string }> = [
        { id: "", label: "System default", sub: "Follows your OS or Bluetooth default output" },
      ];
      for (const d of devices) {
        if (!d.id || d.id === "default") continue;
        list.push({ id: d.id, label: d.label });
      }
      for (const dev of list) {
        const selected = (currentSink || "") === dev.id;
        items.push(
          h(
            "button",
            {
              type: "button",
              class: `jv-pick-row${selected ? " is-selected" : ""}`,
              onclick: async () => {
                setVoiceOutputDeviceId(dev.id);
                void close();
                if (audio) {
                  const ok = await audio.setOutputDevice(dev.id);
                  if (ok) toast(`Output: ${dev.label}`);
                  else if (dev.id) toast("Could not switch to that speaker; using system default", "error");
                }
                renderBannerAndControls();
              },
            },
            h("span", { class: "jv-pick-icon" }, speakerIcon()),
            h(
              "span",
              { class: "jv-pick-text" },
              h("span", { class: "jv-pick-name" }, dev.label),
              dev.sub ? h("span", { class: "jv-pick-sub" }, dev.sub) : null,
            ),
            selected ? h("span", { class: "jv-pick-check" }, "✓") : null,
          ),
        );
      }
      const md = navigator.mediaDevices as MediaDevices & { selectAudioOutput?: () => Promise<MediaDeviceInfo> };
      if (typeof md?.selectAudioOutput === "function") {
        items.push(
          h(
            "button",
            {
              type: "button",
              class: "jv-pick-row",
              onclick: async () => {
                try {
                  const chosen = await md.selectAudioOutput!();
                  if (chosen?.deviceId) {
                    setVoiceOutputDeviceId(chosen.deviceId);
                    if (audio) await audio.setOutputDevice(chosen.deviceId);
                    toast(`Output: ${chosen.label || "Selected speaker"}`);
                    void close();
                    renderBannerAndControls();
                  }
                } catch {
                  // user cancelled picker
                }
              },
            },
            h("span", { class: "jv-pick-icon" }, plusIcon()),
            h("span", { class: "jv-pick-text" }, h("span", { class: "jv-pick-name" }, "Choose another speaker…")),
          ),
        );
      }
      if (list.length === 1 && !audio) {
        items.push(
          h(
            "p",
            { class: "hint" },
            "Allow microphone access to list every speaker connected to this computer.",
          ),
        );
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

    const sheet = h("div", { class: "jv-pick-sheet" }, h("h2", null, "Audio output"), h("div", { class: "jv-pick-list" }, ...items));
    const close = openSheet(sheet);
  }

  function attachPane(pane: string | null) {
    const prev = attachedPane;
    pendingSwitch = null;
    attachedPane = pane;
    localReply = null;
    heardText = "";
    spokenText = "";
    if (pane) {
      const target = findLiveAgentPane(tree, pane);
      attachedName = target?.session.name ?? attachedName ?? null;
      attachedDialog = target ? openDialog(pane, target.agent.dialog) : null;
    } else {
      attachedName = null;
      attachedDialog = null;
    }
    if (sid && prev !== pane) {
      conn.send({ t: "jarvis_attach", pane });
    }
    renderAll();
  }

  function confirmPendingSwitch() {
    const req = pendingSwitch;
    pendingSwitch = null;
    if (!req || req.pane === attachedPane) {
      renderBannerAndControls();
      return;
    }
    if (sid && !starting && mode !== "muted" && mode !== "paused") {
      attachPane(req.pane);
      return;
    }
    const preCtx = createUnlockedAudioContext(isAndroidDevice() && voiceAudioRoute() === "speaker");
    stopActiveReadAloud();
    attachedPane = req.pane;
    const target = findLiveAgentPane(tree, req.pane);
    attachedName = target?.session.name ?? req.name;
    attachedDialog = target ? openDialog(req.pane, target.agent.dialog) : null;
    localReply = null;
    heardText = "";
    spokenText = "";
    renderAll();
    void startListening(false, preCtx, { supersede: true });
  }

  function openSessionPicker() {
    const targets = liveAgentTargets(tree);
    const list = h("div", { class: "jv-pick-list" });

    const noneRow = h(
      "button",
      {
        type: "button",
        class: `jv-pick-row${attachedPane === null ? " is-selected" : ""}`,
        onclick: () => {
          void close();
          attachPane(null);
        },
      },
      h("span", { class: "jv-pick-icon" }, "○"),
      h("span", { class: "jv-pick-text" }, h("span", { class: "jv-pick-name" }, "No session"), h("span", { class: "jv-pick-sub" }, "Quick local answers only")),
      attachedPane === null ? h("span", { class: "jv-pick-check" }, "✓") : null,
    );
    list.append(noneRow);

    for (const t of targets) {
      const selected = t.pane.key === attachedPane;
      const st = t.agent.state === "idle" ? "idle" : t.agent.state;
      list.append(
        h(
          "button",
          {
            type: "button",
            class: `jv-pick-row${selected ? " is-selected" : ""}`,
            onclick: () => {
              void close();
              attachPane(t.pane.key);
            },
          },
          h("span", { class: "jv-pick-icon" }, agentIcon(t.agent.kind)),
          h(
            "span",
            { class: "jv-pick-text" },
            h("span", { class: "jv-pick-name" }, t.session.name),
            h("span", { class: "jv-pick-sub" }, `${t.agent.kind} · ${st}`),
          ),
          selected ? h("span", { class: "jv-pick-check" }, "✓") : null,
        ),
      );
    }

    const startNewBtn = h(
      "button",
      {
        type: "button",
        class: "primary jv-pick-start",
        onclick: () => {
          void close().then(() => {
            openStartSessionSheet({
              agentOnly: true,
              onStart: () => {
                disarmCreate?.();
                disarmCreate = armJarvisCreate((pane) => {
                  disarmCreate = null;
                  justCreatedUntil = Date.now() + 8000;
                  attachPane(pane);
                  setExpanded(false);
                  location.hash = `#/chat/${encodeURIComponent(pane)}`;
                });
              },
            });
          });
        },
      },
      plusIcon(),
      h("span", null, "Start new…"),
    );

    const sheet = h("div", { class: "jv-pick-sheet" }, h("h2", null, "Jarvis session"), list, startNewBtn);
    const close = openSheet(sheet);
  }

  // --- Server & Lifecycle Events ---
  conn.on((m: ServerMsg) => {
    if (m.t === "tree") {
      tree = m;
      const nowReady = Boolean(m.voice?.ready);
      const becameReady = !wasVoiceReady && nowReady;
      wasVoiceReady = nowReady;

      if (!active) return;

      if (attachedPane) {
        const target = findLiveAgentPane(tree, attachedPane);
        if (target) {
          justCreatedUntil = 0;
          attachedName = target.session.name;
          attachedDialog = openDialog(attachedPane, target.agent.dialog);
        } else if (Date.now() >= justCreatedUntil) {
          attachedPane = null;
          attachedName = null;
          attachedDialog = null;
        }
      }
      if (pendingSwitch) {
        const sw = findLiveAgentPane(tree, pendingSwitch.pane);
        if (sw) pendingSwitch = { pane: pendingSwitch.pane, name: sw.session.name };
        else pendingSwitch = null;
      }

      if (!nowReady && sid) {
        stopAudioAndBackend(false);
        mode = "paused";
        lastError = "Voice service went offline";
      } else if (becameReady && wantListening && mode !== "muted" && !sid && !starting) {
        scheduleReconnect();
      }
      renderAll();
      return;
    }

    if (!active) return;

    if (m.t === "error" && m.pane && m.sig && attachedPane === m.pane && renderedDialogKey === `${m.pane}::${m.sig}`) {
      unlockDialog(dialogBox);
      return;
    }

    if (m.t === "voice.ready") {
      if (m.sid && m.sid !== sid) return;
      lastError = "";
      renderBannerAndControls();
      return;
    }

    if (m.t === "voice.audio") {
      if (m.sid !== undefined && m.sid !== sid) return;
      if (mode === "muted" || mode === "paused") return;
      stopActiveReadAloud();
      heardPip.cancel();
      audio?.enqueuePcm16(m.pcm16, m.sample_rate);
      return;
    }

    if (m.t === "voice.audio_end") {
      if (m.sid !== undefined && m.sid !== sid) return;
      audio?.markUtteranceEnd();
      return;
    }

    if (m.t === "voice.interrupt_audio") {
      if (m.sid && m.sid !== sid) return;
      audio?.interruptPlayback();
      return;
    }

    if (m.t === "voice.error") {
      if (m.sid && m.sid !== sid) return;
      lastError = m.text;
      if (expanded) toast(m.text, "error");
      stopAudioAndBackend(false);
      mode = "paused";
      renderAll();
      scheduleReconnect();
      return;
    }

    if (m.t === "voice.exit") {
      if (m.sid && m.sid !== sid) return;
      stopAudioAndBackend(false);
      mode = "paused";
      renderAll();
      scheduleReconnect();
      return;
    }

    if (m.t === "jarvis.state") {
      if (m.sid && m.sid !== sid) return;
      const prevPhase = phase;
      const nextMode: JarvisViewMode = m.mode === "engaged" ? "engaged" : "standby";
      mode = nextMode;
      phase = m.phase || (nextMode === "engaged" ? "listening" : "standby");
      awaitingSleep = Boolean(m.awaiting_sleep);
      if (m.heard !== undefined && m.heard !== null) heardText = m.heard;
      if (m.spoken !== undefined && m.spoken !== null) spokenText = m.spoken;
      if (nextMode === "standby") {
        heardText = "";
        spokenText = "";
      }
      if (nextMode === "engaged" && phase === "thinking") {
        if (prevPhase !== "thinking" && heardText.trim().length > 0) {
          heardPip.wait(() => playHeardPip(audio?.audioContext));
        }
      } else if (nextMode !== "engaged" || phase !== "speaking") {
        // "speaking" comes before its first sound, which can take a while: that sound cancels it.
        heardPip.cancel();
      }
      renderBannerAndControls();
      renderSheetBody();
      publish();
      return;
    }

    if (m.t === "jarvis.wake") {
      if (m.sid !== undefined && m.sid !== sid) return;
      if (mode === "muted" || mode === "paused") return;
      mode = "engaged";
      phase = "hearing";
      awaitingSleep = false;
      heardPip.cancel();
      void playWakeChime(audio?.audioContext);
      renderBannerAndControls();
      publish();
      return;
    }

    if (m.t === "jarvis.sleep") {
      if (m.sid !== undefined && m.sid !== sid) return;
      if (mode === "muted" || mode === "paused") return;
      mode = "standby";
      phase = "standby";
      awaitingSleep = false;
      heardText = "";
      spokenText = "";
      heardPip.cancel();
      playStandbyTone(audio?.audioContext);
      renderBannerAndControls();
      renderSheetBody();
      publish();
      return;
    }

    if (m.t === "jarvis.attached") {
      if (m.sid && m.sid !== sid) return;
      const switched = attachedPane !== (m.pane ?? null);
      attachedPane = m.pane ?? null;
      attachedName = m.session_name ?? null;
      attachedDialog = attachedPane ? openDialog(attachedPane, m.dialog ?? null) : null;
      if (pendingSwitch && pendingSwitch.pane === attachedPane) pendingSwitch = null;
      if (switched) {
        localReply = null;
        heardText = "";
        spokenText = "";
      }
      renderAll();
      return;
    }

    if (m.t === "jarvis.reply") {
      if (m.sid && m.sid !== sid) return;
      localReply = m.text;
      renderSheetBody();
      return;
    }
  });

  conn.onStatus((online) => {
    if (!active) return;
    if (!online) {
      if (sid || starting) {
        const wasWanting = wantListening || starting;
        requestedEngaged = starting ? requestedEngaged : mode === "engaged";
        stopAudioAndBackend(false);
        wantListening = wasWanting;
        mode = "paused";
        phase = "paused";
        lastError = "Disconnected — waiting to reconnect…";
        renderAll();
      }
    } else if (wantListening && mode !== "muted" && !sid && !starting) {
      scheduleReconnect();
    }
  });

  conn.onLocked(() => {
    pausedByHide = false;
    resumeAfterReconnect = false;
    if (!active) return;
    teardownTo(nextJarvisModeOnTeardown(), true);
  });

  document.addEventListener("visibilitychange", () => {
    if (!active) return;
    if (document.hidden) {
      const target = jarvisHidePauseTarget(
        active,
        conn.locked,
        mode,
        starting,
        requestedEngaged,
        wantListening || resumeAfterReconnect,
      );
      resumeAfterReconnect = false;
      pausedByHide = target.shouldAutoResume;
      resumeEngaged = target.resumeEngaged;
      teardownTo(nextJarvisModeOnTeardown(), true);
    } else if (active && pausedByHide && !conn.locked && mode === "paused" && !starting) {
      pausedByHide = false;
      resumeAfterReconnect = false;
      requestedEngaged = resumeEngaged;
      if (conn.online && tree?.voice?.ready) {
        void startListening(resumeEngaged, null, { supersede: true });
      } else {
        wantListening = true;
        resumeAfterReconnect = true;
      }
    }
  });

  // --- Controller API ---
  return {
    activateForPane(pane: string, preCtx: AudioContext | null) {
      pausedByHide = false;
      resumeAfterReconnect = false;
      if (conn.locked || document.hidden) {
        closeCtx(preCtx);
        return;
      }
      tree = currentTree();
      if (!tree?.voice) {
        closeCtx(preCtx);
        toast("Configure --voice-url to enable Jarvis mode", "error");
        return;
      }

      // Already active on this exact pane -> open the hoverover sheet.
      if (active && attachedPane === pane) {
        pendingSwitch = null;
        closeCtx(preCtx);
        if (expanded) renderAll();
        else setExpanded(true);
        return;
      }

      // Active on a different pane -> open the sheet with a warning button asking to confirm switch.
      if (active && attachedPane !== pane) {
        closeCtx(preCtx);
        const target = findLiveAgentPane(tree, pane);
        pendingSwitch = { pane, name: target?.session.name ?? pane };
        if (expanded) renderAll();
        else setExpanded(true);
        return;
      }

      // Fresh entry into Jarvis mode: mount collapsed orb at default center-above-composer position
      // in Standby, waiting for the configured activation word.
      if (!tree.voice.ready) {
        closeCtx(preCtx);
        toast("Voice service is not ready yet", "error");
        return;
      }
      active = true;
      expanded = false;
      pendingSwitch = null;
      orbPos = null;
      userDragged = false;
      saveStoredOrbPos(null);
      attachedPane = pane;
      const target = findLiveAgentPane(tree, pane);
      attachedName = target?.session.name ?? null;
      attachedDialog = target ? openDialog(pane, target.agent.dialog) : null;
      localReply = null;
      heardText = "";
      spokenText = "";
      lastError = "";
      placeOrbInitial();
      renderAll();
      void startListening(false, preCtx, { supersede: true });
    },

    routeChanged() {
      if (!active) return;
      if (pendingSwitch && !isViewingPane(location.hash, pendingSwitch.pane)) {
        pendingSwitch = null;
      }
      if (!userDragged) keepOrbInViewport();
      if (expanded) {
        renderBannerAndControls();
        renderSheetBody();
      }
    },

    interruptForReadAloud() {
      if (!active) return;
      if (audioPlaying) {
        audio?.interruptPlayback();
        audioPlaying = false;
        renderBannerAndControls();
      }
      if (sid) conn.send({ t: "jarvis_interrupt" });
    },

    audioRouteChanged() {
      if (!active) return;
      renderBannerAndControls();
      if ((wantListening || starting) && mode !== "muted" && mode !== "paused") {
        void restartSession(starting ? requestedEngaged : mode === "engaged");
      }
    },
  };
}
