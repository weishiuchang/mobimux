//! Optional loopback bridge to a local voice concierge daemon (`--voice-url`).
//!
//! When `--voice-url` is not configured, this module does nothing: no background poller runs,
//! `Tree.voice` is omitted, and hands-free uses browser speech as before.

use std::net::IpAddr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::{AUTHORIZATION, HeaderValue};

use crate::app::App;
use crate::monitor::State;
use crate::screen::{Dialog, DialogInput};
use crate::views::Out;

/// Health poll interval while the local voice daemon is reachable and warm.
const HEALTH_POLL_READY: Duration = Duration::from_secs(60);
/// Health poll interval while the local voice daemon is starting or offline.
const HEALTH_POLL_RETRY: Duration = Duration::from_secs(10);
/// Minimum interval between on-demand `/health` probes triggered by Settings.
const PROBE_MIN_GAP: Duration = Duration::from_secs(2);
/// HTTP request timeout for `/health` probes.
const HEALTH_TIMEOUT: Duration = Duration::from_secs(3);
/// HTTP request timeout for `/speak_test` synthesis.
const SPEAK_TEST_TIMEOUT: Duration = Duration::from_secs(20);
/// HTTP response-header timeout for streaming `/speak` read-aloud requests.
const SPEAK_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Per-chunk read timeout while streaming `/speak` audio.
const SPEAK_CHUNK_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum spoken text characters forwarded to `/speak`.
const MAX_READ_TEXT_CHARS: usize = 8_000;
/// Target raw PCM16 bytes per WebSocket `voice.read_audio` frame (~0.34 s @ 24 kHz).
const READ_CHUNK_PCM_BYTES: usize = 16_384;
/// Hard cap on total streamed PCM bytes per read-aloud request (~8.7 min @ 24 kHz int16).
const MAX_READ_STREAM_BYTES: usize = 24 * 1024 * 1024;
/// Bounded lossy audio frame queue (~1 second of 64 ms chunks).
const AUDIO_QUEUE_CAP: usize = 16;
/// Dedicated reliable control & agent event queue cap.
const CTRL_QUEUE_CAP: usize = 32;
/// Maximum raw base64 characters accepted per browser audio frame (~96 KB PCM).
const MAX_AUDIO_B64_LEN: usize = 128 * 1024;
/// Maximum response bytes accepted from `/health` or `/speak_test` (2 MiB).
const MAX_HTTP_BODY_BYTES: usize = 2 * 1024 * 1024;
/// Maximum concurrent concierge action tasks per session.
const MAX_CONCURRENT_ACTIONS: usize = 4;
/// Maximum characters kept for concierge reply narration/context.
pub const MAX_VOICE_REPLY_CHARS: usize = 3000;

/// Reserves channel capacity before checking `is_open`, preventing a locked connection from
/// emitting a frame that waited on outbox backpressure before the lock took effect.
async fn send_guarded<F: Fn() -> bool + ?Sized>(out: &Out, is_open: &F, msg: String) -> bool {
    let Ok(permit) = out.reserve().await else {
        return false;
    };
    if !is_open() {
        return false;
    }
    permit.send(msg);
    true
}

/// Truncates `s` on a UTF-8 character boundary to at most `MAX_VOICE_REPLY_CHARS` characters.
pub fn truncate_reply(s: &str) -> String {
    if s.chars().count() <= MAX_VOICE_REPLY_CHARS {
        return s.to_string();
    }
    s.chars().take(MAX_VOICE_REPLY_CHARS).collect()
}

/// Shared handle letting `views::chat` push live agent events into an active voice session.
pub type VoiceTap = Arc<Mutex<Option<mpsc::Sender<AgentEvent>>>>;

/// Whether a configured voice service runs local models or a hosted provider.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VoiceKind {
    #[default]
    Local,
    Hosted,
}

/// Public voice capability status published in `Tree.voice` only when a voice service is
/// configured.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TreeVoice {
    #[serde(default)]
    pub kind: VoiceKind,
    pub ready: bool,
    pub voices: Vec<String>,
    pub default_voice: String,
    pub sample_rate_in: u32,
    pub sample_rate_out: u32,
}

#[derive(Debug, Deserialize)]
struct DaemonHealth {
    #[serde(default)]
    kind: Option<VoiceKind>,
    #[serde(default)]
    ready: bool,
    #[serde(default)]
    voices: Vec<String>,
    #[serde(default = "default_voice_name")]
    default_voice: String,
    #[serde(default = "default_in_rate")]
    sample_rate_in: u32,
    #[serde(default = "default_out_rate")]
    sample_rate_out: u32,
}

fn default_voice_name() -> String {
    "eponine".into()
}
fn default_in_rate() -> u32 {
    16000
}
fn default_out_rate() -> u32 {
    24000
}

#[derive(Debug, Deserialize)]
pub struct SpeakTestAudio {
    pub voice: String,
    pub sample_rate: u32,
    pub pcm16: String,
}

/// Dedicated reliable browser control commands (never dropped behind mic audio).
#[derive(Debug)]
pub enum VoiceCtrl {
    Replay,
}

/// Live agent session events tapped from `views::chat` into the active voice concierge.
#[derive(Debug, Clone)]
pub enum AgentEvent {
    Meta {
        session: String,
        state: State,
        dialog: Option<Dialog>,
    },
    Tool {
        name: String,
    },
    Dialog(Dialog),
    Reply(String),
}

/// Validated loopback base address for the companion voice daemon.
#[derive(Debug, Clone)]
struct LoopbackUrl {
    http_base: String,
    ws_url: String,
    tcp_addr: String,
}

