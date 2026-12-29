// Always-listening Jarvis mode (#/jarvis): kitchen-counter display with wake/sleep words,
// session switching, local Q&A card pinned above the attached session's full Markdown reply,
// local Web Audio chimes, WakeLock, and strict teardown on lock/hide/leave/Mute.

import { playStandbyTone, playWakeChime } from "./jarvischime";
import {
  activeJarvisSettings,
  armJarvisCreate,
  consumeJarvisLaunch,
  jarvisBannerText,
  nextJarvisModeOnMuteToggle,
  nextJarvisModeOnTeardown,
  openJarvisSettings,
  type JarvisViewMode,
} from "./jarvissettings";
import { findLiveAgentPane, type LiveAgentTarget, resolveRememberedPane } from "./jarvisstate";
import { conn } from "./conn";
import { dialogView, openDialog } from "./dialog";
import { h, toast } from "./dom";
import { chatIcon, earpieceIcon, gearIcon, micIcon, micOffIcon, plusIcon, speakerIcon } from "./icons";
import { openDrawer } from "./labels";
import { renderMarkdown } from "./markdown";
import { disposeZoomBoxes } from "./zoom";
import { openSheet } from "./sheet";
import { connectionDot } from "./statusdot";
import { agentIcon, currentTree, openStartSessionSheet } from "./tree";
import type { Dialog, ServerMsg, Tree } from "./types";
import {
  isAndroidDevice,
  listAudioOutputs,
  setVoiceAudioRoute,
  setVoiceOutputDeviceId,
  supportsAudioOutputSelection,
  VoiceAudioTransport,
  voiceAudioRoute,
  voiceOutputDeviceId,
} from "./voiceaudio";

const LAST_PANE_KEY = "mobimux.jarvis.pane";

function readRememberedPane(): string | null {
  try {
    const v = localStorage.getItem(LAST_PANE_KEY)?.trim();
    return v || null;
  } catch {
    return null;
  }
}

function saveRememberedPane(pane: string | null) {
  try {
    if (pane) localStorage.setItem(LAST_PANE_KEY, pane);
    else localStorage.removeItem(LAST_PANE_KEY);
  } catch {
    // ignore storage errors
  }
}