fn parse_loopback_url(raw: &str) -> Result<LoopbackUrl> {
    let parsed = reqwest::Url::parse(raw.trim()).context("invalid --voice-url")?;
    if parsed.scheme() != "http" {
        bail!(
            "--voice-url must use http:// on loopback (got {})",
            parsed.scheme()
        );
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("--voice-url must not include credentials");
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        bail!("--voice-url must not include a query or fragment");
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow!("--voice-url missing host"))?;
    let is_loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    if !is_loopback {
        bail!(
            "--voice-url must point to a loopback address (127.0.0.1, ::1, or localhost), got {host}"
        );
    }
    let port = parsed.port().unwrap_or(80);
    let path = parsed.path().trim_end_matches('/');
    let host_fmt = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    let http_base = format!("http://{host_fmt}:{port}{path}");
    let ws_url = format!("ws://{host_fmt}:{port}{path}/session");
    let tcp_addr = format!("{host_fmt}:{port}");
    Ok(LoopbackUrl {
        http_base,
        ws_url,
        tcp_addr,
    })
}

/// Optional loopback client for the local voice concierge daemon.
pub struct VoiceClient {
    url: LoopbackUrl,
    token: Option<String>,
    http: reqwest::Client,
    status: RwLock<TreeVoice>,
    last_probe: tokio::sync::Mutex<Option<std::time::Instant>>,
    poll_wake: tokio::sync::Notify,
}

impl VoiceClient {
    pub fn new(raw_url: &str, token: Option<String>) -> Result<Self> {
        let url = parse_loopback_url(raw_url)?;
        // Never follow HTTP redirects: prevents a loopback endpoint from redirecting to a
        // non-loopback or internal host.
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .context("could not build voice HTTP client")?;
        let token = token
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        Ok(Self {
            url,
            token,
            http,
            status: RwLock::new(TreeVoice {
                kind: VoiceKind::Local,
                ready: false,
                voices: Vec::new(),
                default_voice: default_voice_name(),
                sample_rate_in: default_in_rate(),
                sample_rate_out: default_out_rate(),
            }),
            last_probe: tokio::sync::Mutex::new(None),
            poll_wake: tokio::sync::Notify::new(),
        })
    }

    pub fn tree_view(&self) -> TreeVoice {
        self.status
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Resolves a saved voice preference against the daemon's live voice list, falling back
    /// cleanly to the daemon's default voice when switching TTS models.
    pub fn resolve_voice(&self, saved: &str) -> String {
        let tv = self.tree_view();
        let trimmed = saved.trim().to_ascii_lowercase();
        if !trimmed.is_empty() && tv.voices.iter().any(|v| v.eq_ignore_ascii_case(&trimmed)) {
            return trimmed;
        }
        if !tv.default_voice.is_empty() {
            return tv.default_voice;
        }
        tv.voices
            .into_iter()
            .next()
            .unwrap_or_else(default_voice_name)
    }

    fn apply_auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.token {
            Some(tok) => req.bearer_auth(tok),
            None => req,
        }
    }

    fn last_kind(&self) -> VoiceKind {
        self.status.read().unwrap_or_else(|e| e.into_inner()).kind
    }

    /// Probes `/health` once and updates the cached status. Returns true if status changed.
    pub async fn probe_once(&self) -> bool {
        let url = format!("{}/health", self.url.http_base);
        let next = match self
            .apply_auth(self.http.get(&url).timeout(HEALTH_TIMEOUT))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => match read_bounded(resp).await {
                Ok(bytes) => match serde_json::from_slice::<DaemonHealth>(&bytes) {
                    Ok(h) => TreeVoice {
                        kind: h.kind.unwrap_or_else(|| self.last_kind()),
                        ready: h.ready && !h.voices.is_empty(),
                        voices: h.voices,
                        default_voice: h.default_voice,
                        sample_rate_in: h.sample_rate_in,
                        sample_rate_out: h.sample_rate_out,
                    },
                    Err(e) => {
                        tracing::debug!("voice /health parse error: {e}");
                        self.offline_status()
                    }
                },
                Err(e) => {
                    tracing::debug!("voice /health body error: {e}");
                    self.offline_status()
                }
            },
            Ok(resp) => {
                tracing::debug!("voice /health returned HTTP {}", resp.status());
                self.offline_status()
            }
            Err(_) => self.offline_status(),
        };
        let mut guard = self.status.write().unwrap_or_else(|e| e.into_inner());
        if *guard == next {
            false
        } else {
            tracing::info!(
                ready = next.ready,
                voices = next.voices.len(),
                "local voice daemon status changed"
            );
            *guard = next;
            true
        }
    }

    fn offline_status(&self) -> TreeVoice {
        TreeVoice {
            kind: self.last_kind(),
            ready: false,
            voices: Vec::new(),
            default_voice: default_voice_name(),
            sample_rate_in: default_in_rate(),
            sample_rate_out: default_out_rate(),
        }
    }

    /// Probes `/health` on demand when Settings asks for live status, coalescing concurrent
    /// callers and rate-limiting repeated probes to `PROBE_MIN_GAP`.
    pub async fn probe_fresh(&self) -> bool {
        let Ok(mut last) = self.last_probe.try_lock() else {
            return false;
        };
        if last.is_some_and(|t| t.elapsed() < PROBE_MIN_GAP) {
            return false;
        }
        // Record the timestamp before awaiting so disconnecting mid-probe cannot bypass the limit.
        *last = Some(std::time::Instant::now());
        let changed = self.probe_once().await;
        if changed {
            self.poll_wake.notify_one();
        }
        changed
    }

    /// Background poller loop started ONLY when `--voice-url` is provided.
    pub async fn poll_loop(self: Arc<Self>, app: Arc<App>) {
        loop {
            let changed = {
                let mut last = self.last_probe.lock().await;
                if last.is_some_and(|t| t.elapsed() < PROBE_MIN_GAP) {
                    false
                } else {
                    *last = Some(std::time::Instant::now());
                    self.probe_once().await
                }
            };
            if changed {
                app.refresh.notify_one();
            }
            let delay = if self.tree_view().ready {
                HEALTH_POLL_READY
            } else {
                HEALTH_POLL_RETRY
            };
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                _ = self.poll_wake.notified() => {}
            }
        }
    }

    /// Requests a bounded voice-preview clip from the local daemon for Settings -> Test voice.
    pub async fn speak_test(&self, voice: &str) -> Result<SpeakTestAudio> {
        let trimmed = voice.trim();
        if trimmed.len() > 64 {
            bail!("invalid voice name");
        }
        let url = format!("{}/speak_test", self.url.http_base);
        let payload = serde_json::to_vec(&json!({ "voice": trimmed }))?;
        let resp = self
            .apply_auth(
                self.http
                    .post(&url)
                    .timeout(SPEAK_TEST_TIMEOUT)
                    .header("content-type", "application/json")
                    .body(payload),
            )
            .send()
            .await
            .context("local voice daemon is unreachable")?;
        if !resp.status().is_success() {
            let status = resp.status();
            let detail = read_bounded(resp)
                .await
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .unwrap_or_default();
            bail!("voice test failed ({status}): {}", detail.trim());
        }
        let bytes = read_bounded(resp).await?;
        let audio: SpeakTestAudio =
            serde_json::from_slice(&bytes).context("invalid response from voice daemon")?;
        Ok(audio)
    }

    /// Streams TTS audio from `POST /speak` as bounded base64 `voice.read_audio` WebSocket frames
    /// with async backpressure; dropping the future closes the HTTP stream and cancels synthesis.
    pub async fn stream_read<F>(
        &self,
        id: u64,
        voice: &str,
        text: &str,
        out: &Out,
        is_open: F,
    ) -> Result<()>
    where
        F: Fn() -> bool,
    {
        let voice = voice.trim();
        if voice.len() > 64 {
            bail!("invalid voice name");
        }
        let clipped: String = text.trim().chars().take(MAX_READ_TEXT_CHARS).collect();
        if clipped.is_empty() {
            bail!("nothing to read aloud");
        }
        let url = format!("{}/speak", self.url.http_base);
        let payload = serde_json::to_vec(&json!({ "voice": voice, "text": clipped }))?;
        let mut resp = tokio::time::timeout(
            SPEAK_CONNECT_TIMEOUT,
            self.apply_auth(
                self.http
                    .post(&url)
                    .header("content-type", "application/json")
                    .body(payload),
            )
            .send(),
        )
        .await
        .context("local voice daemon timed out")?
        .context("local voice daemon is unreachable")?;

        if !resp.status().is_success() {
            let status = resp.status();
            let detail = read_bounded(resp)
                .await
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .unwrap_or_default();
            bail!("local voice read failed ({status}): {}", detail.trim());
        }

        let sample_rate = resp
            .headers()
            .get("x-sample-rate")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|&r| (8_000..=96_000).contains(&r))
            .unwrap_or_else(default_out_rate);

        let mut pending = Vec::<u8>::with_capacity(READ_CHUNK_PCM_BYTES);
        let mut total_bytes = 0usize;

        while let Some(chunk) = tokio::time::timeout(SPEAK_CHUNK_TIMEOUT, resp.chunk())
            .await
            .context("local voice stream timed out")??
        {
            if !is_open() {
                return Ok(());
            }
            total_bytes = total_bytes.saturating_add(chunk.len());
            if total_bytes > MAX_READ_STREAM_BYTES {
                bail!("local voice stream exceeded maximum length");
            }
            pending.extend_from_slice(&chunk);
            let mut offset = 0usize;
            let step = READ_CHUNK_PCM_BYTES & !1;
            while pending.len().saturating_sub(offset) >= step {
                let msg = json!({
                    "t": "voice.read_audio",
                    "id": id,
                    "sample_rate": sample_rate,
                    "pcm16": B64.encode(&pending[offset..offset + step]),
                })
                .to_string();
                offset += step;
                if !send_guarded(out, &is_open, msg).await {
                    return Ok(());
                }
            }
            if offset > 0 {
                pending.drain(..offset);
            }
        }

        let rem = pending.len() & !1;
        if rem > 0 {
            let msg = json!({
                "t": "voice.read_audio",
                "id": id,
                "sample_rate": sample_rate,
                "pcm16": B64.encode(&pending[..rem]),
            })
            .to_string();
            if !send_guarded(out, &is_open, msg).await {
                return Ok(());
            }
        }
        let _ = send_guarded(
            out,
            &is_open,
            json!({ "t": "voice.read_end", "id": id }).to_string(),
        )
        .await;
        Ok(())
    }

    /// Opens a loopback WebSocket connection to `/session`.
    async fn connect_ws(&self) -> Result<tokio_tungstenite::WebSocketStream<TcpStream>> {
        let tcp = TcpStream::connect(&self.url.tcp_addr)
            .await
            .context("could not connect to local voice daemon")?;
        let mut req = self
            .url
            .ws_url
            .as_str()
            .into_client_request()
            .context("invalid voice WebSocket URL")?;
        if let Some(tok) = &self.token {
            let val = HeaderValue::from_str(&format!("Bearer {tok}"))
                .context("invalid voice token header value")?;
            req.headers_mut().insert(AUTHORIZATION, val);
        }
        let (ws, _) = tokio_tungstenite::client_async(req, tcp)
            .await
            .context("voice WebSocket handshake failed")?;
        Ok(ws)
    }
}