function liveAgentTargets(tree: Tree | null): LiveAgentTarget[] {
  if (!tree) return [];
  const out: LiveAgentTarget[] = [];
  for (const srv of tree.servers) {
    for (const s of srv.sessions) {
      if (s.archived || s.aside) continue;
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

export function jarvisView(root: HTMLElement): () => void {
  root.replaceChildren();

  let disposed = false;
  let tree: Tree | null = currentTree();
  let mode: JarvisViewMode = "unstarted";
  let phase = "listening";
  let awaitingSleep = false;
  let wantListening = false;
  let starting = false;
  let startEpoch = 0;
  let sid = 0;
  let audio: VoiceAudioTransport | null = null;
  let audioPlaying = false;
  let pendingAudio: VoiceAudioTransport | null = null;
  let wakeLock: WakeLockSentinel | null = null;
  let disarmCreate: (() => void) | null = null;
  let reconnectTimer: number | null = null;
  let reconnectAttempts = 0;
  let wasVoiceReady = Boolean(tree?.voice?.ready);
  let lastError = "";

  // Attached session state & counter display content.
  let attachedPane: string | null = null;
  let attachedName: string | null = null;
  let attachedReply: string | null = null;
  let attachedDialog: Dialog | null = null;
  let justCreatedUntil = 0;
  let localReply: string | null = null;
  let heardText = "";
  let spokenText = "";

  // Restore last attached pane (or one-shot launch pane from swipe-right Jarvis) if still live;
  // defer while `tree` hasn't arrived yet on reload.
  const launch = consumeJarvisLaunch();
  let pendingRemembered: string | null = null;
  const initialPaneKey = launch?.pane ?? readRememberedPane();
  if (launch?.pane) saveRememberedPane(launch.pane);
  const initialRemembered = resolveRememberedPane(tree, initialPaneKey);
  if (initialRemembered.status === "found") {
    attachedPane = initialRemembered.target.pane.key;
    attachedName = initialRemembered.target.session.name;
    attachedReply = initialRemembered.target.agent.preview ?? null;
    attachedDialog = openDialog(initialRemembered.target.pane.key, initialRemembered.target.agent.dialog);
  } else if (initialRemembered.status === "defer") {
    pendingRemembered = initialRemembered.paneKey;
  } else if (initialRemembered.status === "gone") {
    saveRememberedPane(null);
  }

  // --- Header ---
  const drawerBtn = h(
    "button",
    {
      type: "button",
      class: "icon-btn",
      "aria-label": "Navigation and labels",
      onclick: () => openDrawer(() => {
        if (location.hash === "#/jarvis") location.hash = "#/";
      }),
    },
    "☰",
  );

  const sessionPillIcon = h("span", { class: "jv-pill-icon" });
  const sessionPillLabel = h("span", { class: "jv-pill-label" }, "No session");
  const sessionPillState = h("span", { class: "jv-pill-state", hidden: true });
  const sessionPillBtn = h(
    "button",
    {
      type: "button",
      class: "jv-session-pill",
      "aria-label": "Choose or switch session",
      onclick: () => openSessionPicker(),
    },
    sessionPillIcon,
    sessionPillLabel,
    sessionPillState,
  );

  const dot = connectionDot();
  const gearBtn = h(
    "button",
    {
      type: "button",
      class: "icon-btn",
      "aria-label": "Jarvis settings",
      onclick: () => openJarvisSettings(() => {
        // Hot-restart audio transport if Android route changed while actively listening.
        if (wantListening && mode !== "muted" && mode !== "unstarted") {
          void restartSession();
        }
      }),
    },
    gearIcon(),
  );

  const header = h(
    "header",
    { class: "jv-header" },
    drawerBtn,
    sessionPillBtn,
    h("div", { class: "jv-header-right" }, dot.el, gearBtn),
  );

  // --- State Banner ---
  const bannerDot = h("span", { class: "jv-banner-dot", "aria-hidden": "true" });
  const bannerText = h("span", { class: "jv-banner-text" });
  const bannerBar = h("div", { class: "jv-banner", role: "status", "aria-live": "polite" }, bannerDot, bannerText);

  // --- Counter Reading Area ---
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
            renderReading();
          },
        },
        "×",
      ),
    ),
    localCardBody,
  );

  const startCardBtn = h(
    "button",
    {
      type: "button",
      class: "primary jv-hero-start",
      onclick: () => void startListening(),
    },
    micIcon(),
    h("span", null, "Start listening"),
  ) as HTMLButtonElement;

  const startCardHint = h("p", { class: "jv-start-hint" });
  const startCard = h("div", { class: "jv-start-card" }, startCardBtn, startCardHint);

  const dialogBox = h("div", { class: "jv-dialog-box", hidden: true });
  const mainCardBody = h("div", { class: "jv-main-body" });
  const mainCard = h("article", { class: "jv-reading-card" }, dialogBox, mainCardBody);

  const captionHeard = h("p", { class: "jv-caption-heard", hidden: true });
  const captionSpoken = h("p", { class: "jv-caption-spoken", hidden: true });
  const captionBar = h("div", { class: "jv-caption", hidden: true, "aria-live": "polite" }, captionHeard, captionSpoken);

  const reading = h("main", { class: "jv-reading" }, startCard, localCard, mainCard, captionBar);

  // --- Bottom Control Bar ---
  const muteBtn = h(
    "button",
    {
      type: "button",
      class: "jv-ctrl jv-ctrl-mute",
      onclick: () => onMuteTap(),
    },
    micIcon(),
    h("span", null, "Start"),
  ) as HTMLButtonElement;

  const wakeStandbyBtn = h(
    "button",
    {
      type: "button",
      class: "jv-ctrl jv-ctrl-mode",
      disabled: true,
      onclick: () => onWakeOrStandbyTap(),
    },
    h("span", null, "Talk"),
  ) as HTMLButtonElement;

  const stopBtn = h(
    "button",
    {
      type: "button",
      class: "jv-ctrl jv-ctrl-stop",
      hidden: true,
      onclick: () => onStopTap(),
    },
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
    h("span", null, "Speaker"),
  ) as HTMLButtonElement;

  const openChatBtn = h(
    "button",
    {
      type: "button",
      class: "jv-ctrl jv-ctrl-chat",
      hidden: true,
      onclick: () => {
        if (attachedPane) location.hash = `#/chat/${encodeURIComponent(attachedPane)}`;
      },
    },
    chatIcon(),
    h("span", null, "Open chat"),
  ) as HTMLButtonElement;

  const controls = h("footer", { class: "jv-controls" }, muteBtn, wakeStandbyBtn, stopBtn, outputBtn, openChatBtn);

  const shell = h("div", { class: "jv-shell", "data-jarvis-mode": mode }, header, bannerBar, reading, controls);
  root.append(shell);

  // --- Wake Lock ---
  async function acquireWakeLock() {
    if (disposed || wakeLock || document.hidden) return;
    if (!("wakeLock" in navigator) || !navigator.wakeLock?.request) return;
    try {
      const sentinel = await navigator.wakeLock.request("screen");
      if (disposed || !wantListening || mode === "muted" || mode === "unstarted") {
        void sentinel.release().catch(() => {});
        return;
      }
      wakeLock = sentinel;
      sentinel.addEventListener("release", () => {
        if (wakeLock === sentinel) wakeLock = null;
      });
    } catch {
      // Wake lock unsupported or denied by battery saver; degrade gracefully.
    }
  }

  function releaseWakeLock() {
    const wl = wakeLock;
    wakeLock = null;
    if (wl) void wl.release().catch(() => {});
  }

  // --- Rendering ---
  function firstWakePhrase(): string {
    return activeJarvisSettings(tree).wake_phrases[0] ?? "Computer";
  }

  function attachedTarget(): LiveAgentTarget | null {
    return findLiveAgentPane(tree, attachedPane);
  }

  function renderHeader() {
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

  let lastStartBtnKey = "";
  let lastMuteBtnKey = "";
  let lastModeBtnKey = "";

  function renderBannerAndControls() {
    shell.dataset.jarvisMode = mode;
    shell.dataset.jarvisPhase = phase;

    const voiceCfg = tree?.voice;
    if (!voiceCfg) {
      bannerText.textContent = "Voice service not configured on this server";
      startCardBtn.disabled = true;
      startCardHint.textContent = "Start mobimux with --voice-url to enable always-listening Jarvis mode.";
      startCard.hidden = false;
      muteBtn.disabled = true;
      wakeStandbyBtn.disabled = true;
      stopBtn.hidden = true;
      openChatBtn.hidden = !attachedPane;
      return;
    }

    if (!voiceCfg.ready) {
      bannerText.textContent = wantListening
        ? "Voice service unavailable — reconnecting…"
        : "Voice service unavailable";
    } else if (lastError) {
      bannerText.textContent = lastError;
    } else {
      bannerText.textContent = jarvisBannerText(mode, phase, firstWakePhrase(), awaitingSleep);
    }

    startCard.hidden = mode !== "unstarted";
    startCardBtn.disabled = starting || !voiceCfg.ready;
    const startKey = starting ? "starting" : "ready";
    if (startKey !== lastStartBtnKey) {
      lastStartBtnKey = startKey;
      startCardBtn.replaceChildren(micIcon(), h("span", null, starting ? "Starting…" : "Start listening"));
    }
    startCardHint.textContent = attachedPane
      ? `Tap once to enable microphone and wake on "${firstWakePhrase()}".`
      : `Tap once to listen for "${firstWakePhrase()}", answer quick questions, or switch between agent sessions.`;

    muteBtn.disabled = starting || (!voiceCfg.ready && mode === "unstarted");
    muteBtn.classList.toggle("is-muted", mode === "muted");
    const muteKey = mode === "unstarted" ? "start" : mode === "muted" ? "unmute" : "mute";
    if (muteKey !== lastMuteBtnKey) {
      lastMuteBtnKey = muteKey;
      if (muteKey === "start") {
        muteBtn.replaceChildren(micIcon(), h("span", null, "Start"));
      } else if (muteKey === "unmute") {
        muteBtn.replaceChildren(micOffIcon(), h("span", null, "Unmute"));
      } else {
        muteBtn.replaceChildren(micOffIcon(), h("span", null, "Mute"));
      }
    }

    const active = mode === "standby" || mode === "engaged";
    wakeStandbyBtn.disabled = !active || !voiceCfg.ready;
    const modeKey = mode === "engaged" ? "standby" : "talk";
    if (modeKey !== lastModeBtnKey) {
      lastModeBtnKey = modeKey;
      wakeStandbyBtn.replaceChildren(h("span", null, modeKey === "standby" ? "Stand by" : "Talk"));
    }
    wakeStandbyBtn.classList.toggle("is-engaged", mode === "engaged");

    const agentWorking = attachedTarget()?.agent.state === "working";
    const canStop =
      audioPlaying ||
      (mode === "engaged" && (phase === "speaking" || phase === "thinking" || phase === "waiting_agent" || agentWorking));
    stopBtn.hidden = !canStop;

    openChatBtn.hidden = !attachedPane;
  }

  let renderedLocalText: string | null = null;
  let renderedDialogKey = "";
  let renderedMainPane: string | null | undefined = undefined;
  let renderedMainReply: string | null | undefined = undefined;
  let renderedMainWorking: boolean | undefined = undefined;
  let renderedMainWake = "";

  function renderCaptions() {
    const showCaptions = mode === "engaged" && Boolean(heardText || spokenText);
    captionBar.hidden = !showCaptions;
    captionHeard.hidden = !heardText;
    captionHeard.textContent = heardText ? `You: ${heardText}` : "";
    captionSpoken.hidden = !spokenText;
    captionSpoken.textContent = spokenText ? `Jarvis: ${spokenText}` : "";
  }

  function renderReading() {
    // 1. Compact dismissible local Q&A card above the pinned reply when a session IS attached.
    if (attachedPane && localReply) {
      localCard.hidden = false;
      if (renderedLocalText !== localReply) {
        renderedLocalText = localReply;
        disposeZoomBoxes(localCardBody);
        localCardBody.replaceChildren(renderMarkdown(localReply, () => reading));
      }
    } else {
      localCard.hidden = true;
      renderedLocalText = null;
    }

    // 2. Live interactive dialog card — cached by pane + dialog signature so streaming captions
    //    never tear down an open free-text input or leak its completion listener.
    const activeDlg = attachedPane ? openDialog(attachedPane, attachedDialog) : null;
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
              renderReading();
            },
            false,
          ),
        );
      } else {
        dialogBox.hidden = true;
        dialogBox.replaceChildren();
      }
    }

    // 3. Main reading card: pinned attached reply, or unattached local Q&A, or calm guidance.
    const displayText = attachedPane ? attachedReply : localReply;
    const isWorking = attachedTarget()?.agent.state === "working";
    const wake = firstWakePhrase();
    if (
      renderedMainPane !== attachedPane ||
      renderedMainReply !== displayText ||
      (!displayText && (renderedMainWorking !== isWorking || renderedMainWake !== wake))
    ) {
      renderedMainPane = attachedPane;
      renderedMainReply = displayText;
      renderedMainWorking = isWorking;
      renderedMainWake = wake;
      disposeZoomBoxes(mainCardBody);
      mainCardBody.replaceChildren();
      if (displayText) {
        mainCardBody.append(renderMarkdown(displayText, () => reading));
      } else if (attachedPane) {
        const msg = isWorking
          ? `${attachedName ?? "Session"} is working…`
          : `Attached to ${attachedName ?? "session"}. Say "${wake}" to ask a question or send instructions.`;
        mainCardBody.append(h("p", { class: "jv-empty" }, msg));
      } else {
        mainCardBody.append(
          h(
            "div",
            { class: "jv-welcome" },
            h("p", { class: "jv-empty" }, `Say "${wake}" for a quick answer, or attach a session.`),
            h(
              "ul",
              { class: "jv-examples" },
              h("li", null, `"${wake}, how many grams in a cup of flour?"`),
              h("li", null, `"${wake}, switch to cooking"`),
              h("li", null, `"${wake}, start new research session"`),
              h("li", null, `"Thank you" or "That's all" to return to Standby`),
            ),
          ),
        );
      }
    }

    renderCaptions();
  }

  function renderAll() {
    renderHeader();
    renderBannerAndControls();
    renderReading();
  }

  // --- Audio & Session Lifecycle ---
  function clearReconnectTimer() {
    if (reconnectTimer !== null) {
      window.clearTimeout(reconnectTimer);
      reconnectTimer = null;
    }
  }

  function stopAudioAndBackend(sendStop: boolean) {
    startEpoch++;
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
    audioPlaying = false;
    if (sendStop && activeSid) {
      conn.send({ t: "jarvis_stop" });
    }
  }

  let preUnlockedCtx: AudioContext | null = launch?.audioCtx ?? null;

  async function startListening() {
    if (disposed || starting) return;
    if (!tree?.voice?.ready) {
      toast("Voice service is not ready yet", "error");
      return;
    }
    starting = true;
    lastError = "";
    renderBannerAndControls();

    stopAudioAndBackend(false);
    const myEpoch = ++startEpoch;
    const nextSid = Date.now() & 0x7fffffff || 1;
    const transport = new VoiceAudioTransport();
    const initialCtx = preUnlockedCtx;
    preUnlockedCtx = null;
    pendingAudio = transport;
    let ok = true;
    try {
      await transport.start(
        (b64) => {
          if (disposed || audio !== transport || sid !== nextSid) return;
          conn.send({ t: "voice_audio", sid: nextSid, pcm16: b64 });
        },
        initialCtx,
        (playing) => {
          if (disposed || audio !== transport) return;
          audioPlaying = playing;
          renderBannerAndControls();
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
    if (myEpoch !== startEpoch || !ok || disposed || document.hidden) {
      transport.stop();
      if (myEpoch === startEpoch) {
        starting = false;
        wantListening = false;
        mode = "unstarted";
        renderAll();
      }
      return;
    }

    starting = false;
    audio = transport;
    sid = nextSid;
    wantListening = true;
    mode = "standby";
    phase = "listening";
    awaitingSleep = false;
    heardText = "";
    spokenText = "";
    conn.send({ t: "jarvis_start", pane: attachedPane, sid: nextSid });
    void acquireWakeLock();
    renderAll();
  }

  async function restartSession() {
    if (disposed || !wantListening || mode === "muted" || document.hidden || !tree?.voice?.ready) return;
    await startListening();
  }

  function teardownTo(nextMode: JarvisViewMode, sendStop: boolean) {
    wantListening = false;
    starting = false;
    mode = nextMode;
    phase = "listening";
    awaitingSleep = false;
    heardText = "";
    spokenText = "";
    stopAudioAndBackend(sendStop);
    renderAll();
  }

  // --- Controls ---
  function onMuteTap() {
    const action = nextJarvisModeOnMuteToggle(mode);
    if (action === "mute") {
      teardownTo("muted", true);
    } else {
      void startListening();
    }
  }

  function onWakeOrStandbyTap() {
    if (!sid) return;
    if (mode === "standby") {
      conn.send({ t: "jarvis_wake", sid });
    } else if (mode === "engaged") {
      audio?.interruptPlayback();
      conn.send({ t: "jarvis_standby", sid });
    }
  }

  function onStopTap() {
    audio?.interruptPlayback();
    if (sid) conn.send({ t: "jarvis_interrupt", sid });
    if (attachedPane && attachedTarget()?.agent.state === "working") {
      conn.send({ t: "interrupt", pane: attachedPane });
    }
  }

  function attachPane(pane: string | null, freshlyCreated = false) {
    pendingRemembered = null;
    justCreatedUntil = freshlyCreated && pane ? Date.now() + 8000 : 0;
    if (pane) {
      const target = findLiveAgentPane(tree, pane);
      const samePane = attachedPane === pane;
      attachedPane = pane;
      attachedName = target?.session.name ?? (samePane ? attachedName : "Starting…");
      attachedReply = target?.agent.preview ?? null;
      attachedDialog = openDialog(pane, target?.agent.dialog);
    } else {
      attachedPane = null;
      attachedName = null;
      attachedReply = null;
      attachedDialog = null;
    }
    localReply = null;
    saveRememberedPane(pane);
    if (sid && (mode === "standby" || mode === "engaged")) {
      conn.send({ t: "jarvis_attach", pane, sid });
    }
    renderAll();
  }

  // --- Audio Output Picker Sheet ---
  async function openOutputPicker() {
    const android = isAndroidDevice();
    const canPickSink = supportsAudioOutputSelection();
    const outputs = canPickSink ? await listAudioOutputs() : [];
    const currentSink = voiceOutputDeviceId();
    const currentRoute = voiceAudioRoute();
    let closeSheet: () => Promise<void> = () => Promise.resolve();

    const makeRow = (
      iconEl: Node,
      title: string,
      subtitle: string,
      selected: boolean,
      onClick: () => void,
    ) =>
      h(
        "button",
        {
          type: "button",
          class: `jv-pick-row${selected ? " is-selected" : ""}`,
          onclick: () => {
            onClick();
            void closeSheet();
          },
        },
        h("span", { class: "jv-pick-icon" }, iconEl),
        h(
          "span",
          { class: "jv-pick-text" },
          h("span", { class: "jv-pick-name" }, title),
          subtitle ? h("span", { class: "jv-pick-sub" }, subtitle) : null,
        ),
        selected ? h("span", { class: "jv-pick-check" }, "✓") : null,
      );

    const list = h("div", { class: "jv-pick-list" });

    if (android) {
      const switchRoute = (next: "speaker" | "earpiece") => {
        if (voiceAudioRoute() === next) return;
        setVoiceAudioRoute(next);
        if (wantListening && mode !== "muted" && mode !== "unstarted") {
          void restartSession();
        }
      };
      list.append(
        makeRow(
          earpieceIcon(),
          "Echo-cancelled (full-duplex)",
          "Hardware AEC for voice Stop barge-in (uses call volume on Android)",
          currentRoute === "earpiece",
          () => switchRoute("earpiece"),
        ),
        makeRow(
          speakerIcon(),
          "Loud speaker (half-duplex)",
          "Full-volume loudspeaker & media volume on phones",
          currentRoute === "speaker",
          () => switchRoute("speaker"),
        ),
      );
    }

    if (canPickSink) {
      if (android && outputs.length > 1) {
        list.append(h("div", { class: "jv-pick-section" }, "Output devices"));
      }
      const activeSink =
        outputs.length > 1 && !outputs.some((o) => o.id === currentSink) ? "" : currentSink;
      for (const opt of outputs) {
        const selected = activeSink === opt.id;
        const sub = opt.subtitle || (opt.id ? "" : "Follows OS default output");
        list.append(
          makeRow(speakerIcon(), opt.label, sub, selected, () => {
            setVoiceOutputDeviceId(opt.id);
            if (audio) {
              void audio.setOutputDevice(opt.id).then((applied) => {
                if (applied) toast(`Output: ${opt.label}`);
                else if (opt.id) toast("Could not switch to that speaker; using system default", "error");
              });
            } else {
              toast(`Output: ${opt.label}`);
            }
          }),
        );
      }

      // Let browsers with selectAudioOutput() expose additional outputs before mic permission.
      const md = navigator.mediaDevices as MediaDevices & {
        selectAudioOutput?: () => Promise<MediaDeviceInfo>;
      };
      if (typeof md?.selectAudioOutput === "function") {
        list.append(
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
                  }
                } catch {
                  // User cancelled browser output picker.
                }
                void closeSheet();
              },
            },
            h("span", { class: "jv-pick-icon" }, plusIcon()),
            h("span", { class: "jv-pick-text" }, h("span", { class: "jv-pick-name" }, "Choose another output…")),
          ),
        );
      }
    }

    const hintText = !android && !canPickSink
      ? "This browser routes audio through your device's system output settings."
      : canPickSink && outputs.length <= 1
        ? "Tap Start listening and allow microphone access to list every speaker connected to this computer."
        : "";

    const sheet = h(
      "div",
      { class: "jv-pick-sheet" },
      h("h2", null, "Audio output"),
      list,
      hintText ? h("p", { class: "hint" }, hintText) : null,
    );
    closeSheet = openSheet(sheet);
  }

  // --- Session Picker & Start New Session Sheets ---
  function openSessionPicker() {
    const targets = liveAgentTargets(tree);
    let closeSheet: () => Promise<void> = () => Promise.resolve();

    const pickRow = (
      iconEl: HTMLElement | null,
      title: string,
      subtitle: string,
      selected: boolean,
      onClick: () => void,
    ) =>
      h(
        "button",
        {
          type: "button",
          class: `jv-pick-row${selected ? " is-selected" : ""}`,
          onclick: () => {
            onClick();
            void closeSheet();
          },
        },
        iconEl ? h("span", { class: "jv-pick-icon" }, iconEl) : h("span", { class: "jv-pick-icon" }),
        h(
          "span",
          { class: "jv-pick-text" },
          h("span", { class: "jv-pick-name" }, title),
          subtitle ? h("span", { class: "jv-pick-sub" }, subtitle) : null,
        ),
        selected ? h("span", { class: "jv-pick-check" }, "✓") : null,
      );

    const list = h(
      "div",
      { class: "jv-pick-list" },
      pickRow(null, "No session", "Quick local answers only", attachedPane === null, () => attachPane(null)),
      ...targets.map(({ pane, session, agent }) => {
        const st = agent.state;
        const sub = st === "idle" ? agent.kind : `${agent.kind} · ${st}`;
        return pickRow(
          agentIcon(agent.kind),
          session.name,
          sub,
          attachedPane === pane.key,
          () => attachPane(pane.key),
        );
      }),
    );

    const startNewBtn = h(
      "button",
      {
        type: "button",
        class: "primary jv-pick-start",
        onclick: () => {
          void closeSheet().then(() =>
            openStartSessionSheet({
              agentOnly: true,
              onStart: () => {
                disarmCreate?.();
                disarmCreate = armJarvisCreate((pane) => {
                  if (!disposed) attachPane(pane, true);
                });
              },
            }),
          );
        },
      },
      plusIcon(),
      h("span", null, "Start new session…"),
    );

    const sheet = h("div", { class: "jv-pick-sheet" }, h("h2", null, "Jarvis session"), list, startNewBtn);
    closeSheet = openSheet(sheet);
  }

  // --- Server & Lifecycle Subscriptions ---
  const offMsg = conn.on((m: ServerMsg) => {
    if (disposed) return;

    if (m.t === "tree") {
      tree = m;

      // Resolve a remembered pane deferred during initial page load before clearing storage.
      if (pendingRemembered && !attachedPane) {
        const res = resolveRememberedPane(m, pendingRemembered);
        pendingRemembered = null;
        if (res.status === "found") {
          attachedPane = res.target.pane.key;
          attachedName = res.target.session.name;
          attachedReply = res.target.agent.preview ?? null;
          attachedDialog = openDialog(res.target.pane.key, res.target.agent.dialog);
          if (sid && (mode === "standby" || mode === "engaged")) {
            conn.send({ t: "jarvis_attach", pane: attachedPane, sid });
          }
        } else if (res.status === "gone") {
          saveRememberedPane(null);
        }
      }

      const nowReady = Boolean(m.voice?.ready);
      if (!wasVoiceReady && nowReady && wantListening && mode === "unstarted" && !document.hidden) {
        void startListening();
      }
      wasVoiceReady = nowReady;

      // Sync attached session metadata/dialog even while unstarted or muted.
      if (attachedPane) {
        const target = findLiveAgentPane(m, attachedPane);
        if (!target) {
          if (!sid && Date.now() >= justCreatedUntil) {
            attachedPane = null;
            attachedName = null;
            attachedReply = null;
            attachedDialog = null;
            justCreatedUntil = 0;
            saveRememberedPane(null);
          }
        } else {
          justCreatedUntil = 0;
          attachedName = target.session.name;
          if (!sid && target.agent.preview && !attachedReply) attachedReply = target.agent.preview;
          attachedDialog = openDialog(target.pane.key, target.agent.dialog);
        }
      }
      renderAll();
      return;
    }

    if (m.t === "jarvis.state") {
      if (m.sid !== undefined && m.sid !== sid) return;
      if (mode === "muted" || mode === "unstarted") return;
      reconnectAttempts = 0;
      const nextMode: JarvisViewMode = m.mode === "engaged" ? "engaged" : "standby";
      const nextPhase = m.phase || "listening";
      const nextAwaitingSleep = Boolean(m.awaiting_sleep);
      const bannerChanged =
        mode !== nextMode || phase !== nextPhase || awaitingSleep !== nextAwaitingSleep || lastError !== "";
      mode = nextMode;
      phase = nextPhase;
      awaitingSleep = nextAwaitingSleep;
      let headerChanged = false;
      if (m.pane !== undefined) {
        const nextName = m.session_name ?? (m.pane ? findLiveAgentPane(tree, m.pane)?.session.name ?? null : null);
        if (attachedPane !== m.pane || attachedName !== nextName) headerChanged = true;
        if (attachedPane !== m.pane) {
          pendingRemembered = null;
          saveRememberedPane(m.pane);
        }
        attachedPane = m.pane;
        attachedName = nextName;
      }
      if (mode === "standby") {
        heardText = "";
        spokenText = "";
      } else {
        if (m.heard !== undefined) heardText = m.heard ?? "";
        if (m.spoken !== undefined) spokenText = m.spoken ?? "";
      }
      lastError = "";
      if (headerChanged) renderHeader();
      if (bannerChanged || headerChanged) renderBannerAndControls();
      renderCaptions();
      return;
    }

    if (m.t === "jarvis.wake") {
      if (m.sid !== undefined && m.sid !== sid) return;
      if (mode === "muted" || mode === "unstarted") return;
      mode = "engaged";
      lastError = "";
      void playWakeChime(audio?.audioContext);
      renderBannerAndControls();
      return;
    }

    if (m.t === "jarvis.sleep") {
      if (m.sid !== undefined && m.sid !== sid) return;
      if (mode === "muted" || mode === "unstarted") return;
      mode = "standby";
      phase = "listening";
      awaitingSleep = false;
      heardText = "";
      spokenText = "";
      playStandbyTone(audio?.audioContext);
      renderAll();
      return;
    }

    if (m.t === "jarvis.attached") {
      if (m.sid !== undefined && m.sid !== sid) return;
      const paneChanged = attachedPane !== m.pane;
      pendingRemembered = null;
      attachedPane = m.pane;
      attachedName = m.session_name ?? (m.pane ? findLiveAgentPane(tree, m.pane)?.session.name ?? null : null);
      attachedReply = m.reply ?? null;
      attachedDialog = m.pane ? openDialog(m.pane, m.dialog) : null;
      if (paneChanged) localReply = null;
      saveRememberedPane(m.pane);
      renderAll();
      return;
    }

    if (m.t === "jarvis.reply") {
      if (m.sid !== undefined && m.sid !== sid) return;
      if (m.source === "local") {
        localReply = m.text;
      } else if (!m.pane || m.pane === attachedPane) {
        attachedReply = m.text;
      }
      renderReading();
      return;
    }

    if (m.t === "voice.audio") {
      if (m.sid !== undefined && m.sid !== sid) return;
      if (mode === "muted" || mode === "unstarted") return;
      audio?.enqueuePcm16(m.pcm16, m.sample_rate);
      return;
    }

    if (m.t === "voice.audio_end") {
      if (m.sid !== undefined && m.sid !== sid) return;
      if (mode === "muted" || mode === "unstarted") return;
      audio?.markUtteranceEnd();
      return;
    }

    if (m.t === "voice.interrupt_audio") {
      if (m.sid !== undefined && m.sid !== sid) return;
      audio?.interruptPlayback();
      return;
    }

    if (m.t === "voice.error") {
      if (m.sid !== undefined && m.sid !== sid) return;
      lastError = m.text;
      toast(m.text, "error");
      renderBannerAndControls();
      return;
    }

    if (m.t === "voice.exit") {
      if (m.sid !== undefined && m.sid !== sid) return;
      if (wantListening && mode !== "muted") {
        // Daemon dropped while active; preserve `wantListening` so brief reconnect auto-resumes Standby.
        const readyNow = Boolean(tree?.voice?.ready);
        stopAudioAndBackend(false);
        mode = "unstarted";
        if (readyNow && !document.hidden && reconnectAttempts < 3) {
          const delayMs = [1200, 2500, 5000][reconnectAttempts++] ?? 5000;
          reconnectTimer = window.setTimeout(() => {
            reconnectTimer = null;
            if (!disposed && wantListening && !document.hidden && tree?.voice?.ready && mode === "unstarted") {
              void startListening();
            }
          }, delayMs);
        }
        renderAll();
      }
    }
  });

  const offStatus = conn.onStatus((connected) => {
    if (disposed) return;
    if (!connected) {
      // Stop playback immediately on disconnect, preserve `wantListening` for auto-resume on reconnect.
      audio?.interruptPlayback();
      return;
    }
    if (wantListening && !document.hidden && tree?.voice?.ready && mode !== "muted") {
      void restartSession();
    }
  });

  const offLocked = conn.onLocked(() => {
    if (disposed) return;
    teardownTo(nextJarvisModeOnTeardown("locked"), true);
  });

  const onVisibility = () => {
    if (disposed) return;
    if (document.hidden && (wantListening || starting || pendingAudio || sid || audio)) {
      teardownTo(nextJarvisModeOnTeardown("hidden"), true);
    }
  };
  document.addEventListener("visibilitychange", onVisibility);

  renderAll();
  if (launch?.autoStart && !document.hidden) {
    wantListening = true;
    if (tree?.voice?.ready) {
      void startListening();
    }
  }

  return () => {
    disposed = true;
    if (preUnlockedCtx && preUnlockedCtx.state !== "closed") {
      void preUnlockedCtx.close().catch(() => {});
    }
    preUnlockedCtx = null;
    disarmCreate?.();
    disarmCreate = null;
    document.removeEventListener("visibilitychange", onVisibility);
    offMsg();
    offStatus();
    offLocked();
    dot.stop();
    disposeZoomBoxes(root);
    teardownTo(nextJarvisModeOnTeardown("left"), true);
  };
}