async fn read_bounded(mut resp: reqwest::Response) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if out.len().saturating_add(chunk.len()) > MAX_HTTP_BODY_BYTES {
            bail!("voice daemon response exceeded limit");
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Active handle owned by one unlocked browser connection.
pub struct ActiveVoice {
    pub audio_tx: mpsc::Sender<String>,
    pub ctrl_tx: mpsc::Sender<VoiceCtrl>,
    pub event_tx: mpsc::Sender<AgentEvent>,
    task: tokio::task::JoinHandle<()>,
}

impl ActiveVoice {
    pub fn abort(self) {
        self.task.abort();
    }
}

/// Starts one per-connection voice concierge bridge for `pane`.
pub fn start_session(
    app: Arc<App>,
    client: Arc<VoiceClient>,
    pane: String,
    sid: u64,
    out: Out,
    is_open: Arc<dyn Fn() -> bool + Send + Sync>,
) -> ActiveVoice {
    let (audio_tx, audio_rx) = mpsc::channel(AUDIO_QUEUE_CAP);
    let (ctrl_tx, ctrl_rx) = mpsc::channel(CTRL_QUEUE_CAP);
    let (event_tx, event_rx) = mpsc::channel(CTRL_QUEUE_CAP);
    let pane_task = pane.clone();
    let task = tokio::spawn(async move {
        if let Err(e) = run_session(
            app,
            client,
            &pane_task,
            sid,
            out.clone(),
            is_open.clone(),
            audio_rx,
            ctrl_rx,
            event_rx,
        )
        .await
        {
            tracing::warn!(pane = %pane_task, "local voice session ended: {e:#}");
            let _ = send_guarded(
                &out,
                &*is_open,
                json!({"t": "voice.error", "pane": pane_task, "sid": sid, "text": e.to_string()})
                    .to_string(),
            )
            .await;
        }
    });
    ActiveVoice {
        audio_tx,
        ctrl_tx,
        event_tx,
        task,
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "t")]
enum DaemonMsg {
    #[serde(rename = "ready")]
    Ready {
        voice: String,
        sample_rate_in: u32,
        sample_rate_out: u32,
    },
    #[serde(rename = "audio")]
    Audio { sample_rate: u32, pcm16: String },
    #[serde(rename = "audio_end")]
    AudioEnd,
    #[serde(rename = "interrupt_audio")]
    InterruptAudio,
    #[serde(rename = "status")]
    Status {
        phase: String,
        #[serde(default)]
        heard: Option<String>,
        #[serde(default)]
        spoken: Option<String>,
    },
    #[serde(rename = "action")]
    Action {
        op: String,
        #[serde(default)]
        text: String,
        #[serde(default)]
        option: Option<u32>,
        #[serde(default)]
        options: Vec<u32>,
        #[serde(default)]
        sig: String,
    },
    #[serde(rename = "exit")]
    Exit,
    #[serde(rename = "error")]
    Error { text: String },
}

fn dialog_json(d: &Dialog) -> serde_json::Value {
    let options: Vec<serde_json::Value> = d
        .options
        .iter()
        .map(|o| {
            json!({
                "n": o.n,
                "label": o.label,
                "description": o.description,
                "picked": o.picked,
                "check": o.check,
                "free": o.free,
            })
        })
        .collect();
    json!({
        "sig": d.sig,
        "question": d.question,
        "options": options,
        "nav": d.nav,
        "steps": d.steps,
    })
}

fn session_caps_flags(app: &App, pane: &str) -> (bool, bool, bool) {
    match app.session(pane) {
        Some(rec) => {
            let c = rec.caps();
            (c.prompt, c.answer, c.interrupt)
        }
        None => (false, false, false),
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_session(
    app: Arc<App>,
    client: Arc<VoiceClient>,
    pane: &str,
    sid: u64,
    out: Out,
    is_open: Arc<dyn Fn() -> bool + Send + Sync>,
    mut audio_rx: mpsc::Receiver<String>,
    mut ctrl_rx: mpsc::Receiver<VoiceCtrl>,
    mut event_rx: mpsc::Receiver<AgentEvent>,
) -> Result<()> {
    let ws = client.connect_ws().await?;
    let (mut sink, mut stream) = ws.split();

    let (session_name, state, dialog, last_reply, can_prompt, can_answer, can_interrupt) = {
        let rec = app.session(pane);
        let (can_prompt, can_answer, can_interrupt) = session_caps_flags(&app, pane);
        let name = rec
            .as_ref()
            .map(|r| r.info.name.clone())
            .unwrap_or_else(|| pane.to_string());
        let agent = rec.as_ref().and_then(|r| r.agent.as_ref());
        let state = agent.map_or(State::Idle, |a| a.state);
        let dialog = agent.and_then(|a| a.dialog.as_ref()).map(dialog_json);
        let reply = agent
            .and_then(|a| {
                a.reply
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .or(a.preview.as_deref())
            })
            .map(truncate_reply)
            .unwrap_or_default();
        (
            name,
            state,
            dialog,
            reply,
            can_prompt,
            can_answer,
            can_interrupt,
        )
    };

    let chosen_voice = client.resolve_voice(&app.store.settings().voice);

    let start_frame = json!({
        "t": "start",
        "pane": pane,
        "session_name": session_name,
        "voice": chosen_voice,
        "state": state,
        "can_prompt": can_prompt,
        "can_answer": can_answer,
        "can_interrupt": can_interrupt,
        "dialog": dialog,
        "last_reply": last_reply,
    });
    sink.send(Message::Text(start_frame.to_string().into()))
        .await
        .context("failed to initialize voice session")?;

    // Tracked concurrent action tasks so slow operations (e.g. interrupt waiting up to 8 s)
    // never block audio forwarding or status/barge-in traffic, and abort cleanly on teardown.
    let mut actions = JoinSet::new();

    let res = loop {
        if !is_open() {
            let _ = sink
                .send(Message::Text(json!({"t": "stop"}).to_string().into()))
                .await;
            break Ok(());
        }
        tokio::select! {
            biased;
            // Reap finished background actions.
            Some(_) = actions.join_next(), if !actions.is_empty() => {}
            // Reliable control commands always take priority over audio frames.
            ctrl = ctrl_rx.recv() => {
                let Some(cmd) = ctrl else {
                    let _ = sink.send(Message::Text(json!({"t": "stop"}).to_string().into())).await;
                    break Ok(());
                };
                let frame = match cmd {
                    VoiceCtrl::Replay => json!({"t": "replay"}).to_string(),
                };
                if let Err(e) = sink.send(Message::Text(frame.into())).await {
                    break Err(anyhow!("voice daemon closed: {e}"));
                }
            }
            ev = event_rx.recv() => {
                let Some(ev) = ev else {
                    continue;
                };
                let frame = match ev {
                    AgentEvent::Meta { session, state, dialog } => {
                        let (can_prompt, can_answer, can_interrupt) = session_caps_flags(&app, pane);
                        json!({
                            "t": "event",
                            "kind": "meta",
                            "session_name": session,
                            "state": state,
                            "can_prompt": can_prompt,
                            "can_answer": can_answer,
                            "can_interrupt": can_interrupt,
                            "dialog": dialog.as_ref().map(dialog_json),
                        })
                    }
                    AgentEvent::Tool { name } => json!({
                        "t": "event",
                        "kind": "tool",
                        "name": name,
                    }),
                    AgentEvent::Dialog(d) => json!({
                        "t": "event",
                        "kind": "dialog",
                        "dialog": dialog_json(&d),
                    }),
                    AgentEvent::Reply(text) => json!({
                        "t": "event",
                        "kind": "reply",
                        "text": text,
                    }),
                };
                if let Err(e) = sink.send(Message::Text(frame.to_string().into())).await {
                    break Err(anyhow!("voice daemon closed: {e}"));
                }
            }
            audio = audio_rx.recv() => {
                let Some(pcm16) = audio else {
                    let _ = sink.send(Message::Text(json!({"t": "stop"}).to_string().into())).await;
                    break Ok(());
                };
                if pcm16.len() > MAX_AUDIO_B64_LEN {
                    continue;
                }
                let frame = json!({"t": "audio", "pcm16": pcm16}).to_string();
                if let Err(e) = sink.send(Message::Text(frame.into())).await {
                    break Err(anyhow!("voice daemon closed: {e}"));
                }
            }
            inbound = stream.next() => {
                let Some(msg) = inbound else {
                    break Err(anyhow!("voice daemon disconnected"));
                };
                match msg {
                    Ok(Message::Text(txt)) => {
                        let Ok(parsed) = serde_json::from_str::<DaemonMsg>(txt.as_str()) else {
                            continue;
                        };
                        match parsed {
                            DaemonMsg::Ready { voice, sample_rate_in, sample_rate_out } => {
                                let _ = send_guarded(&out, &*is_open, json!({
                                    "t": "voice.ready",
                                    "pane": pane,
                                    "sid": sid,
                                    "voice": voice,
                                    "sample_rate_in": sample_rate_in,
                                    "sample_rate_out": sample_rate_out,
                                }).to_string()).await;
                            }
                            DaemonMsg::Audio { sample_rate, pcm16 } => {
                                // Non-blocking lossy audio delivery: never let a slow browser
                                // outbox stall mic forwarding, barge-in, or control frames.
                                if is_open() {
                                    let _ = out.try_send(json!({
                                        "t": "voice.audio",
                                        "pane": pane,
                                        "sid": sid,
                                        "sample_rate": sample_rate,
                                        "pcm16": pcm16,
                                    }).to_string());
                                }
                            }
                            DaemonMsg::AudioEnd => {
                                let _ = send_guarded(&out, &*is_open, json!({"t": "voice.audio_end", "pane": pane, "sid": sid}).to_string()).await;
                            }
                            DaemonMsg::InterruptAudio => {
                                let _ = send_guarded(&out, &*is_open, json!({"t": "voice.interrupt_audio", "pane": pane, "sid": sid}).to_string()).await;
                            }
                            DaemonMsg::Status { phase, heard, spoken } => {
                                let _ = send_guarded(&out, &*is_open, json!({
                                    "t": "voice.status",
                                    "pane": pane,
                                    "sid": sid,
                                    "phase": phase,
                                    "heard": heard,
                                    "spoken": spoken,
                                }).to_string()).await;
                            }
                            DaemonMsg::Action { op, text, option, options, sig } => {
                                if actions.len() >= MAX_CONCURRENT_ACTIONS {
                                    tracing::warn!(pane = %pane, op = %op, "dropping concierge action: too many in flight");
                                    continue;
                                }
                                let app_c = app.clone();
                                let pane_c = pane.to_string();
                                let out_c = out.clone();
                                let open_c = is_open.clone();
                                actions.spawn(async move {
                                    if let Err(e) = execute_concierge_action(&app_c, &pane_c, &op, &text, option, &options, &sig).await {
                                        tracing::warn!(pane = %pane_c, op = %op, "concierge action failed: {e:#}");
                                        let _ = send_guarded(&out_c, &*open_c, json!({"t": "error", "text": e.to_string()}).to_string()).await;
                                    }
                                });
                            }
                            DaemonMsg::Exit => {
                                let _ = send_guarded(&out, &*is_open, json!({"t": "voice.exit", "pane": pane, "sid": sid}).to_string()).await;
                                break Ok(());
                            }
                            DaemonMsg::Error { text } => {
                                break Err(anyhow!("{text}"));
                            }
                        }
                    }
                    Ok(Message::Ping(p)) => {
                        let _ = sink.send(Message::Pong(p)).await;
                    }
                    Ok(Message::Close(_)) => {
                        // Intentional exits already return on DaemonMsg::Exit above; any Close
                        // frame here is an unexpected daemon shutdown and must trigger fallback.
                        break Err(anyhow!("voice daemon closed connection"));
                    }
                    Ok(_) => {}
                    Err(e) => break Err(anyhow!("voice stream error: {e}")),
                }
            }
        }
    };

    actions.abort_all();
    res
}

fn dialog_sig_matches(expected_sig: &str, live_sig: &str) -> bool {
    !expected_sig.is_empty() && expected_sig == live_sig
}

/// Maximum checkbox toggles executed from one spoken multi-select utterance.
const MAX_MULTI_SELECT_OPTIONS: usize = 16;

fn collect_dialog_targets(option: Option<u32>, options: &[u32]) -> Vec<u32> {
    let mut out = Vec::new();
    let iter = if options.is_empty() {
        option.into_iter().collect::<Vec<_>>()
    } else {
        options.to_vec()
    };
    for n in iter {
        if !out.contains(&n) {
            out.push(n);
            if out.len() >= MAX_MULTI_SELECT_OPTIONS {
                break;
            }
        }
    }
    out
}

/// True when `next` is the exact same checkbox dialog as `orig` (same question, nav, step titles,
/// and ordered `(n, label, check, free)` options — permitting only `picked` and `sig` changes).
fn same_checkbox_dialog(orig: &Dialog, next: &Dialog) -> bool {
    orig.question == next.question
        && orig.nav == next.nav
        && orig.options.iter().any(|o| o.check)
        && orig.steps.len() == next.steps.len()
        && orig
            .steps
            .iter()
            .zip(&next.steps)
            .all(|(a, b)| a.title == b.title)
        && orig.options.len() == next.options.len()
        && orig.options.iter().zip(&next.options).all(|(a, b)| {
            a.n == b.n && a.label == b.label && a.check == b.check && a.free == b.free
        })
}

/// Executes one validated concierge action against `pane` via mobimux's normal capability-checked
/// actions, mirroring normal user prompt bookkeeping and exact dialog-signature binding.
async fn execute_concierge_action(
    app: &Arc<App>,
    pane: &str,
    op: &str,
    text: &str,
    option: Option<u32>,
    options: &[u32],
    expected_sig: &str,
) -> Result<()> {
    match op {
        "send_prompt" | "steer" => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Ok(());
            }
            let seq = app.voice_seq.fetch_add(1, Ordering::Relaxed) + 1;
            crate::usage::cancel(app, pane);
            crate::idle::note_user_prompt(app, pane);
            let _ = crate::actions::prompt(app, pane, "voice", seq, trimmed).await?;
            Ok(())
        }
        "interrupt" => crate::actions::interrupt(app, pane).await,
        "dialog_next" | "dialog_back" | "dialog_cancel" => {
            let Some(dialog) = app
                .session(pane)
                .and_then(|r| r.agent.and_then(|a| a.dialog))
            else {
                return Ok(());
            };
            if !dialog_sig_matches(expected_sig, &dialog.sig) {
                return Ok(());
            }
            let input = match op {
                "dialog_next" if dialog.nav => DialogInput::Next,
                "dialog_back" if dialog.nav => DialogInput::Back,
                "dialog_cancel" => DialogInput::Cancel,
                _ => return Ok(()),
            };
            crate::actions::answer(app, pane, input, &dialog.sig).await
        }
        "answer_dialog" => {
            let targets = collect_dialog_targets(option, options);
            if targets.is_empty() {
                return Ok(());
            }
            let Some(dialog) = app
                .session(pane)
                .and_then(|r| r.agent.and_then(|a| a.dialog))
            else {
                return Ok(());
            };
            // Bind answer strictly to the exact dialog the user answered so a replaced permission
            // prompt can never be answered by a stale utterance.
            if !dialog_sig_matches(expected_sig, &dialog.sig) {
                return Ok(());
            }
            let trimmed = text.trim();
            let has_checks = dialog.options.iter().any(|o| o.check);
            if !has_checks {
                let opt = targets[0];
                let Some(info) = dialog.options.iter().find(|o| o.n == opt) else {
                    return Ok(());
                };
                let input = if info.free {
                    if trimmed.is_empty() {
                        return Ok(());
                    }
                    DialogInput::Text(opt, trimmed)
                } else {
                    DialogInput::Pick(opt)
                };
                // Single-choice picks already advance or submit inside the agent's TUI; never send
                // an extra DialogInput::Next that would skip the following form question.
                return crate::actions::answer(app, pane, input, &dialog.sig).await;
            }

            // Multi-select checkboxes: toggle each requested option sequentially, re-verifying
            // that the exact same checkbox dialog (question, steps, and option labels/flags)
            // remains on screen as its signature updates.
            let orig_dialog = dialog.clone();
            let mut cur_dialog = dialog;
            for (i, &opt) in targets.iter().enumerate() {
                if i > 0 {
                    let prev_sig = cur_dialog.sig.clone();
                    let mut updated = None;
                    for _ in 0..24 {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        let Some(d) = app
                            .session(pane)
                            .and_then(|r| r.agent.and_then(|a| a.dialog))
                        else {
                            bail!("dialog closed before all selected options were toggled");
                        };
                        if !same_checkbox_dialog(&orig_dialog, &d) {
                            bail!("dialog changed before all selected options were toggled");
                        }
                        if d.sig != prev_sig {
                            updated = Some(d);
                            break;
                        }
                    }
                    let Some(next) = updated else {
                        bail!(
                            "timed out waiting for dialog update before toggling remaining options"
                        );
                    };
                    cur_dialog = next;
                }
                let Some(info) = cur_dialog.options.iter().find(|o| o.n == opt) else {
                    continue;
                };
                let input = if info.free {
                    if trimmed.is_empty() {
                        continue;
                    }
                    DialogInput::Text(opt, trimmed)
                } else {
                    DialogInput::Pick(opt)
                };
                crate::actions::answer(app, pane, input, &cur_dialog.sig).await?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn loopback_url_validation_rejects_remote_hosts() {
        assert!(parse_loopback_url("http://127.0.0.1:7878").is_ok());
        assert!(parse_loopback_url("http://localhost:7878").is_ok());
        assert!(parse_loopback_url("http://[::1]:7878").is_ok());
        assert!(parse_loopback_url("http://192.168.1.5:7878").is_err());
        assert!(parse_loopback_url("http://0.0.0.0:7878").is_err());
        assert!(parse_loopback_url("https://127.0.0.1:7878").is_err());
        assert!(parse_loopback_url("http://user:pass@127.0.0.1:7878").is_err());
        assert!(parse_loopback_url("http://127.0.0.1:7878?x=1").is_err());
    }

    #[test]
    fn dialog_answer_requires_matching_nonempty_signature() {
        assert!(dialog_sig_matches("sig-a", "sig-a"));
        assert!(!dialog_sig_matches("", "sig-a"));
        assert!(!dialog_sig_matches("sig-a", "sig-b"));
    }

    #[test]
    fn dialog_json_preserves_structured_option_metadata_and_targets_dedupe() {
        use crate::screen::{DialogOption, DialogStep};

        let d = Dialog {
            question: "Which sizes?".into(),
            options: vec![
                DialogOption {
                    n: 1,
                    label: "Small".into(),
                    description: "Compact".into(),
                    picked: true,
                    check: true,
                    free: false,
                },
                DialogOption {
                    n: 2,
                    label: "Type something".into(),
                    description: String::new(),
                    picked: false,
                    check: true,
                    free: true,
                },
            ],
            sig: "sig-1".into(),
            steps: vec![DialogStep {
                title: "Size".into(),
                done: false,
            }],
            nav: true,
        };
        let v = dialog_json(&d);
        assert_eq!(v["sig"], "sig-1");
        assert_eq!(v["nav"], true);
        assert_eq!(v["options"][0]["n"], 1);
        assert_eq!(v["options"][0]["label"], "Small");
        assert_eq!(v["options"][0]["description"], "Compact");
        assert_eq!(v["options"][0]["picked"], true);
        assert_eq!(v["options"][0]["check"], true);
        assert_eq!(v["options"][0]["free"], false);
        assert_eq!(v["options"][1]["n"], 2);
        assert_eq!(v["options"][1]["free"], true);

        assert_eq!(collect_dialog_targets(Some(2), &[]), vec![2]);
        assert_eq!(
            collect_dialog_targets(Some(2), &[3, 1, 3, 2]),
            vec![3, 1, 2]
        );
        assert_eq!(collect_dialog_targets(None, &[]), Vec::<u32>::new());

        // Toggling `picked` keeps checkbox dialog identity intact, while changing an option label
        // or step title aborts remaining multi-select toggles.
        let mut toggled = d.clone();
        toggled.sig = "sig-2".into();
        toggled.options[0].picked = false;
        assert!(same_checkbox_dialog(&d, &toggled));

        let mut substituted = toggled.clone();
        substituted.options[0].label = "Delete everything".into();
        assert!(!same_checkbox_dialog(&d, &substituted));

        let mut restepped = toggled;
        restepped.steps[0].title = "Confirm".into();
        assert!(!same_checkbox_dialog(&d, &restepped));
    }

    #[tokio::test]
    async fn health_and_speak_test_send_bearer_token_and_block_redirects() {
        use axum::Router;
        use axum::http::{HeaderMap, StatusCode};
        use axum::response::Redirect;
        use axum::routing::{get, post};

        // Target listener that must NEVER receive a redirected request.
        let target_hits = Arc::new(AtomicUsize::new(0));
        let hits_c = target_hits.clone();
        let target_app = Router::new().route(
            "/secret",
            get(move || {
                hits_c.fetch_add(1, Ordering::Relaxed);
                async { "leaked" }
            }),
        );
        let target_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_addr = target_listener.local_addr().unwrap();
        let target_srv = tokio::spawn(async move {
            let _ = axum::serve(target_listener, target_app).await;
        });

        let expected = "Bearer test-voice-token";
        let app = Router::new()
            .route(
                "/health",
                get(move |headers: HeaderMap| async move {
                    if headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()) != Some(expected) {
                        return (
                            StatusCode::UNAUTHORIZED,
                            axum::Json(json!({"error": "no auth"})),
                        );
                    }
                    (
                        StatusCode::OK,
                        axum::Json(json!({
                            "ok": true,
                            "ready": true,
                            "voices": ["serena", "ryan"],
                            "default_voice": "serena",
                            "sample_rate_in": 16000,
                            "sample_rate_out": 24000
                        })),
                    )
                }),
            )
            .route(
                "/speak_test",
                post(move |headers: HeaderMap| async move {
                    if headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()) != Some(expected) {
                        return (
                            StatusCode::UNAUTHORIZED,
                            axum::Json(json!({"error": "no auth"})),
                        );
                    }
                    (
                        StatusCode::OK,
                        axum::Json(json!({
                            "voice": "serena",
                            "sample_rate": 24000,
                            "pcm16": "AAAA"
                        })),
                    )
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client =
            VoiceClient::new(&format!("http://{addr}"), Some("test-voice-token".into())).unwrap();
        assert!(client.probe_once().await);
        let snap = client.tree_view();
        assert!(snap.ready);
        assert_eq!(snap.default_voice, "serena");
        assert_eq!(snap.voices, vec!["serena", "ryan"]);
        assert_eq!(client.resolve_voice("RYAN"), "ryan");
        assert_eq!(client.resolve_voice("vivian"), "serena");
        assert_eq!(client.resolve_voice(""), "serena");

        let audio = client.speak_test("serena").await.unwrap();
        assert_eq!(audio.voice, "serena");
        assert_eq!(audio.sample_rate, 24000);
        assert_eq!(audio.pcm16, "AAAA");

        // Now test a 302 redirector: VoiceClient must NOT follow the redirect.
        let redir_url = format!("http://{target_addr}/secret");
        let redir_app = Router::new().route(
            "/health",
            get(move || {
                let u = redir_url.clone();
                async move { Redirect::temporary(&u) }
            }),
        );
        let redir_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let redir_addr = redir_listener.local_addr().unwrap();
        let redir_srv = tokio::spawn(async move {
            let _ = axum::serve(redir_listener, redir_app).await;
        });

        let redir_client = VoiceClient::new(&format!("http://{redir_addr}"), None).unwrap();
        let _ = redir_client.probe_once().await;
        assert!(!redir_client.tree_view().ready);
        assert_eq!(target_hits.load(Ordering::Relaxed), 0);

        srv.abort();
        redir_srv.abort();
        target_srv.abort();
    }

    #[tokio::test]
    async fn stream_read_aligns_odd_http_chunks_and_emits_read_end() {
        use axum::Router;
        use axum::body::Body;
        use axum::http::{HeaderMap, StatusCode};
        use axum::routing::post;

        let app = Router::new().route(
            "/speak",
            post(|headers: HeaderMap| async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if auth != "Bearer read-tok" {
                    return (StatusCode::UNAUTHORIZED, HeaderMap::new(), Body::empty());
                }
                // Deliberately split 20,000 PCM bytes across odd-sized HTTP chunks (1111 + 18889)
                // to verify even int16 sample alignment across WebSocket frames.
                let mut a = vec![0x11u8; 1111];
                let b = vec![0x22u8; 18889];
                let stream = futures_util::stream::iter(vec![
                    Ok::<_, std::io::Error>(axum::body::Bytes::from(std::mem::take(&mut a))),
                    Ok::<_, std::io::Error>(axum::body::Bytes::from(b)),
                ]);
                let mut resp_headers = HeaderMap::new();
                resp_headers.insert("x-sample-rate", "24000".parse().unwrap());
                (StatusCode::OK, resp_headers, Body::from_stream(stream))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = VoiceClient::new(&format!("http://{addr}"), Some("read-tok".into())).unwrap();
        let (tx, mut rx) = mpsc::channel::<String>(32);
        client
            .stream_read(7, "serena", "Hello world.", &tx, || true)
            .await
            .unwrap();
        drop(tx);

        let mut decoded_bytes = Vec::new();
        let mut saw_end = false;
        while let Some(raw) = rx.recv().await {
            let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
            match v["t"].as_str() {
                Some("voice.read_audio") => {
                    assert_eq!(v["id"], 7);
                    assert_eq!(v["sample_rate"], 24000);
                    let chunk = B64.decode(v["pcm16"].as_str().unwrap()).unwrap();
                    assert_eq!(chunk.len() % 2, 0, "every frame must be int16-aligned");
                    decoded_bytes.extend_from_slice(&chunk);
                }
                Some("voice.read_end") => {
                    assert_eq!(v["id"], 7);
                    saw_end = true;
                }
                other => panic!("unexpected frame: {other:?}"),
            }
        }
        assert!(saw_end);
        assert_eq!(decoded_bytes.len(), 20_000);
        assert!(decoded_bytes[..1111].iter().all(|&x| x == 0x11));
        assert!(decoded_bytes[1111..].iter().all(|&x| x == 0x22));
        srv.abort();
    }

    #[tokio::test]
    async fn stream_read_drops_pending_frame_when_locked_during_backpressure() {
        use axum::Router;
        use axum::body::Body;
        use axum::http::{HeaderMap, StatusCode};
        use axum::routing::post;
        use std::sync::atomic::AtomicBool;

        let app = Router::new().route(
            "/speak",
            post(|| async move {
                let mut h = HeaderMap::new();
                h.insert("x-sample-rate", "24000".parse().unwrap());
                (StatusCode::OK, h, Body::from(vec![0x33u8; 32_768]))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = VoiceClient::new(&format!("http://{addr}"), None).unwrap();
        // Fill a 1-slot outbox completely so stream_read blocks on reserve().
        let (tx, mut rx) = mpsc::channel::<String>(1);
        tx.send("prefill".to_string()).await.unwrap();
        let open = Arc::new(AtomicBool::new(true));
        let open_c = open.clone();
        let tx_c = tx.clone();
        let task = tokio::spawn(async move {
            client
                .stream_read(9, "serena", "Blocked send test.", &tx_c, || {
                    open_c.load(Ordering::SeqCst)
                })
                .await
        });
        tokio::time::sleep(Duration::from_millis(80)).await;
        // Simulate screen lock BEFORE draining the prefill slot.
        open.store(false, Ordering::SeqCst);
        assert_eq!(rx.recv().await.as_deref(), Some("prefill"));
        task.await.unwrap().unwrap();
        // Zero voice.read_audio / voice.read_end frames may leak after lock!
        assert!(rx.try_recv().is_err());
        srv.abort();
    }

    #[tokio::test]
    async fn health_tracks_local_and_hosted_kind_and_rate_limits_on_demand_probes() {
        use axum::Router;
        use axum::routing::get;
        use std::sync::atomic::AtomicUsize;

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_c = hits.clone();
        let app = Router::new().route(
            "/health",
            get(move || {
                let hits = hits_c.clone();
                async move {
                    let n = hits.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        axum::Json(json!({
                            "ready": true,
                            "voices": ["eponine"],
                            "default_voice": "eponine",
                            "sample_rate_in": 16000,
                            "sample_rate_out": 24000
                        }))
                    } else {
                        axum::Json(json!({
                            "kind": "hosted",
                            "ready": true,
                            "voices": ["nova"],
                            "default_voice": "nova",
                            "sample_rate_in": 16000,
                            "sample_rate_out": 24000
                        }))
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = VoiceClient::new(&format!("http://{addr}"), None).unwrap();
        assert_eq!(client.tree_view().kind, VoiceKind::Local);
        assert!(!client.tree_view().ready);

        // First on-demand probe hits /health and defaults omitted kind to Local.
        assert!(client.probe_fresh().await);
        let tv = client.tree_view();
        assert_eq!(tv.kind, VoiceKind::Local);
        assert!(tv.ready);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Immediate second on-demand probe is coalesced/rate-limited without another HTTP call.
        assert!(!client.probe_fresh().await);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Direct probe picks up explicit hosted kind when reported.
        assert!(client.probe_once().await);
        let tv = client.tree_view();
        assert_eq!(tv.kind, VoiceKind::Hosted);
        assert!(tv.ready);
        assert_eq!(tv.default_voice, "nova");

        // When the hosted service becomes unreachable, offline status preserves Hosted kind.
        srv.abort();
        let _ = srv.await;
        assert!(client.probe_once().await);
        let tv = client.tree_view();
        assert_eq!(tv.kind, VoiceKind::Hosted);
        assert!(!tv.ready);
    }

    #[tokio::test]
    async fn cancelled_probe_fresh_still_enforces_rate_limit() {
        use axum::Router;
        use axum::routing::get;
        use std::sync::atomic::AtomicUsize;

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_c = hits.clone();
        let app = Router::new().route(
            "/health",
            get(move || {
                let hits = hits_c.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    axum::Json(json!({
                        "ready": true,
                        "voices": ["eponine"],
                        "default_voice": "eponine"
                    }))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = Arc::new(VoiceClient::new(&format!("http://{addr}"), None).unwrap());
        let c = client.clone();
        let task = tokio::spawn(async move { c.probe_fresh().await });
        tokio::time::sleep(Duration::from_millis(40)).await;
        task.abort();
        let _ = task.await;
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Immediately probing again after cancellation must stay rate-limited.
        assert!(!client.probe_fresh().await);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        srv.abort();
    }
}
