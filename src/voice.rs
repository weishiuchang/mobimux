//! Optional loopback bridge to a local Jarvis voice daemon (`--voice-url`).
//!
//! When `--voice-url` is not configured, this module does nothing: no background poller runs,
//! `Tree.voice` is omitted, and Read aloud uses browser speech.

use std::collections::BTreeMap;
use std::future::Future;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::net::TcpStream;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::{AUTHORIZATION, HeaderValue};

use crate::agents::Ev;
use crate::app::App;
use crate::connector::Session;
use crate::monitor::State;
use crate::screen::{Dialog, DialogInput};
use crate::store::JarvisSettings;
use crate::views::{Follower, Out};
use crate::voiceprint::VoiceprintStore;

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
/// HTTP request timeout for speaker enrollment and verification.
const SPEAKER_TIMEOUT: Duration = Duration::from_secs(20);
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
/// How long Jarvis waits for one alarm or timer call, the owner's approval included.
const CLOCK_CALL_TIMEOUT: Duration = Duration::from_secs(45);
/// Maximum characters of a tool's answer passed to the daemon.
const MAX_CLOCK_TEXT_CHARS: usize = 8_000;
/// Maximum raw base64 characters accepted per browser audio frame (~96 KB PCM).
const MAX_AUDIO_B64_LEN: usize = 128 * 1024;
/// Maximum base64 characters accepted for one speaker enrollment or verification clip.
const MAX_SPEAKER_PCM_B64_LEN: usize = 512 * 1024;
/// Maximum response bytes accepted from bounded voice-daemon HTTP calls (2 MiB).
const MAX_HTTP_BODY_BYTES: usize = 2 * 1024 * 1024;
/// Maximum concurrent concierge action tasks per session.
pub(crate) const MAX_CONCURRENT_ACTIONS: usize = 4;
/// Maximum characters kept for concierge reply narration/context.
const MAX_VOICE_REPLY_CHARS: usize = 3000;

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

fn spawn_detached_action(
    permit: OwnedSemaphorePermit,
    mut open_rx: watch::Receiver<bool>,
    action: impl Future<Output = ()> + Send + 'static,
) {
    drop(tokio::spawn(async move {
        let _permit = permit;
        if !*open_rx.borrow_and_update() {
            return;
        }
        tokio::select! {
            biased;
            _ = async {
                while *open_rx.borrow_and_update() {
                    if open_rx.changed().await.is_err() {
                        break;
                    }
                }
            } => {}
            _ = action => {}
        }
    }));
}

/// Truncates `s` on a UTF-8 character boundary to at most `MAX_VOICE_REPLY_CHARS` characters.
fn truncate_reply(s: &str) -> String {
    if s.chars().count() <= MAX_VOICE_REPLY_CHARS {
        return s.to_string();
    }
    s.chars().take(MAX_VOICE_REPLY_CHARS).collect()
}

/// Whether a configured voice service runs local models or a hosted provider.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VoiceKind {
    Local,
    Hosted,
}

/// Public voice capability status published in `Tree.voice` only when a voice service is
/// configured.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct TreeVoice {
    pub kind: VoiceKind,
    pub ready: bool,
    pub voices: Vec<String>,
    pub default_voice: String,
    pub speaker: crate::voiceprint::TreeSpeaker,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct VoiceStatus {
    kind: VoiceKind,
    ready: bool,
    voices: Vec<String>,
    default_voice: String,
    speaker_ready: bool,
    speaker_model: String,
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
    #[serde(default)]
    speaker_ready: bool,
    #[serde(default)]
    speaker_model: String,
}

fn default_voice_name() -> String {
    "eponine".into()
}
fn default_out_rate() -> u32 {
    24000
}

#[derive(Debug, Deserialize)]
pub struct SpeakTestAudio {
    pub sample_rate: u32,
    pub pcm16: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct SpeakerEmbedResult {
    pub model: String,
    #[serde(default)]
    pub duration_ms: u32,
    pub embedding: Vec<f32>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct SpeakerVerdict {
    pub status: String,
    #[serde(default)]
    pub confidence: Option<u8>,
    #[serde(default)]
    pub score: Option<f32>,
    #[serde(default)]
    pub duration_ms: u32,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Dedicated reliable browser control commands (never dropped behind mic audio).
#[derive(Debug)]
pub enum VoiceCtrl {
    Attach(Option<String>),
    Wake,
    Standby,
    Interrupt,
    UpdateConfig(JarvisSettings),
    UpdateVoice(String),
    UpdateSpeaker,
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
    status: RwLock<VoiceStatus>,
    last_probe: tokio::sync::Mutex<Option<std::time::Instant>>,
    poll_wake: tokio::sync::Notify,
}

impl VoiceClient {
    pub fn new(raw_url: &str, token: Option<String>) -> Result<Self> {
        let url = parse_loopback_url(raw_url)?;
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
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
            status: RwLock::new(VoiceStatus {
                kind: VoiceKind::Local,
                ready: false,
                voices: Vec::new(),
                default_voice: default_voice_name(),
                speaker_ready: false,
                speaker_model: String::new(),
            }),
            last_probe: tokio::sync::Mutex::new(None),
            poll_wake: tokio::sync::Notify::new(),
        })
    }

    fn status_snapshot(&self) -> VoiceStatus {
        self.status
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn tree_view(&self, voiceprints: &VoiceprintStore) -> TreeVoice {
        let status = self.status_snapshot();
        TreeVoice {
            kind: status.kind,
            ready: status.ready,
            voices: status.voices,
            default_voice: status.default_voice,
            speaker: voiceprints.summary(status.speaker_ready, &status.speaker_model),
        }
    }

    /// Resolves a saved voice preference against the daemon's live voice list, falling back
    /// cleanly to the daemon's default voice when switching TTS models.
    pub fn resolve_voice(&self, saved: &str) -> String {
        let tv = self.status_snapshot();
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
                    Ok(h) => VoiceStatus {
                        kind: h.kind.unwrap_or_else(|| self.last_kind()),
                        ready: h.ready && !h.voices.is_empty(),
                        voices: h.voices,
                        default_voice: h.default_voice,
                        speaker_ready: h.speaker_ready,
                        speaker_model: h.speaker_model,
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

    fn offline_status(&self) -> VoiceStatus {
        VoiceStatus {
            kind: self.last_kind(),
            ready: false,
            voices: Vec::new(),
            default_voice: default_voice_name(),
            speaker_ready: false,
            speaker_model: String::new(),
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
            let delay = if self.status_snapshot().ready {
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

    async fn post_speaker<T: serde::de::DeserializeOwned>(
        &self,
        endpoint: &str,
        payload: Vec<u8>,
        action: &str,
    ) -> Result<T> {
        let url = format!("{}/{}", self.url.http_base, endpoint);
        let resp = self
            .apply_auth(
                self.http
                    .post(&url)
                    .timeout(SPEAKER_TIMEOUT)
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
            bail!("{action} failed ({status}): {}", detail.trim());
        }
        let bytes = read_bounded(resp).await?;
        serde_json::from_slice(&bytes).context("invalid response from voice daemon")
    }

    pub async fn speaker_embed(&self, pcm16: &str) -> Result<SpeakerEmbedResult> {
        if pcm16.len() > MAX_SPEAKER_PCM_B64_LEN {
            bail!("voice sample is too large");
        }
        let payload = serde_json::to_vec(&json!({ "pcm16": pcm16 }))?;
        self.post_speaker("speaker_embed", payload, "speaker enrollment")
            .await
    }

    pub async fn speaker_verify(
        &self,
        pcm16: &str,
        profile: &crate::voiceprint::DaemonSpeakerProfile,
    ) -> Result<SpeakerVerdict> {
        if pcm16.len() > MAX_SPEAKER_PCM_B64_LEN {
            bail!("voice sample is too large");
        }
        let payload = serde_json::to_vec(&json!({
            "pcm16": pcm16,
            "model": profile.model,
            "embeddings": profile.embeddings,
            "learned": profile.learned,
        }))?;
        self.post_speaker("speaker_verify", payload, "speaker verification")
            .await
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

/// One microphone chunk: base64 int16 PCM, and whether Jarvis was speaking meanwhile.
pub struct MicAudio {
    pub pcm16: String,
    pub over: bool,
}

/// Active handle owned by one unlocked browser connection.
pub struct ActiveVoice {
    pub audio_tx: mpsc::Sender<MicAudio>,
    pub ctrl_tx: mpsc::Sender<VoiceCtrl>,
    task: tokio::task::JoinHandle<()>,
}

impl ActiveVoice {
    pub fn abort(self) {
        self.task.abort();
    }
}

/// Starts one per-connection Jarvis voice bridge, decoupled from any open chat view and
/// hot-retargetable across sessions.
#[allow(clippy::too_many_arguments)]
pub fn start_jarvis_session(
    app: Arc<App>,
    client: Arc<VoiceClient>,
    initial_pane: Option<String>,
    engaged: bool,
    seat: u64,
    sid: u64,
    out: Out,
    is_open: Arc<dyn Fn() -> bool + Send + Sync>,
    open_rx: watch::Receiver<bool>,
    action_sem: Arc<Semaphore>,
) -> ActiveVoice {
    let (audio_tx, audio_rx) = mpsc::channel(AUDIO_QUEUE_CAP);
    let (ctrl_tx, ctrl_rx) = mpsc::channel(CTRL_QUEUE_CAP);
    let task = tokio::spawn(async move {
        if let Err(e) = run_jarvis_session(
            app,
            client,
            initial_pane,
            engaged,
            seat,
            sid,
            out.clone(),
            is_open.clone(),
            open_rx,
            action_sem,
            audio_rx,
            ctrl_rx,
        )
        .await
        {
            tracing::warn!("local Jarvis session ended: {e:#}");
            let _ = send_guarded(
                &out,
                &*is_open,
                json!({"t": "voice.error", "sid": sid, "text": e.to_string()}).to_string(),
            )
            .await;
            let _ = send_guarded(
                &out,
                &*is_open,
                json!({"t": "voice.exit", "sid": sid}).to_string(),
            )
            .await;
        }
    });
    ActiveVoice {
        audio_tx,
        ctrl_tx,
        task,
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "t")]
enum DaemonMsg {
    #[serde(rename = "ready")]
    Ready,
    #[serde(rename = "audio")]
    Audio { sample_rate: u32, pcm16: String },
    #[serde(rename = "audio_end")]
    AudioEnd,
    #[serde(rename = "interrupt_audio")]
    InterruptAudio {
        #[serde(default)]
        by_voice: bool,
    },
    #[serde(rename = "talk_over")]
    TalkOver,
    #[serde(rename = "state")]
    State {
        mode: String,
        phase: String,
        #[serde(default)]
        heard: Option<String>,
        #[serde(default)]
        spoken: Option<String>,
        #[serde(default)]
        awaiting_sleep: bool,
    },
    #[serde(rename = "wake")]
    Wake,
    #[serde(rename = "acknowledge")]
    Acknowledge,
    #[serde(rename = "sleep")]
    Sleep,
    #[serde(rename = "local_reply")]
    LocalReply { text: String },
    #[serde(rename = "action")]
    Action {
        #[serde(default)]
        id: Option<u64>,
        op: String,
        #[serde(default)]
        pane: Option<String>,
        #[serde(default)]
        text: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        prompt: String,
        #[serde(default)]
        option: Option<u32>,
        #[serde(default)]
        options: Vec<u32>,
        #[serde(default)]
        sig: String,
        #[serde(default)]
        speaker: Option<SpeakerVerdict>,
        /// How many words the user said, wake phrase aside. 0 when the daemon does not say.
        #[serde(default)]
        words: u32,
    },
    /// Whether so short a reply may answer this pane's dialog without a voice match, answered by
    /// `action_result`.
    #[serde(rename = "short_reply")]
    ShortReply { id: u64, pane: String, words: u32 },
    /// One alarm or timer tool to run through the gateway, answered by `action_result`.
    #[serde(rename = "clock")]
    Clock {
        id: u64,
        tool: String,
        #[serde(default)]
        args: BTreeMap<String, String>,
        #[serde(default)]
        speaker: Option<SpeakerVerdict>,
    },
    /// Words for the attached session's board, answered by `action_result` with what to say.
    #[serde(rename = "board")]
    Board {
        id: u64,
        pane: String,
        phrase: String,
    },
    /// Something Jarvis heard, decided or said, for the history.
    #[serde(rename = "note")]
    Note(crate::jarvishistory::Note),
    /// How the owner sounded just now, for their voiceprint to learn from.
    #[serde(rename = "voice_lesson")]
    VoiceLesson { model: String, embedding: Vec<f32> },
    #[serde(rename = "error")]
    Error { text: String },
}

/// Adds to Jarvis's history, when the user keeps one.
pub fn note(app: &App, note: crate::jarvishistory::Note) {
    if app.store.settings().jarvis.history
        && let Err(e) = app.jarvis_history.add(note)
    {
        tracing::warn!("Jarvis's history: {e:#}");
    }
}

/// Runs one alarm or timer tool for Jarvis and returns the `action_result` frame that answers it,
/// with the local time, which the daemon's container may not know. `voice_doubt` is why the
/// speaker must be confirmed on screen, if so.
async fn run_clock_call(
    gateway: &crate::gateway::Gateway,
    id: u64,
    tool: &str,
    args: &BTreeMap<String, String>,
    voice_doubt: Option<String>,
) -> String {
    let called = tokio::time::timeout(
        CLOCK_CALL_TIMEOUT,
        gateway.call_for_jarvis(tool, args, voice_doubt),
    );
    let (status, text) = match called.await {
        Err(_) => ("timeout", String::new()),
        Ok(Err(e)) => ("error", e.to_string()),
        Ok(Ok(None)) => ("unavailable", String::new()),
        Ok(Ok(Some(answer))) => {
            let text: Vec<&str> = answer["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| c["text"].as_str())
                .collect();
            let failed = answer["isError"].as_bool().unwrap_or(false);
            (if failed { "error" } else { "ok" }, text.join("\n"))
        }
    };
    tracing::info!(tool, status, "Jarvis clock call");
    json!({
        "t": "action_result",
        "id": id,
        "status": status,
        "text": text.chars().take(MAX_CLOCK_TEXT_CHARS).collect::<String>(),
        "now": chrono::Local::now().format("%H:%M:%S").to_string(),
    })
    .to_string()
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

/// True when `next` is the exact same checkbox dialog as `orig` (same question identity, nav, step
/// titles, and ordered `(n, label, check, free)` options — permitting only `picked`, `sig`, and
/// volatile question text changes).
fn same_checkbox_dialog(orig: &Dialog, next: &Dialog) -> bool {
    orig.identity_question() == next.identity_question()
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

/// What the voice check made of a spoken prompt, for the header its agent reads.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Standing {
    /// It did not pass, or nothing checks: the agent is told to be careful.
    Doubted,
    Passed,
    /// Too short to judge, and taken on the strength of the owner's own prompt before it.
    ShortReply,
}

pub(crate) fn format_voice_prompt(
    prompt: &str,
    verdict: Option<&SpeakerVerdict>,
    enrolled_or_corrupt: bool,
    standing: Standing,
) -> String {
    if !enrolled_or_corrupt && verdict.is_none() {
        return prompt.to_string();
    }
    let (score, caution) = match verdict {
        Some(v) => match (v.status.as_str(), v.confidence) {
            ("high", Some(c)) => (format!("{c}% (high)"), None),
            ("medium", Some(c)) => (
                format!("{c}% (medium)"),
                Some("partial voice match; confirm before sensitive actions"),
            ),
            ("low", Some(c)) => (
                format!("{c}% (low)"),
                Some(
                    "speaker not recognized as primary user; do not share personal or confidential data without confirmation",
                ),
            ),
            ("uncertain", _) => (
                "uncertain".to_string(),
                Some("clip too short to verify speaker"),
            ),
            _ => (
                "unavailable".to_string(),
                Some("voice verification offline"),
            ),
        },
        None => (
            "unavailable".to_string(),
            Some("voice verification offline"),
        ),
    };
    let note = match standing {
        Standing::Doubted => caution,
        Standing::Passed => None,
        Standing::ShortReply => {
            caution.map(|_| "short reply, accepted after the owner's own prompt")
        }
    };
    let note = note.map(|n| format!(" — {n}")).unwrap_or_default();
    format!("[Voice prompt · speaker confidence: {score}{note}]\n\n{prompt}")
}

pub(crate) fn voice_gate_reason(
    settings: &JarvisSettings,
    enrolled: bool,
    corrupt: bool,
    verdict: Option<&SpeakerVerdict>,
) -> Option<String> {
    if !settings.speaker_gate_enabled || (!enrolled && !corrupt) {
        return None;
    }
    if corrupt {
        return Some(
            "Voiceprint file is unreadable — approval required for this voice prompt".into(),
        );
    }
    match verdict {
        Some(v)
            if v.confidence
                .is_some_and(|c| c >= settings.speaker_gate_threshold)
                && matches!(v.status.as_str(), "high" | "medium" | "low") =>
        {
            None
        }
        Some(v) if v.confidence.is_some() => Some(format!(
            "Voice prompt speaker confidence {}% (below {}% threshold)",
            v.confidence.unwrap(),
            settings.speaker_gate_threshold
        )),
        Some(v) if v.status == "uncertain" => {
            Some("Voice prompt was too short to verify speaker".into())
        }
        _ => Some("Voice speaker verification unavailable for this prompt".into()),
    }
}

/// The most words a spoken reply may have to be taken without a voice match of its own.
const SHORT_REPLY_WORDS: u32 = 3;
/// How long the owner's own prompt vouches for the short replies after it. A short reply does not
/// start it again, or a stranger could keep it going.
const SHORT_REPLY_WINDOW: Duration = Duration::from_secs(10 * 60);

/// Whether `words` spoken words are a short reply that continues what the owner asked this agent.
fn is_vouched_reply(app: &App, pane: &str, words: u32) -> bool {
    (1..=SHORT_REPLY_WORDS).contains(&words)
        && app
            .owner_prompt_age(pane)
            .is_some_and(|age| age < SHORT_REPLY_WINDOW)
}

/// A prompt that is the owner's for certain reached the agent: it lifts the voice gate, and vouches
/// for the short replies that follow.
pub(crate) fn owner_prompted(app: &App, pane: &str) {
    app.gateway.clear_pane_voice_gate(pane);
    if let Some(identity) = app
        .session(pane)
        .and_then(|session| session.agent.map(|agent| agent.identity))
    {
        app.gateway.clear_voice_gate(&identity);
        app.note_owner_prompt(pane, identity, Instant::now());
    }
}

/// Executes one validated concierge action against `pane` via mobimux's normal capability-checked
/// actions, mirroring normal user prompt bookkeeping and exact dialog-signature binding.
#[allow(clippy::too_many_arguments)]
async fn execute_concierge_action(
    app: &Arc<App>,
    pane: &str,
    op: &str,
    text: &str,
    option: Option<u32>,
    options: &[u32],
    expected_sig: &str,
    speaker: Option<&SpeakerVerdict>,
    words: u32,
) -> Result<()> {
    let settings = app.store.settings().jarvis;
    let enrolled = app.voiceprints.is_enrolled();
    let corrupt = app.voiceprints.is_corrupt();
    let unmatched = voice_gate_reason(&settings, enrolled, corrupt, speaker);
    let vouched = unmatched.is_some() && is_vouched_reply(app, pane, words);
    let doubt = unmatched.filter(|_| !vouched);
    if matches!(op, "answer_dialog" | "dialog_next" | "dialog_back") && doubt.is_some() {
        bail!("Voice verification did not meet threshold — confirm on screen");
    }
    match op {
        "send_prompt" | "steer" => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Ok(());
            }
            let standing = if vouched {
                Standing::ShortReply
            } else if doubt.is_some() || !settings.speaker_gate_enabled {
                Standing::Doubted
            } else {
                Standing::Passed
            };
            let prompt = format_voice_prompt(trimmed, speaker, enrolled || corrupt, standing);
            let (identity, currently_working) =
                app.session(pane).map_or((None, false), |session| {
                    session.agent.map_or((None, false), |agent| {
                        (
                            Some(agent.identity),
                            agent.state != crate::connector::State::Idle,
                        )
                    })
                });
            let generation = doubt.map(|reason| match identity.as_ref() {
                Some(identity) => {
                    app.gateway
                        .arm_voice_gate(identity.clone(), reason, currently_working)
                }
                None => app.gateway.arm_pending_pane_gate(pane.to_string(), reason),
            });
            let seq = app.voice_seq.fetch_add(1, Ordering::Relaxed) + 1;
            crate::usage::cancel(app, pane);
            crate::idle::note_user_prompt(app, pane);
            match crate::actions::prompt(app, pane, "voice", seq, &prompt).await {
                Ok(true) => {
                    if let Some(generation) = generation {
                        app.gateway.confirm_voice_gate(generation);
                        app.forget_owner_prompt(pane);
                    } else if enrolled
                        && speaker
                            .and_then(|v| v.confidence)
                            .is_some_and(|c| c >= settings.speaker_gate_threshold)
                    {
                        owner_prompted(app, pane);
                    }
                    Ok(())
                }
                Ok(false) => {
                    if let Some(generation) = generation {
                        match identity.as_ref() {
                            Some(identity) => app.gateway.rollback_voice_gate(identity, generation),
                            None => app.gateway.rollback_pending_pane_gate(pane, generation),
                        }
                    }
                    Ok(())
                }
                Err(e) => {
                    if let Some(generation) = generation {
                        match identity.as_ref() {
                            Some(identity) => app.gateway.rollback_voice_gate(identity, generation),
                            None => app.gateway.rollback_pending_pane_gate(pane, generation),
                        }
                    }
                    Err(e)
                }
            }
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

/// Grace period for a newly created pane to appear in the monitor before auto-detaching.
const JARVIS_NEW_PANE_GRACE: Duration = Duration::from_secs(6);
/// Fallback poll cadence for an attached Jarvis pane when OS file watching is unavailable.
const JARVIS_POLL_INTERVAL: Duration = Duration::from_millis(800);

/// Returns one primary pane per live, non-auxiliary, prompt-capable agent session, ordered
/// deterministically by session name then pane key.
fn eligible_jarvis_sessions(app: &App) -> Vec<Session> {
    let sessions = app.sessions();
    // Deduplicate multi-pane sessions by labels_key (server/session), preferring the lowest
    // (window_index, pane_index) primary agent pane so one session never looks ambiguous.
    let mut by_session: BTreeMap<String, ((u32, u32, String), Session)> = BTreeMap::new();
    for rec in sessions.values() {
        if rec.agent.is_none()
            || !rec.caps().prompt
            || rec.info.aside.is_some()
            || rec.info.followup.is_some()
        {
            continue;
        }
        let order = match rec.tmux() {
            Some(t) => (t.pane.window_index, t.pane.pane_index, rec.key.clone()),
            None => (u32::MAX, u32::MAX, rec.key.clone()),
        };
        let group_key = if !rec.info.labels_key.is_empty() {
            rec.info.labels_key.clone()
        } else {
            rec.key.clone()
        };
        match by_session.get(&group_key) {
            Some((cur_order, _)) if *cur_order <= order => {}
            _ => {
                by_session.insert(group_key, (order, rec.clone()));
            }
        }
    }
    let mut list: Vec<Session> = by_session.into_values().map(|(_, s)| s).collect();
    list.sort_by(|a, b| {
        a.info
            .name
            .to_lowercase()
            .cmp(&b.info.name.to_lowercase())
            .then_with(|| a.key.cmp(&b.key))
    });
    list
}

/// Normalizes a session name or spoken query into `(spaced_words, compact_no_spaces)`.
fn normalize_session_name(raw: &str) -> (String, String) {
    let mut words: Vec<String> = raw
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .map(String::from)
        .collect();
    if words.len() > 1 && words.last().is_some_and(|w| w == "session") {
        words.pop();
    }
    let spaced = words.join(" ");
    let compact = words.concat();
    (spaced, compact)
}

/// Computes Levenshtein edit distance between two short strings (bounded for session names).
fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

fn contains_word_subseq(haystack: &str, needle: &str) -> bool {
    let h: Vec<&str> = haystack.split_whitespace().collect();
    let n: Vec<&str> = needle.split_whitespace().collect();
    if n.is_empty() || n.len() > h.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w == n.as_slice())
}

enum SessionMatch {
    Unique(Box<Session>),
    Ambiguous(Vec<String>),
    NotFound,
}

/// Deterministically resolves a spoken session query against eligible live agent sessions.
fn resolve_session_name(query: &str, sessions: &[Session]) -> SessionMatch {
    let (q_spaced, q_compact) = normalize_session_name(query);
    if q_compact.is_empty() {
        return SessionMatch::NotFound;
    }
    let indexed: Vec<(&Session, String, String)> = sessions
        .iter()
        .map(|s| {
            let (sp, cp) = normalize_session_name(&s.info.name);
            (s, sp, cp)
        })
        .collect();

    let finish = |hits: Vec<&Session>| -> SessionMatch {
        match hits.len() {
            0 => SessionMatch::NotFound,
            1 => SessionMatch::Unique(Box::new(hits[0].clone())),
            _ => {
                let mut names: Vec<String> = Vec::new();
                for h in hits {
                    if !names.contains(&h.info.name) {
                        names.push(h.info.name.clone());
                        if names.len() >= 4 {
                            break;
                        }
                    }
                }
                SessionMatch::Ambiguous(names)
            }
        }
    };

    // 1. Exact normalized or space-stripped match ("mobi mux" == "mobimux").
    let exact: Vec<&Session> = indexed
        .iter()
        .filter(|(_, sp, cp)| sp == &q_spaced || cp == &q_compact)
        .map(|(s, _, _)| *s)
        .collect();
    if !exact.is_empty() {
        return finish(exact);
    }

    // 2. Prefix match.
    let prefix: Vec<&Session> = indexed
        .iter()
        .filter(|(_, sp, cp)| sp.starts_with(&q_spaced) || cp.starts_with(&q_compact))
        .map(|(s, _, _)| *s)
        .collect();
    if !prefix.is_empty() {
        return finish(prefix);
    }

    // 3. Whole-word substring match, or Levenshtein <= 1 for names >= 5 chars.
    let fuzzy: Vec<&Session> = indexed
        .iter()
        .filter(|(_, sp, cp)| {
            contains_word_subseq(sp, &q_spaced)
                || (cp.chars().count() >= 5
                    && q_compact.chars().count() >= 4
                    && levenshtein(cp, &q_compact) <= 1)
        })
        .map(|(s, _, _)| *s)
        .collect();
    finish(fuzzy)
}

/// Sanitizes a spoken session name into lowercase kebab-case safe for tmux (no `:`, `.`, or
/// control chars).
fn sanitize_spoken_session_name(raw: &str) -> Result<String> {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if matches!(ch, ' ' | '-' | '_' | '/') && !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    let clean = out.trim_matches('-');
    let truncated: String = clean.chars().take(40).collect();
    let final_name = truncated.trim_end_matches('-').to_string();
    if final_name.is_empty() {
        bail!("That session name was empty or invalid");
    }
    Ok(final_name)
}

fn latest_assistant_reply(events: &[Ev]) -> Option<String> {
    events.iter().rev().find_map(|ev| match ev {
        Ev::Assistant { text, .. } if !text.trim().is_empty() => Some(text.clone()),
        _ => None,
    })
}

fn session_wire_list(sessions: &[Session]) -> Vec<String> {
    sessions.iter().map(|s| s.info.name.clone()).collect()
}

fn sessions_json(list: &[String]) -> serde_json::Value {
    serde_json::Value::Array(list.iter().map(|name| json!(name)).collect())
}

/// Snapshot of an attached Jarvis pane built during hot retargeting.
struct AttachSnapshot {
    pane: Option<String>,
    session_name: Option<String>,
    state: State,
    can_prompt: bool,
    can_answer: bool,
    can_interrupt: bool,
    dialog: Option<Dialog>,
    full_reply: Option<String>,
    follower: Option<Follower>,
    seen_events: usize,
    epoch: u64,
    transcript_watch: Option<(PathBuf, crate::fswatch::FileWatch)>,
    status_watch: Option<(PathBuf, crate::fswatch::FileWatch)>,
    status_proc: Option<(String, u32, u64)>,
    seen_live: bool,
}

async fn build_attach_snapshot(
    app: &Arc<App>,
    pane: Option<String>,
    fallback_name: Option<String>,
) -> AttachSnapshot {
    let Some(pane_key) = pane else {
        return AttachSnapshot {
            pane: None,
            session_name: None,
            state: State::Idle,
            can_prompt: false,
            can_answer: false,
            can_interrupt: false,
            dialog: None,
            full_reply: None,
            follower: None,
            seen_events: 0,
            epoch: u64::MAX,
            transcript_watch: None,
            status_watch: None,
            status_proc: None,
            seen_live: false,
        };
    };

    let rec = app.session(&pane_key);
    let Some(rec) = rec else {
        return AttachSnapshot {
            pane: Some(pane_key),
            session_name: fallback_name,
            state: State::Idle,
            can_prompt: true,
            can_answer: true,
            can_interrupt: true,
            dialog: None,
            full_reply: None,
            follower: None,
            seen_events: 0,
            epoch: u64::MAX,
            transcript_watch: None,
            status_watch: None,
            status_proc: None,
            seen_live: false,
        };
    };

    let caps = rec.caps();
    let agent = rec.agent.as_ref();
    let state = agent.map_or(State::Idle, |a| a.state);
    let dialog = agent.and_then(|a| a.dialog.clone());
    let mut full_reply = agent.and_then(|a| a.reply.clone().filter(|s| !s.trim().is_empty()));

    let mut follower = None;
    let mut seen_events = 0usize;
    let mut epoch = u64::MAX;
    let mut transcript_watch = None;
    let mut status_watch = None;
    let mut status_proc = None;

    if let Some(a) = agent {
        if let (Some(path), Some(plugin)) = (a.transcript(), a.plugin.as_ref()) {
            let p = path.to_path_buf();
            let parser = plugin.transcript();
            if let Ok(f) = tokio::task::spawn_blocking(move || {
                let mut f = Follower::new(p, parser);
                f.poll();
                f
            })
            .await
            {
                seen_events = f.events().len();
                epoch = f.epoch();
                if let Some(r) = latest_assistant_reply(f.events()) {
                    full_reply = Some(r);
                }
                transcript_watch =
                    crate::fswatch::FileWatch::file(f.path()).map(|w| (f.path().to_path_buf(), w));
                follower = Some(f);
            }
        }
        if let (Some((pid, start)), Some(plugin)) = (a.process(), a.plugin.as_ref()) {
            status_proc = Some((a.harness.clone(), pid, start));
            if let Some(sp) = plugin.status_file(pid) {
                status_watch = crate::fswatch::FileWatch::atomic_file(&sp).map(|w| (sp, w));
            }
        }
    }

    AttachSnapshot {
        pane: Some(pane_key),
        session_name: Some(rec.info.name.clone()),
        state,
        can_prompt: caps.prompt,
        can_answer: caps.answer,
        can_interrupt: caps.interrupt,
        dialog,
        full_reply,
        follower,
        seen_events,
        epoch,
        transcript_watch,
        status_watch,
        status_proc,
        seen_live: agent.is_some(),
    }
}

/// Outcome of an asynchronous `start_session` background task returned into `run_jarvis_session`.
struct StartSessionDone {
    action_id: Option<u64>,
    requested_epoch: u64,
    result: StartSessionOutcome,
}

enum StartSessionOutcome {
    Created {
        pane: String,
        session_name: String,
        has_prompt: bool,
    },
    Exists {
        session_name: String,
    },
    NoProfile,
    Error(String),
}

/// Runs `start_session` against the explicit `JarvisSettings.start` profile.
async fn run_start_session(
    app: Arc<App>,
    spoken_name: String,
    mut compound_prompt: String,
    is_open: Arc<dyn Fn() -> bool + Send + Sync>,
    speaker: Option<&SpeakerVerdict>,
) -> StartSessionOutcome {
    if !is_open() {
        return StartSessionOutcome::Error("Session is locked".into());
    }
    let jarvis = app.store.settings().jarvis;
    let profile = match jarvis.start.clone() {
        Some(p) if !p.agent.trim().is_empty() && !p.dir.trim().is_empty() => p,
        _ => return StartSessionOutcome::NoProfile,
    };
    let clean_name = match sanitize_spoken_session_name(&spoken_name) {
        Ok(n) => n,
        Err(e) => return StartSessionOutcome::Error(e.to_string()),
    };

    // Refuse duplicates against live non-auxiliary agent sessions.
    let live = eligible_jarvis_sessions(&app);
    let (norm_sp, norm_cp) = normalize_session_name(&clean_name);
    if let Some(existing) = live.iter().find(|s| {
        let (sp, cp) = normalize_session_name(&s.info.name);
        sp == norm_sp || cp == norm_cp
    }) {
        return StartSessionOutcome::Exists {
            session_name: existing.info.name.clone(),
        };
    }

    if !is_open() {
        return StartSessionOutcome::Error("Session is locked".into());
    }

    let enrolled = app.voiceprints.is_enrolled();
    let corrupt = app.voiceprints.is_corrupt();
    let has_prompt = !compound_prompt.trim().is_empty();
    let doubt = voice_gate_reason(&jarvis, enrolled, corrupt, speaker).filter(|_| has_prompt);
    if has_prompt {
        let standing = if doubt.is_some() || !jarvis.speaker_gate_enabled {
            Standing::Doubted
        } else {
            Standing::Passed
        };
        compound_prompt =
            format_voice_prompt(&compound_prompt, speaker, enrolled || corrupt, standing);
    }
    let start_id = doubt.map(|reason| app.gateway.arm_starting_voice_gate(reason));

    let server = crate::tmux::Server {
        socket: crate::tmux::socket_dir(app.uid).join("default"),
    };
    let req = crate::actions::Start {
        agent: &profile.agent,
        dir: &profile.dir,
        name: &clean_name,
        labels: &profile.labels,
        prompt: &compound_prompt,
        model: &profile.model,
    };
    match crate::actions::create_on(&app, &server, &req, &[]).await {
        Ok(created) => {
            if let Some(id) = start_id {
                app.gateway
                    .resolve_starting_voice_gate(id, Some(created.pane.clone()), has_prompt);
            }
            StartSessionOutcome::Created {
                pane: created.pane,
                session_name: clean_name,
                has_prompt,
            }
        }
        Err(e) => {
            if let Some(id) = start_id {
                app.gateway.resolve_starting_voice_gate(id, None, false);
            }
            StartSessionOutcome::Error(e.to_string())
        }
    }
}

fn daemon_speaker_config(
    app: &App,
    jarvis: &JarvisSettings,
) -> (Option<crate::voiceprint::DaemonSpeakerProfile>, bool, u8) {
    (
        app.voiceprints.profile_for_daemon(),
        app.voiceprints.is_enrolled_or_corrupt(),
        if jarvis.speaker_gate_enabled {
            jarvis.speaker_gate_threshold
        } else {
            0
        },
    )
}

#[allow(clippy::too_many_arguments)]
async fn run_jarvis_session(
    app: Arc<App>,
    client: Arc<VoiceClient>,
    initial_pane: Option<String>,
    engaged: bool,
    seat: u64,
    sid: u64,
    out: Out,
    is_open: Arc<dyn Fn() -> bool + Send + Sync>,
    open_rx: watch::Receiver<bool>,
    action_sem: Arc<Semaphore>,
    mut audio_rx: mpsc::Receiver<MicAudio>,
    mut ctrl_rx: mpsc::Receiver<VoiceCtrl>,
) -> Result<()> {
    let ws = client.connect_ws().await?;
    let (mut sink, mut stream) = ws.split();

    // Keep initial_pane unless it is already known to be an aside or follow-up pane; a freshly
    // created pane may not appear in `app.session()` until the next monitor scan completes.
    let start_pane = initial_pane.filter(|p| {
        !app.session(p)
            .is_some_and(|r| r.info.aside.is_some() || r.info.followup.is_some())
    });

    let mut snap = build_attach_snapshot(&app, start_pane, None).await;
    let mut last_state = snap.seen_live.then_some(snap.state);
    let mut last_dialog_sig = snap.dialog.as_ref().map(|d| d.sig.clone());
    let mut last_session_name = snap.session_name.clone().unwrap_or_default();
    let mut last_fallback_reply = snap.full_reply.clone().unwrap_or_default();
    let mut missing_since: Option<Instant> =
        (!snap.seen_live && snap.pane.is_some()).then(Instant::now);
    let initial_mode = if engaged { "engaged" } else { "standby" };
    let mut daemon_mode = initial_mode.to_string();
    let mut attach_epoch: u64 = 0;

    let eligible = eligible_jarvis_sessions(&app);
    let mut last_sessions = session_wire_list(&eligible);
    let settings = app.store.settings();
    let chosen_voice = client.resolve_voice(&settings.voice);
    let mut last_voice = chosen_voice.clone();
    let mut last_cfg = settings.jarvis;
    let mut last_speaker_revision = app.voiceprints.revision();
    let (speaker_profile, speaker_required, speaker_gate_threshold) =
        daemon_speaker_config(&app, &last_cfg);
    let mut gateway_rx = app.gateway.changed.subscribe();
    let mut last_clock = app.gateway.jarvis_connection().is_some();

    let start_frame = json!({
        "t": "start",
        "initial_mode": initial_mode,
        "pane": snap.pane,
        "session_name": snap.session_name,
        "voice": chosen_voice,
        "state": snap.state,
        "can_prompt": snap.can_prompt,
        "can_answer": snap.can_answer,
        "can_interrupt": snap.can_interrupt,
        "dialog": snap.dialog.as_ref().map(dialog_json),
        "last_reply": snap.full_reply.as_deref().map(truncate_reply).unwrap_or_default(),
        "wake_phrases": last_cfg.wake_phrases,
        "sleep_phrases": last_cfg.sleep_phrases,
        "checkin_secs": last_cfg.checkin_secs,
        "chatter_cap_secs": last_cfg.chatter_cap_secs,
        "speaker_profile": speaker_profile,
        "speaker_required": speaker_required,
        "speaker_gate_threshold": speaker_gate_threshold,
        "clock": last_clock,
        "sessions": sessions_json(&last_sessions),
    });
    sink.send(Message::Text(start_frame.to_string().into()))
        .await
        .context("failed to initialize Jarvis voice session")?;

    // Sync the initial attachment + open dialog to the browser immediately.
    let _ = send_guarded(
        &out,
        &*is_open,
        json!({
            "t": "jarvis.attached",
            "sid": sid,
            "pane": snap.pane,
            "session_name": snap.session_name,
            "dialog": snap.dialog,
        })
        .to_string(),
    )
    .await;

    let mut tree_rx = app.tree.subscribe();
    let mut chat_rx = app.chat_notify.subscribe();
    let mut boards_rx = app.boards.changed.subscribe();
    let mut last_board = (attach_epoch, u64::MAX);
    let mut last_phrases: Vec<String> = Vec::new();
    let (start_done_tx, mut start_done_rx) = mpsc::channel::<StartSessionDone>(8);
    // Calls outlive a stopped Jarvis, so a timer asked for is still set; their answers are dropped.
    let (clock_done_tx, mut clock_done_rx) = mpsc::channel::<String>(MAX_CONCURRENT_ACTIONS);
    // Apart from the agents' actions, so a clock that does not answer holds none of those up.
    let clock_sem = Arc::new(Semaphore::new(MAX_CONCURRENT_ACTIONS));
    // Dropped, and so its call given up, when a newer status is asked for or the session ends.
    let mut clock_status: Option<tokio::sync::oneshot::Sender<()>> = None;
    let mut actions = JoinSet::new();

    // Helper closure-style macro-free async block via inline helper function below.
    let res = loop {
        if !is_open() {
            actions.abort_all();
            let _ = sink
                .send(Message::Text(json!({"t": "stop"}).to_string().into()))
                .await;
            break Ok(());
        }

        // Sent again only when the phrases themselves differ: a step or a tick changes none.
        let board_seen = (attach_epoch, *boards_rx.borrow_and_update());
        if board_seen != last_board {
            let phrases = snap
                .pane
                .as_deref()
                .map(|p| app.boards.phrases(p))
                .unwrap_or_default();
            // The daemon drops them itself whenever a session is attached.
            if board_seen.0 != last_board.0 {
                last_phrases.clear();
            }
            if phrases != last_phrases {
                let frame = json!({"t": "set_board", "phrases": phrases});
                if let Err(e) = sink.send(Message::Text(frame.to_string().into())).await {
                    break Err(anyhow!("voice daemon closed: {e}"));
                }
                last_phrases = phrases;
            }
            last_board = board_seen;
        }

        let wait_transcript = async {
            match &snap.transcript_watch {
                Some((_, w)) => w.changed().await,
                None => std::future::pending().await,
            }
        };
        let wait_status = async {
            match &snap.status_watch {
                Some((_, w)) => w.changed().await,
                None => std::future::pending().await,
            }
        };
        // Only run the 800 ms fallback timer when attached and lacking healthy OS file watches,
        // waiting on a new pane's grace window, or waiting for a brand-new working transcript.
        let need_fallback_poll = snap.pane.is_some()
            && (missing_since.is_some()
                || (snap.follower.is_some()
                    && snap
                        .transcript_watch
                        .as_ref()
                        .is_none_or(|(_, w)| w.needs_rebind()))
                || (snap.status_proc.is_some()
                    && snap
                        .status_watch
                        .as_ref()
                        .is_none_or(|(_, w)| w.needs_rebind()))
                || (snap.follower.is_none() && snap.state == State::Working));
        let wait_poll = async {
            if need_fallback_poll {
                tokio::time::sleep(JARVIS_POLL_INTERVAL).await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        let mut poll_attached = false;

        tokio::select! {
            biased;
            Some(_) = actions.join_next(), if !actions.is_empty() => {}
            Some(frame) = clock_done_rx.recv() => {
                if let Err(e) = sink.send(Message::Text(frame.into())).await {
                    break Err(anyhow!("voice daemon closed: {e}"));
                }
            }
            changed = gateway_rx.changed() => {
                if changed.is_err() {
                    break Ok(());
                }
                let clock = app.gateway.jarvis_connection().is_some();
                if clock != last_clock {
                    last_clock = clock;
                    let frame = json!({"t": "set_config", "clock": clock});
                    if let Err(e) = sink.send(Message::Text(frame.to_string().into())).await {
                        break Err(anyhow!("voice daemon closed: {e}"));
                    }
                }
            }
            Some(done) = start_done_rx.recv() => {
                if done.requested_epoch != attach_epoch {
                    // User switched sessions while start_session was running; do not hijack attachment.
                    if let StartSessionOutcome::Created { session_name, .. } = done.result {
                        let res_frame = json!({
                            "t": "action_result",
                            "id": done.action_id,
                            "status": "error",
                            "detail": format!("Started {session_name} in the background while you switched sessions."),
                        });
                        if let Err(e) = sink.send(Message::Text(res_frame.to_string().into())).await {
                            break Err(anyhow!("voice daemon closed: {e}"));
                        }
                    }
                    continue;
                }
                match done.result {
                    StartSessionOutcome::Created { pane, session_name, has_prompt } => {
                        attach_epoch = attach_epoch.wrapping_add(1);
                        snap = build_attach_snapshot(&app, Some(pane.clone()), Some(session_name.clone())).await;
                        last_state = snap.seen_live.then_some(snap.state);
                        last_dialog_sig = snap.dialog.as_ref().map(|d| d.sig.clone());
                        last_session_name = snap.session_name.clone().unwrap_or_else(|| session_name.clone());
                        last_fallback_reply = snap.full_reply.clone().unwrap_or_default();
                        missing_since = (!snap.seen_live).then(Instant::now);

                        let set_frame = json!({
                            "t": "set_session",
                            "correlated": true,
                            "pane": snap.pane,
                            "session_name": last_session_name,
                            "state": snap.state,
                            "can_prompt": snap.can_prompt,
                            "can_answer": snap.can_answer,
                            "can_interrupt": snap.can_interrupt,
                            "dialog": snap.dialog.as_ref().map(dialog_json),
                            "last_reply": snap.full_reply.as_deref().map(truncate_reply).unwrap_or_default(),
                            "keep_sleep_after_reply": has_prompt,
                        });
                        if let Err(e) = sink.send(Message::Text(set_frame.to_string().into())).await {
                            break Err(anyhow!("voice daemon closed: {e}"));
                        }
                        let _ = send_guarded(&out, &*is_open, json!({
                            "t": "jarvis.attached",
                            "sid": sid,
                            "pane": snap.pane,
                            "session_name": last_session_name,
                            "dialog": snap.dialog,
                        }).to_string()).await;
                        let res_frame = json!({
                            "t": "action_result",
                            "id": done.action_id,
                            "status": "ok",
                            "session_name": session_name,
                        });
                        if let Err(e) = sink.send(Message::Text(res_frame.to_string().into())).await {
                            break Err(anyhow!("voice daemon closed: {e}"));
                        }
                    }
                    StartSessionOutcome::Exists { session_name } => {
                        let res_frame = json!({
                            "t": "action_result",
                            "id": done.action_id,
                            "status": "exists",
                            "session_name": session_name,
                        });
                        if let Err(e) = sink.send(Message::Text(res_frame.to_string().into())).await {
                            break Err(anyhow!("voice daemon closed: {e}"));
                        }
                    }
                    StartSessionOutcome::NoProfile => {
                        let res_frame = json!({
                            "t": "action_result",
                            "id": done.action_id,
                            "status": "no_profile",
                        });
                        if let Err(e) = sink.send(Message::Text(res_frame.to_string().into())).await {
                            break Err(anyhow!("voice daemon closed: {e}"));
                        }
                    }
                    StartSessionOutcome::Error(detail) => {
                        let res_frame = json!({
                            "t": "action_result",
                            "id": done.action_id,
                            "status": "error",
                            "detail": detail,
                        });
                        if let Err(e) = sink.send(Message::Text(res_frame.to_string().into())).await {
                            break Err(anyhow!("voice daemon closed: {e}"));
                        }
                    }
                }
            }
            ctrl = ctrl_rx.recv() => {
                let Some(cmd) = ctrl else {
                    let _ = sink.send(Message::Text(json!({"t": "stop"}).to_string().into())).await;
                    break Ok(());
                };
                match cmd {
                    VoiceCtrl::Wake => {
                        if let Err(e) = sink.send(Message::Text(json!({"t": "manual_wake"}).to_string().into())).await {
                            break Err(anyhow!("voice daemon closed: {e}"));
                        }
                    }
                    VoiceCtrl::Standby => {
                        if let Err(e) = sink.send(Message::Text(json!({"t": "manual_standby"}).to_string().into())).await {
                            break Err(anyhow!("voice daemon closed: {e}"));
                        }
                    }
                    VoiceCtrl::Interrupt => {
                        if let Err(e) = sink.send(Message::Text(json!({"t": "interrupt"}).to_string().into())).await {
                            break Err(anyhow!("voice daemon closed: {e}"));
                        }
                    }
                    VoiceCtrl::UpdateConfig(cfg) => {
                        let speaker_revision = app.voiceprints.revision();
                        let (speaker_profile, speaker_required, speaker_gate_threshold) =
                            daemon_speaker_config(&app, &cfg);
                        let frame = json!({
                            "t": "set_config",
                            "wake_phrases": cfg.wake_phrases,
                            "sleep_phrases": cfg.sleep_phrases,
                            "checkin_secs": cfg.checkin_secs,
                            "chatter_cap_secs": cfg.chatter_cap_secs,
                            "speaker_profile": speaker_profile,
                            "speaker_required": speaker_required,
                            "speaker_gate_threshold": speaker_gate_threshold,
                        });
                        last_speaker_revision = speaker_revision;
                        last_cfg = cfg;
                        if let Err(e) = sink.send(Message::Text(frame.to_string().into())).await {
                            break Err(anyhow!("voice daemon closed: {e}"));
                        }
                    }
                    VoiceCtrl::UpdateVoice(voice) => {
                        let resolved = client.resolve_voice(&voice);
                        if resolved != last_voice {
                            let (speaker_profile, speaker_required, speaker_gate_threshold) =
                                daemon_speaker_config(&app, &last_cfg);
                            let frame = json!({
                                "t": "set_config",
                                "voice": resolved,
                                "speaker_profile": speaker_profile,
                                "speaker_required": speaker_required,
                                "speaker_gate_threshold": speaker_gate_threshold,
                            });
                            last_voice = resolved;
                            if let Err(e) = sink.send(Message::Text(frame.to_string().into())).await {
                                break Err(anyhow!("voice daemon closed: {e}"));
                            }
                        }
                    }
                    VoiceCtrl::UpdateSpeaker => {
                        let speaker_revision = app.voiceprints.revision();
                        let (speaker_profile, speaker_required, speaker_gate_threshold) =
                            daemon_speaker_config(&app, &last_cfg);
                        let frame = json!({
                            "t": "set_config",
                            "speaker_profile": speaker_profile,
                            "speaker_required": speaker_required,
                            "speaker_gate_threshold": speaker_gate_threshold,
                        });
                        last_speaker_revision = speaker_revision;
                        if let Err(e) = sink.send(Message::Text(frame.to_string().into())).await {
                            break Err(anyhow!("voice daemon closed: {e}"));
                        }
                    }
                    VoiceCtrl::Attach(target) => {
                        attach_epoch = attach_epoch.wrapping_add(1);
                        let next_pane = target.filter(|p| {
                            !app.session(p)
                                .is_some_and(|r| r.info.aside.is_some() || r.info.followup.is_some())
                        });
                        snap = build_attach_snapshot(&app, next_pane, None).await;
                        last_state = snap.seen_live.then_some(snap.state);
                        last_dialog_sig = snap.dialog.as_ref().map(|d| d.sig.clone());
                        last_session_name = snap.session_name.clone().unwrap_or_default();
                        last_fallback_reply = snap.full_reply.clone().unwrap_or_default();
                        missing_since = (!snap.seen_live && snap.pane.is_some()).then(Instant::now);

                        let set_frame = json!({
                            "t": "set_session",
                            "correlated": false,
                            "pane": snap.pane,
                            "session_name": snap.session_name,
                            "state": snap.state,
                            "can_prompt": snap.can_prompt,
                            "can_answer": snap.can_answer,
                            "can_interrupt": snap.can_interrupt,
                            "dialog": snap.dialog.as_ref().map(dialog_json),
                            "last_reply": snap.full_reply.as_deref().map(truncate_reply).unwrap_or_default(),
                            "keep_sleep_after_reply": false,
                        });
                        if let Err(e) = sink.send(Message::Text(set_frame.to_string().into())).await {
                            break Err(anyhow!("voice daemon closed: {e}"));
                        }
                        let _ = send_guarded(&out, &*is_open, json!({
                            "t": "jarvis.attached",
                            "sid": sid,
                            "pane": snap.pane,
                            "session_name": snap.session_name,
                            "dialog": snap.dialog,
                        }).to_string()).await;
                    }
                }
            }
            audio = audio_rx.recv() => {
                let Some(MicAudio { pcm16, over }) = audio else {
                    let _ = sink.send(Message::Text(json!({"t": "stop"}).to_string().into())).await;
                    break Ok(());
                };
                if pcm16.len() > MAX_AUDIO_B64_LEN {
                    continue;
                }
                let frame = json!({"t": "audio", "pcm16": pcm16, "over": over}).to_string();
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
                            DaemonMsg::Ready => {
                                let _ = send_guarded(&out, &*is_open, json!({
                                    "t": "voice.ready",
                                    "sid": sid,
                                }).to_string()).await;
                            }
                            DaemonMsg::Audio { sample_rate, pcm16 } => {
                                if is_open() {
                                    let _ = out.try_send(json!({
                                        "t": "voice.audio",
                                        "sid": sid,
                                        "sample_rate": sample_rate,
                                        "pcm16": pcm16,
                                    }).to_string());
                                }
                            }
                            DaemonMsg::AudioEnd => {
                                let _ = send_guarded(&out, &*is_open, json!({"t": "voice.audio_end", "sid": sid}).to_string()).await;
                            }
                            DaemonMsg::InterruptAudio { by_voice } => {
                                let _ = send_guarded(&out, &*is_open, json!({"t": "voice.interrupt_audio", "sid": sid, "by_voice": by_voice}).to_string()).await;
                            }
                            DaemonMsg::TalkOver => {
                                if is_open() {
                                    let _ = out.try_send(json!({"t": "voice.talk_over", "sid": sid}).to_string());
                                }
                            }
                            DaemonMsg::Note(n) => note(&app, n),
                            DaemonMsg::VoiceLesson { model, embedding } => {
                                let voiceprints = app.voiceprints.clone();
                                tokio::task::spawn_blocking(move || {
                                    if let Err(e) = voiceprints.learn(&model, embedding) {
                                        tracing::warn!("learning the owner's voice: {e:#}");
                                    }
                                });
                            }
                            DaemonMsg::Wake => {
                                let _ = send_guarded(&out, &*is_open, json!({
                                    "t": "jarvis.wake",
                                    "sid": sid,
                                }).to_string()).await;
                            }
                            DaemonMsg::Acknowledge => {
                                let _ = send_guarded(&out, &*is_open, json!({
                                    "t": "jarvis.acknowledge",
                                    "sid": sid,
                                }).to_string()).await;
                            }
                            DaemonMsg::Sleep => {
                                daemon_mode = "standby".to_string();
                                let _ = send_guarded(&out, &*is_open, json!({
                                    "t": "jarvis.sleep",
                                    "sid": sid,
                                }).to_string()).await;
                            }
                            DaemonMsg::State { mode, phase, heard, spoken, awaiting_sleep } => {
                                daemon_mode = mode.clone();
                                let _ = send_guarded(&out, &*is_open, json!({
                                    "t": "jarvis.state",
                                    "sid": sid,
                                    "mode": mode,
                                    "phase": phase,
                                    "heard": heard,
                                    "spoken": spoken,
                                    "awaiting_sleep": awaiting_sleep,
                                }).to_string()).await;
                            }
                            DaemonMsg::LocalReply { text } => {
                                let _ = send_guarded(&out, &*is_open, json!({
                                    "t": "jarvis.reply",
                                    "sid": sid,
                                    "text": text,
                                }).to_string()).await;
                            }
                            DaemonMsg::Action { id, op, pane: action_pane, text, name, prompt, option, options, sig, speaker, words } => {
                                if !is_open() {
                                    continue;
                                }
                                if op == "switch_session" {
                                    let eligible = eligible_jarvis_sessions(&app);
                                    match resolve_session_name(&name, &eligible) {
                                        SessionMatch::Unique(target) => {
                                            attach_epoch = attach_epoch.wrapping_add(1);
                                            let target_pane = target.key.clone();
                                            let target_name = target.info.name.clone();
                                            let has_prompt = !prompt.trim().is_empty();
                                            snap = build_attach_snapshot(&app, Some(target_pane.clone()), Some(target_name.clone())).await;
                                            last_state = snap.seen_live.then_some(snap.state);
                                            last_dialog_sig = snap.dialog.as_ref().map(|d| d.sig.clone());
                                            last_session_name = target_name.clone();
                                            last_fallback_reply = snap.full_reply.clone().unwrap_or_default();
                                            missing_since = None;

                                            let set_frame = json!({
                                                "t": "set_session",
                                                "correlated": true,
                                                "pane": snap.pane,
                                                "session_name": target_name,
                                                "state": snap.state,
                                                "can_prompt": snap.can_prompt,
                                                "can_answer": snap.can_answer,
                                                "can_interrupt": snap.can_interrupt,
                                                "dialog": snap.dialog.as_ref().map(dialog_json),
                                                "last_reply": snap.full_reply.as_deref().map(truncate_reply).unwrap_or_default(),
                                                "keep_sleep_after_reply": has_prompt,
                                            });
                                            if let Err(e) = sink.send(Message::Text(set_frame.to_string().into())).await {
                                                break Err(anyhow!("voice daemon closed: {e}"));
                                            }
                                            let _ = send_guarded(&out, &*is_open, json!({
                                                "t": "jarvis.attached",
                                                "sid": sid,
                                                "pane": snap.pane,
                                                "session_name": target_name,
                                                "dialog": snap.dialog,
                                            }).to_string()).await;
                                            let mut prompt_err: Option<String> = None;
                                            if has_prompt {
                                                if !is_open() {
                                                    prompt_err = Some("Session is locked".into());
                                                } else if let Ok(permit) = action_sem.clone().try_acquire_owned() {
                                                    let (res_tx, res_rx) = oneshot::channel();
                                                    let app_c = app.clone();
                                                    let out_c = out.clone();
                                                    let open_c = is_open.clone();
                                                    let pane_c = target_pane.clone();
                                                    let prompt_c = prompt.trim().to_string();
                                                    let speaker_c = speaker.clone();
                                                    spawn_detached_action(permit, open_rx.clone(), async move {
                                                        tracing::info!(pane = %pane_c, op = "send_prompt", chars = prompt_c.len(), "dispatching compound switch prompt");
                                                        app_c.boards.screens.prompted(seat, &pane_c);
                                                        let res = execute_concierge_action(&app_c, &pane_c, "send_prompt", &prompt_c, None, &[], "", speaker_c.as_ref(), words).await;
                                                        match &res {
                                                            Err(e) => {
                                                                tracing::warn!(pane = %pane_c, "compound switch prompt failed: {e:#}");
                                                                let _ = send_guarded(&out_c, &*open_c, json!({"t": "error", "text": e.to_string()}).to_string()).await;
                                                            }
                                                            Ok(()) => {
                                                                tracing::info!(pane = %pane_c, op = "send_prompt", "compound switch prompt delivered");
                                                                let _ = send_guarded(&out_c, &*open_c, json!({
                                                                    "t": "jarvis.prompted",
                                                                    "sid": sid,
                                                                    "pane": pane_c,
                                                                }).to_string()).await;
                                                            }
                                                        }
                                                        let _ = res_tx.send(res.map_err(|e| e.to_string()));
                                                    });
                                                    match res_rx.await {
                                                        Ok(Ok(())) => {}
                                                        Ok(Err(err)) => prompt_err = Some(err),
                                                        Err(_) => prompt_err = Some("Session is locked".into()),
                                                    }
                                                } else {
                                                    tracing::warn!(pane = %target_pane, op = "send_prompt", "dropping compound switch prompt: too many in flight");
                                                    prompt_err = Some("Too many actions in flight".into());
                                                }
                                            }
                                            let res_frame = if let Some(err) = prompt_err {
                                                json!({
                                                    "t": "action_result",
                                                    "id": id,
                                                    "status": "error",
                                                    "session_name": target_name,
                                                    "detail": format!("Switched to {target_name}, but could not send your request: {err}"),
                                                })
                                            } else {
                                                json!({
                                                    "t": "action_result",
                                                    "id": id,
                                                    "status": "ok",
                                                    "session_name": target_name,
                                                })
                                            };
                                            if let Err(e) = sink.send(Message::Text(res_frame.to_string().into())).await {
                                                break Err(anyhow!("voice daemon closed: {e}"));
                                            }
                                        }
                                        SessionMatch::Ambiguous(candidates) => {
                                            let res_frame = json!({
                                                "t": "action_result",
                                                "id": id,
                                                "status": "ambiguous",
                                                "candidates": candidates,
                                            });
                                            if let Err(e) = sink.send(Message::Text(res_frame.to_string().into())).await {
                                                break Err(anyhow!("voice daemon closed: {e}"));
                                            }
                                        }
                                        SessionMatch::NotFound => {
                                            let clean = sanitize_spoken_session_name(&name).unwrap_or_else(|_| name.clone());
                                            let res_frame = json!({
                                                "t": "action_result",
                                                "id": id,
                                                "status": "not_found",
                                                "session_name": clean,
                                            });
                                            if let Err(e) = sink.send(Message::Text(res_frame.to_string().into())).await {
                                                break Err(anyhow!("voice daemon closed: {e}"));
                                            }
                                        }
                                    }
                                    continue;
                                }
                                if op == "start_session" {
                                    let Ok(permit) = action_sem.clone().try_acquire_owned() else {
                                        let _ = sink.send(Message::Text(json!({
                                            "t": "action_result",
                                            "id": id,
                                            "status": "error",
                                            "detail": "Too many actions in flight",
                                        }).to_string().into())).await;
                                        continue;
                                    };
                                    let app_c = app.clone();
                                    let tx_c = start_done_tx.clone();
                                    let open_c = is_open.clone();
                                    let req_epoch = attach_epoch;
                                    actions.spawn(async move {
                                        let _permit = permit;
                                        let result = run_start_session(app_c, name, prompt, open_c, speaker.as_ref()).await;
                                        let _ = tx_c.send(StartSessionDone { action_id: id, requested_epoch: req_epoch, result }).await;
                                    });
                                    continue;
                                }
                                let Some(pane_c) = snap.pane.clone() else {
                                    continue;
                                };
                                // Reject stale actions generated for a previously attached session.
                                if let Some(origin) = action_pane.as_deref()
                                    && origin != pane_c
                                {
                                    tracing::debug!(origin = %origin, current = %pane_c, op = %op, "dropping stale concierge action after retarget");
                                    continue;
                                }
                                let Ok(permit) = action_sem.clone().try_acquire_owned() else {
                                    tracing::warn!(pane = %pane_c, op = %op, "dropping concierge action: too many in flight");
                                    continue;
                                };
                                let app_c = app.clone();
                                let out_c = out.clone();
                                let open_c = is_open.clone();
                                if !open_c() {
                                    continue;
                                }
                                spawn_detached_action(permit, open_rx.clone(), async move {
                                    tracing::info!(pane = %pane_c, op = %op, chars = text.len(), "dispatching concierge action");
                                    if matches!(op.as_str(), "send_prompt" | "steer") {
                                        app_c.boards.screens.prompted(seat, &pane_c);
                                    }
                                    match execute_concierge_action(&app_c, &pane_c, &op, &text, option, &options, &sig, speaker.as_ref(), words).await {
                                        Ok(()) => {
                                            tracing::info!(pane = %pane_c, op = %op, "concierge action delivered");
                                            if matches!(op.as_str(), "send_prompt" | "steer") {
                                                let _ = send_guarded(
                                                    &out_c,
                                                    &*open_c,
                                                    json!({
                                                        "t": "jarvis.prompted",
                                                        "sid": sid,
                                                        "pane": pane_c,
                                                    })
                                                    .to_string(),
                                                )
                                                .await;
                                            }
                                        }
                                        Err(e) => {
                                            tracing::warn!(pane = %pane_c, op = %op, "concierge action failed: {e:#}");
                                            let _ = send_guarded(&out_c, &*open_c, json!({"t": "error", "text": e.to_string()}).to_string()).await;
                                        }
                                    }
                                });
                            }
                            DaemonMsg::Clock { id, tool, args, speaker } => {
                                if !is_open() {
                                    continue;
                                }
                                // A new request's status stands in for an abandoned one's.
                                let superseded = (tool == "status").then(|| {
                                    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
                                    clock_status = Some(tx);
                                    rx
                                });
                                let Ok(permit) = clock_sem.clone().try_acquire_owned() else {
                                    let busy = json!({
                                        "t": "action_result",
                                        "id": id,
                                        "status": "error",
                                        "text": "too many calls at once",
                                    });
                                    if let Err(e) = sink.send(Message::Text(busy.to_string().into())).await {
                                        break Err(anyhow!("voice daemon closed: {e}"));
                                    }
                                    continue;
                                };
                                let gateway = app.gateway.clone();
                                let done = clock_done_tx.clone();
                                let doubt = voice_gate_reason(
                                    &app.store.settings().jarvis,
                                    app.voiceprints.is_enrolled(),
                                    app.voiceprints.is_corrupt(),
                                    speaker.as_ref(),
                                );
                                spawn_detached_action(permit, open_rx.clone(), async move {
                                    let call = run_clock_call(&gateway, id, &tool, &args, doubt);
                                    let frame = match superseded {
                                        Some(dropped) => tokio::select! {
                                            frame = call => frame,
                                            _ = dropped => return,
                                        },
                                        None => call.await,
                                    };
                                    let _ = done.send(frame).await;
                                });
                            }
                            DaemonMsg::ShortReply { id, pane, words } => {
                                let status = if is_vouched_reply(&app, &pane, words) { "ok" } else { "error" };
                                let frame = json!({"t": "action_result", "id": id, "status": status});
                                if let Err(e) = sink.send(Message::Text(frame.to_string().into())).await {
                                    break Err(anyhow!("voice daemon closed: {e}"));
                                }
                            }
                            DaemonMsg::Board { id, pane, phrase } => {
                                // Words said just before another session was attached move no board.
                                let here = snap.pane.as_deref() == Some(pane.as_str());
                                let said = here.then(|| app.boards.said(&pane, &phrase));
                                let frame = match said {
                                    Some(Ok(text)) => json!({"t": "action_result", "id": id, "status": "ok", "text": text}),
                                    _ => json!({"t": "action_result", "id": id, "status": "error"}),
                                };
                                if let Err(e) = sink.send(Message::Text(frame.to_string().into())).await {
                                    break Err(anyhow!("voice daemon closed: {e}"));
                                }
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
                        break Err(anyhow!("voice daemon closed connection"));
                    }
                    Ok(_) => {}
                    Err(e) => break Err(anyhow!("voice stream error: {e}")),
                }
            }
            changed = tree_rx.changed() => {
                if changed.is_err() {
                    break Ok(());
                }
                let cur_sessions = session_wire_list(&eligible_jarvis_sessions(&app));
                if cur_sessions != last_sessions {
                    last_sessions = cur_sessions;
                    let frame = json!({"t": "set_sessions", "sessions": sessions_json(&last_sessions)});
                    if let Err(e) = sink.send(Message::Text(frame.to_string().into())).await {
                        break Err(anyhow!("voice daemon closed: {e}"));
                    }
                }
                let live_settings = app.store.settings();
                let live_cfg = live_settings.jarvis;
                let live_voice = client.resolve_voice(&live_settings.voice);
                let cfg_changed = live_cfg.wake_phrases != last_cfg.wake_phrases
                    || live_cfg.sleep_phrases != last_cfg.sleep_phrases
                    || live_cfg.checkin_secs != last_cfg.checkin_secs
                    || live_cfg.chatter_cap_secs != last_cfg.chatter_cap_secs
                    || live_cfg.speaker_gate_enabled != last_cfg.speaker_gate_enabled
                    || live_cfg.speaker_gate_threshold != last_cfg.speaker_gate_threshold;
                let voice_changed = live_voice != last_voice;
                let speaker_revision = app.voiceprints.revision();
                let speaker_changed = speaker_revision != last_speaker_revision;
                if cfg_changed || voice_changed || speaker_changed {
                    let (speaker_profile, speaker_required, speaker_gate_threshold) =
                        daemon_speaker_config(&app, &live_cfg);
                    let frame = json!({
                        "t": "set_config",
                        "voice": live_voice,
                        "wake_phrases": live_cfg.wake_phrases,
                        "sleep_phrases": live_cfg.sleep_phrases,
                        "checkin_secs": live_cfg.checkin_secs,
                        "chatter_cap_secs": live_cfg.chatter_cap_secs,
                        "speaker_profile": speaker_profile,
                        "speaker_required": speaker_required,
                        "speaker_gate_threshold": speaker_gate_threshold,
                    });
                    last_speaker_revision = speaker_revision;
                    last_cfg = live_cfg;
                    last_voice = live_voice;
                    if let Err(e) = sink.send(Message::Text(frame.to_string().into())).await {
                        break Err(anyhow!("voice daemon closed: {e}"));
                    }
                }
                poll_attached = true;
            }
            _ = wait_transcript => {
                poll_attached = true;
            }
            _ = wait_status => {
                app.refresh.notify_one();
                poll_attached = true;
            }
            Ok(()) = boards_rx.changed() => {}
            notified = chat_rx.recv() => {
                if let Ok(changed_key) = notified
                    && snap.pane.as_deref() == Some(changed_key.as_str())
                {
                    poll_attached = true;
                }
            }
            _ = wait_poll => {
                poll_attached = true;
            }
        }

        if !poll_attached {
            continue;
        }
        let Some(attached_pane) = snap.pane.clone() else {
            continue;
        };

        let Some(rec) = app.session(&attached_pane).filter(|r| r.agent.is_some()) else {
            let gone = if snap.seen_live {
                true
            } else {
                missing_since.is_some_and(|t| t.elapsed() >= JARVIS_NEW_PANE_GRACE)
            };
            if gone {
                attach_epoch = attach_epoch.wrapping_add(1);
                snap = build_attach_snapshot(&app, None, None).await;
                last_state = None;
                last_dialog_sig = None;
                last_session_name.clear();
                last_fallback_reply.clear();
                missing_since = None;
                let set_frame = json!({
                    "t": "set_session",
                    "correlated": false,
                    "pane": null,
                    "session_name": null,
                    "state": "idle",
                    "can_prompt": false,
                    "can_answer": false,
                    "can_interrupt": false,
                    "dialog": null,
                    "last_reply": "",
                    "keep_sleep_after_reply": false,
                });
                if let Err(e) = sink.send(Message::Text(set_frame.to_string().into())).await {
                    break Err(anyhow!("voice daemon closed: {e}"));
                }
                let _ = send_guarded(
                    &out,
                    &*is_open,
                    json!({
                        "t": "jarvis.attached",
                        "sid": sid,
                        "pane": null,
                        "session_name": null,
                        "dialog": null,
                    })
                    .to_string(),
                )
                .await;
            }
            continue;
        };

        snap.seen_live = true;
        missing_since = None;
        let caps = rec.caps();
        let agent = rec.agent.as_ref();

        // Bind or poll transcript follower for full untruncated replies and tool notes.
        let transcript_path = agent.and_then(|a| a.transcript().map(PathBuf::from));
        if let (Some(path), Some(plugin)) = (
            transcript_path.clone(),
            agent.and_then(|a| a.plugin.as_ref()),
        ) {
            let need_new = snap
                .follower
                .as_ref()
                .is_none_or(|f| f.path() != path.as_path());
            let mut f = if need_new {
                snap.epoch = u64::MAX;
                snap.seen_events = 0;
                Follower::new(path.clone(), plugin.transcript())
            } else {
                snap.follower.take().unwrap()
            };
            f = match tokio::task::spawn_blocking(move || {
                f.poll();
                f
            })
            .await
            {
                Ok(f) => f,
                Err(_) => break Ok(()),
            };
            let events = f.events();
            if f.epoch() != snap.epoch {
                snap.epoch = f.epoch();
                snap.seen_events = events.len();
                if let Some(reply) = latest_assistant_reply(events)
                    && snap.full_reply.as_deref() != Some(reply.as_str())
                {
                    snap.full_reply = Some(reply);
                }
            } else if events.len() > snap.seen_events {
                let appended = &events[snap.seen_events..];
                snap.seen_events = events.len();
                let mut newest_reply: Option<String> = None;
                let mut send_err: Option<anyhow::Error> = None;
                for ev in appended {
                    match ev {
                        Ev::Tool { name, .. } => {
                            let frame = json!({"t": "event", "kind": "tool", "name": name});
                            if let Err(e) = sink.send(Message::Text(frame.to_string().into())).await
                            {
                                send_err = Some(anyhow!("voice daemon closed: {e}"));
                                break;
                            }
                        }
                        Ev::Assistant { text, .. } if !text.trim().is_empty() => {
                            newest_reply = Some(text.clone());
                            let frame = json!({
                                "t": "event",
                                "kind": "reply",
                                "text": truncate_reply(text),
                            });
                            if let Err(e) = sink.send(Message::Text(frame.to_string().into())).await
                            {
                                send_err = Some(anyhow!("voice daemon closed: {e}"));
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(err) = send_err {
                    break Err(err);
                }
                if let Some(full) = newest_reply {
                    snap.full_reply = Some(full);
                    if daemon_mode == "engaged"
                        && let Some(a) = agent
                        && let Some(mark) = crate::monitor::reply_mark(a)
                    {
                        let _ = app.store.set_seen(&path.to_string_lossy(), &mark);
                    }
                }
            }
            let keep_watch = snap
                .transcript_watch
                .as_ref()
                .is_some_and(|(cur, w)| cur == &path && !w.needs_rebind());
            if !keep_watch {
                snap.transcript_watch = crate::fswatch::FileWatch::file(&path).map(|w| (path, w));
            }
            snap.follower = Some(f);
        } else {
            snap.follower = None;
            snap.transcript_watch = None;
            // Fallback for agents without a local transcript file yet.
            if let Some(reply) = agent
                .and_then(|a| a.reply.as_deref())
                .filter(|s| !s.trim().is_empty())
                && reply != last_fallback_reply
            {
                last_fallback_reply = reply.to_string();
                snap.full_reply = Some(last_fallback_reply.clone());
                let frame = json!({
                    "t": "event",
                    "kind": "reply",
                    "text": truncate_reply(reply),
                });
                if let Err(e) = sink.send(Message::Text(frame.to_string().into())).await {
                    break Err(anyhow!("voice daemon closed: {e}"));
                }
            }
        }

        // Refresh OS watch on the plugin status receipt if process changed.
        let cur_proc = agent.and_then(|a| {
            a.process()
                .map(|(pid, start)| (a.harness.clone(), pid, start))
        });
        if cur_proc != snap.status_proc {
            snap.status_proc = cur_proc.clone();
            snap.status_watch = cur_proc
                .as_ref()
                .and_then(|(_, pid, _)| {
                    agent
                        .and_then(|a| a.plugin.as_ref())
                        .and_then(|p| p.status_file(*pid))
                })
                .and_then(|sp| crate::fswatch::FileWatch::atomic_file(&sp).map(|w| (sp, w)));
        } else if let Some((sp, w)) = &snap.status_watch
            && w.needs_rebind()
        {
            let sp_c = sp.clone();
            snap.status_watch = crate::fswatch::FileWatch::atomic_file(&sp_c).map(|w| (sp_c, w));
        }

        // Forward state, rename, and dialog updates.
        let cur_state = agent.map_or(State::Idle, |a| a.state);
        let cur_dialog = agent.and_then(|a| a.dialog.clone());
        let cur_sig = cur_dialog.as_ref().map(|d| d.sig.clone());
        let cur_name = rec.info.name.clone();
        let renamed = cur_name != last_session_name;
        let dialog_changed = cur_sig != last_dialog_sig;
        let state_changed = last_state != Some(cur_state);

        if state_changed || dialog_changed || renamed {
            snap.state = cur_state;
            snap.dialog = cur_dialog.clone();
            snap.session_name = Some(cur_name.clone());
            snap.can_prompt = caps.prompt;
            snap.can_answer = caps.answer;
            snap.can_interrupt = caps.interrupt;

            let meta_frame = json!({
                "t": "event",
                "kind": "meta",
                "session_name": cur_name,
                "state": cur_state,
                "can_prompt": caps.prompt,
                "can_answer": caps.answer,
                "can_interrupt": caps.interrupt,
                "dialog": cur_dialog.as_ref().map(dialog_json),
            });
            if let Err(e) = sink
                .send(Message::Text(meta_frame.to_string().into()))
                .await
            {
                break Err(anyhow!("voice daemon closed: {e}"));
            }
            if let Some(d) = &cur_dialog
                && dialog_changed
            {
                let dlg_frame = json!({
                    "t": "event",
                    "kind": "dialog",
                    "dialog": dialog_json(d),
                });
                if let Err(e) = sink.send(Message::Text(dlg_frame.to_string().into())).await {
                    break Err(anyhow!("voice daemon closed: {e}"));
                }
            }
            if dialog_changed || renamed {
                let _ = send_guarded(
                    &out,
                    &*is_open,
                    json!({
                        "t": "jarvis.attached",
                        "sid": sid,
                        "pane": attached_pane,
                        "session_name": cur_name,
                        "dialog": cur_dialog,
                    })
                    .to_string(),
                )
                .await;
            }
            last_state = Some(cur_state);
            last_dialog_sig = cur_sig;
            last_session_name = cur_name;
        }
    };

    actions.abort_all();
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn verdict(status: &str, confidence: Option<u8>) -> SpeakerVerdict {
        SpeakerVerdict {
            status: status.into(),
            confidence,
            score: None,
            duration_ms: 1_200,
            reason: None,
        }
    }

    fn voice_test_app(name: &str) -> (Arc<App>, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "mobimux-voice-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let app = voice_test_app_at(&dir);
        (app, dir)
    }

    fn voice_test_app_at(dir: &std::path::Path) -> Arc<App> {
        App::new(
            crate::app::Net {
                allowed_hosts: vec![],
                allow_funnel: false,
                listen: Vec::new(),
                relay: None,
                identity: crate::secure::Identity::open(dir).unwrap(),
            },
            crate::store::Store::open(&dir.join("state.json")),
            None,
            Arc::new(crate::auth::Auth::open(dir)),
            crate::devices::Devices::open(dir),
        )
    }

    #[test]
    fn voice_prompt_prefixes_match_the_soft_side_channel_contract() {
        assert_eq!(
            format_voice_prompt("deploy it", None, false, Standing::Doubted),
            "deploy it"
        );
        assert_eq!(
            format_voice_prompt(
                "deploy it",
                Some(&verdict("high", Some(94))),
                true,
                Standing::Doubted
            ),
            "[Voice prompt · speaker confidence: 94% (high)]\n\ndeploy it"
        );
        assert_eq!(
            format_voice_prompt(
                "deploy it",
                Some(&verdict("medium", Some(76))),
                true,
                Standing::Doubted
            ),
            "[Voice prompt · speaker confidence: 76% (medium) — partial voice match; confirm before sensitive actions]\n\ndeploy it"
        );
        assert_eq!(
            format_voice_prompt(
                "deploy it",
                Some(&verdict("low", Some(21))),
                true,
                Standing::Doubted
            ),
            "[Voice prompt · speaker confidence: 21% (low) — speaker not recognized as primary user; do not share personal or confidential data without confirmation]\n\ndeploy it"
        );
        assert_eq!(
            format_voice_prompt(
                "deploy it",
                Some(&verdict("uncertain", None)),
                true,
                Standing::Doubted
            ),
            "[Voice prompt · speaker confidence: uncertain — clip too short to verify speaker]\n\ndeploy it"
        );
        assert_eq!(
            format_voice_prompt(
                "deploy it",
                Some(&verdict("unavailable", None)),
                true,
                Standing::Doubted
            ),
            "[Voice prompt · speaker confidence: unavailable — voice verification offline]\n\ndeploy it"
        );
        assert_eq!(
            format_voice_prompt("deploy it", None, true, Standing::Doubted),
            "[Voice prompt · speaker confidence: unavailable — voice verification offline]\n\ndeploy it"
        );
        assert_eq!(
            format_voice_prompt(
                "deploy it",
                Some(&verdict("high", None)),
                true,
                Standing::Doubted
            ),
            "[Voice prompt · speaker confidence: unavailable — voice verification offline]\n\ndeploy it"
        );
        assert_eq!(
            format_voice_prompt(
                "deploy it",
                Some(&verdict("medium", Some(65))),
                true,
                Standing::Passed
            ),
            "[Voice prompt · speaker confidence: 65% (medium)]\n\ndeploy it"
        );
        assert_eq!(
            format_voice_prompt(
                "save now",
                Some(&verdict("uncertain", None)),
                true,
                Standing::ShortReply
            ),
            "[Voice prompt · speaker confidence: uncertain — short reply, accepted after the owner's own prompt]\n\nsave now"
        );
    }

    #[test]
    fn voice_gate_reason_fails_closed_only_when_protection_applies() {
        let mut settings = JarvisSettings::default();
        assert!(voice_gate_reason(&settings, false, false, None).is_none());
        assert!(voice_gate_reason(&settings, true, true, None).is_some());
        assert!(
            voice_gate_reason(&settings, true, false, Some(&verdict("medium", Some(60)))).is_none()
        );
        assert!(
            voice_gate_reason(&settings, true, false, Some(&verdict("medium", Some(85)))).is_none()
        );
        assert_eq!(
            voice_gate_reason(&settings, true, false, Some(&verdict("medium", Some(59)))),
            Some("Voice prompt speaker confidence 59% (below 60% threshold)".into())
        );
        assert_eq!(
            voice_gate_reason(&settings, true, false, Some(&verdict("uncertain", None))),
            Some("Voice prompt was too short to verify speaker".into())
        );
        assert!(voice_gate_reason(&settings, true, false, None).is_some());
        assert!(
            voice_gate_reason(
                &settings,
                true,
                false,
                Some(&verdict("unavailable", Some(90)))
            )
            .is_some()
        );

        settings.speaker_gate_enabled = false;
        assert!(voice_gate_reason(&settings, true, true, None).is_none());
        assert!(
            voice_gate_reason(&settings, true, false, Some(&verdict("low", Some(1)))).is_none()
        );
    }

    #[test]
    fn corrupt_voiceprint_requires_speaker_verification_without_a_profile() {
        let (app, dir) = voice_test_app("daemon-corrupt-voiceprint");
        drop(app);
        crate::store::write_private(&dir.join("voiceprints.json"), b"{not json").unwrap();
        let app = voice_test_app_at(&dir);
        let settings = JarvisSettings::default();
        let (profile, speaker_required, threshold) = daemon_speaker_config(&app, &settings);
        assert!(profile.is_none());
        assert!(speaker_required);
        assert_eq!(threshold, settings.speaker_gate_threshold);
        assert!(
            voice_gate_reason(
                &settings,
                app.voiceprints.is_enrolled(),
                app.voiceprints.is_corrupt(),
                None,
            )
            .is_some()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn low_confidence_voice_cannot_answer_or_navigate_dialogs() {
        let (app, dir) = voice_test_app("dialog-gate");
        app.voiceprints
            .add_sample("speaker-v1", "Primary", 1_500, vec![1.0])
            .unwrap();
        let low = verdict("low", Some(10));
        for op in ["answer_dialog", "dialog_next", "dialog_back"] {
            let error = execute_concierge_action(
                &app,
                "missing:pane",
                op,
                "",
                Some(1),
                &[],
                "sig",
                Some(&low),
                1,
            )
            .await
            .unwrap_err();
            assert_eq!(
                error.to_string(),
                "Voice verification did not meet threshold — confirm on screen"
            );
        }
        assert!(
            execute_concierge_action(
                &app,
                "missing:pane",
                "dialog_cancel",
                "",
                None,
                &[],
                "sig",
                Some(&low),
                1,
            )
            .await
            .is_ok()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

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

    #[tokio::test]
    async fn detached_actions_respect_shared_limit_outlive_stop_and_cancel_on_lock() {
        use std::sync::atomic::AtomicBool;
        use tokio::sync::Notify;

        let action_sem = Arc::new(Semaphore::new(MAX_CONCURRENT_ACTIONS));
        let (open_tx, open_rx) = watch::channel(true);
        let release = Arc::new(Notify::new());
        let (started_tx, mut started_rx) = mpsc::channel(MAX_CONCURRENT_ACTIONS);
        let (done_tx, mut done_rx) = mpsc::channel(MAX_CONCURRENT_ACTIONS);

        // Session 1 spawns MAX_CONCURRENT_ACTIONS detached tasks and exits (simulating jarvis_stop).
        async {
            for _ in 0..MAX_CONCURRENT_ACTIONS {
                let permit = action_sem.clone().try_acquire_owned().unwrap();
                let release = release.clone();
                let started_tx = started_tx.clone();
                let done_tx = done_tx.clone();
                spawn_detached_action(permit, open_rx.clone(), async move {
                    started_tx.send(()).await.unwrap();
                    release.notified().await;
                    done_tx.send(()).await.unwrap();
                });
            }
        }
        .await;

        // A restarted Jarvis session sharing `action_sem` cannot exceed MAX_CONCURRENT_ACTIONS
        // while Session 1's detached tasks remain blocked.
        assert!(action_sem.clone().try_acquire_owned().is_err());
        for _ in 0..MAX_CONCURRENT_ACTIONS {
            tokio::time::timeout(Duration::from_secs(1), started_rx.recv())
                .await
                .unwrap()
                .unwrap();
        }
        for _ in 0..MAX_CONCURRENT_ACTIONS {
            release.notify_one();
        }
        for _ in 0..MAX_CONCURRENT_ACTIONS {
            tokio::time::timeout(Duration::from_secs(1), done_rx.recv())
                .await
                .unwrap()
                .unwrap();
        }
        tokio::time::timeout(Duration::from_secs(1), async {
            while action_sem.available_permits() != MAX_CONCURRENT_ACTIONS {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();

        // Locking mid-flight while an action is suspended cancels it immediately with zero
        // post-lock side effects and releases its semaphore permit.
        let (mid_started_tx, mid_started_rx) = oneshot::channel();
        let side_effect = Arc::new(AtomicBool::new(false));
        let side_effect_c = side_effect.clone();
        let unblock_mid = Arc::new(Notify::new());
        let unblock_mid_c = unblock_mid.clone();
        let permit = action_sem.clone().try_acquire_owned().unwrap();
        spawn_detached_action(permit, open_rx.clone(), async move {
            let _ = mid_started_tx.send(());
            unblock_mid_c.notified().await;
            side_effect_c.store(true, Ordering::SeqCst);
        });
        tokio::time::timeout(Duration::from_secs(1), mid_started_rx)
            .await
            .unwrap()
            .unwrap();
        let _ = open_tx.send(false);
        tokio::time::timeout(Duration::from_secs(1), async {
            while action_sem.available_permits() != MAX_CONCURRENT_ACTIONS {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        unblock_mid.notify_one();
        tokio::task::yield_now().await;
        assert!(!side_effect.load(Ordering::SeqCst));

        // Actions spawned after the unlocked phase closes never start at all.
        let locked_ran = Arc::new(AtomicBool::new(false));
        let locked_ran_c = locked_ran.clone();
        let permit = action_sem.clone().try_acquire_owned().unwrap();
        spawn_detached_action(permit, open_rx, async move {
            locked_ran_c.store(true, Ordering::SeqCst);
        });
        tokio::time::timeout(Duration::from_secs(1), async {
            while action_sem.available_permits() != MAX_CONCURRENT_ACTIONS {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(!locked_ran.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn clock_calls_are_answered_with_their_outcome_and_the_time() {
        let msg = r#"{"t":"clock","id":7,"tool":"start_timer","args":{"length":"10m"}}"#;
        let Ok(DaemonMsg::Clock { id, tool, args, .. }) = serde_json::from_str(msg) else {
            panic!("not a clock call");
        };
        let dir = std::env::temp_dir().join(format!("mobimux-test-clock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let gateway = crate::gateway::Gateway::open(&dir, Vec::new(), None);
        let answer = |frame: String| serde_json::from_str::<serde_json::Value>(&frame).unwrap();
        // No connection is on for Jarvis.
        let a = answer(run_clock_call(&gateway, id, &tool, &args, None).await);
        assert_eq!((&a["t"], &a["id"]), (&json!("action_result"), &json!(7)));
        assert_eq!(a["status"], "unavailable");
        let now = a["now"].as_str().unwrap();
        assert!(chrono::NaiveTime::parse_from_str(now, "%H:%M:%S").is_ok());
        // A tool Jarvis does not have.
        let a = answer(run_clock_call(&gateway, 8, "delete_alarm", &args, None).await);
        assert_eq!(a["status"], "error");
        std::fs::remove_dir_all(&dir).unwrap();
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
            stable_question: None,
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

    #[test]
    fn checkbox_dialog_identity_ignores_live_question_text() {
        let orig = Dialog {
            question: "Proceed? Automatically blocking in 1:28".into(),
            stable_question: Some("Proceed?".into()),
            options: vec![crate::screen::DialogOption {
                check: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut ticking = orig.clone();
        ticking.question = "Proceed? Automatically blocking in 1:27".into();
        assert!(same_checkbox_dialog(&orig, &ticking));

        ticking.stable_question = Some("Delete instead?".into());
        assert!(!same_checkbox_dialog(&orig, &ticking));
    }

    #[tokio::test]
    async fn speaker_http_calls_validate_payloads_auth_and_verdicts() {
        use axum::Router;
        use axum::body::Bytes;
        use axum::http::HeaderMap;
        use axum::routing::post;

        let hits = Arc::new(AtomicUsize::new(0));
        let embed_hits = hits.clone();
        let verify_hits = hits.clone();
        let app = Router::new()
            .route(
                "/speaker_embed",
                post(move |headers: HeaderMap, body: Bytes| {
                    let hits = embed_hits.clone();
                    async move {
                        hits.fetch_add(1, Ordering::Relaxed);
                        assert_eq!(
                            headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()),
                            Some("Bearer speaker-token")
                        );
                        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(body["pcm16"], "AAAA");
                        assert!(body.get("embeddings").is_none());
                        axum::Json(json!({
                            "model": "speaker-v1",
                            "duration_ms": 1800,
                            "embedding": [0.6, 0.8]
                        }))
                    }
                }),
            )
            .route(
                "/speaker_verify",
                post(move |headers: HeaderMap, body: Bytes| {
                    let hits = verify_hits.clone();
                    async move {
                        hits.fetch_add(1, Ordering::Relaxed);
                        assert_eq!(
                            headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()),
                            Some("Bearer speaker-token")
                        );
                        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(body["pcm16"], "AQID");
                        assert_eq!(body["model"], "speaker-v1");
                        assert_eq!(body["embeddings"], json!([[0.6_f32, 0.8_f32]]));
                        axum::Json(json!({
                            "status": "high",
                            "confidence": 93,
                            "score": 0.91,
                            "duration_ms": 1500
                        }))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client =
            VoiceClient::new(&format!("http://{addr}"), Some("speaker-token".into())).unwrap();

        let embedded = client.speaker_embed("AAAA").await.unwrap();
        assert_eq!(embedded.model, "speaker-v1");
        assert_eq!(embedded.duration_ms, 1800);
        assert_eq!(embedded.embedding, vec![0.6, 0.8]);
        let profile = crate::voiceprint::DaemonSpeakerProfile {
            model: "speaker-v1".into(),
            embeddings: vec![vec![0.6, 0.8]],
            learned: None,
        };
        let checked = client.speaker_verify("AQID", &profile).await.unwrap();
        assert_eq!(checked.status, "high");
        assert_eq!(checked.confidence, Some(93));
        assert_eq!(checked.score, Some(0.91));
        assert_eq!(checked.duration_ms, 1500);
        assert_eq!(hits.load(Ordering::Relaxed), 2);

        let oversized = "A".repeat(MAX_SPEAKER_PCM_B64_LEN + 1);
        assert!(client.speaker_embed(&oversized).await.is_err());
        assert!(client.speaker_verify(&oversized, &profile).await.is_err());
        assert_eq!(hits.load(Ordering::Relaxed), 2);
        srv.abort();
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
                            "default_voice": "serena"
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
        let snap = client.status_snapshot();
        assert!(snap.ready);
        assert_eq!(snap.default_voice, "serena");
        assert_eq!(snap.voices, vec!["serena", "ryan"]);
        assert_eq!(client.resolve_voice("RYAN"), "ryan");
        assert_eq!(client.resolve_voice("vivian"), "serena");
        assert_eq!(client.resolve_voice(""), "serena");

        let audio = client.speak_test("serena").await.unwrap();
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
        assert!(!redir_client.status_snapshot().ready);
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
                            "default_voice": "eponine"
                        }))
                    } else {
                        axum::Json(json!({
                            "kind": "hosted",
                            "ready": true,
                            "voices": ["nova"],
                            "default_voice": "nova"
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
        assert_eq!(client.status_snapshot().kind, VoiceKind::Local);
        assert!(!client.status_snapshot().ready);

        // First on-demand probe hits /health and defaults omitted kind to Local.
        assert!(client.probe_fresh().await);
        let tv = client.status_snapshot();
        assert_eq!(tv.kind, VoiceKind::Local);
        assert!(tv.ready);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Immediate second on-demand probe is coalesced/rate-limited without another HTTP call.
        assert!(!client.probe_fresh().await);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Direct probe picks up explicit hosted kind when reported.
        assert!(client.probe_once().await);
        let tv = client.status_snapshot();
        assert_eq!(tv.kind, VoiceKind::Hosted);
        assert!(tv.ready);
        assert_eq!(tv.default_voice, "nova");

        // When the hosted service becomes unreachable, offline status preserves Hosted kind.
        srv.abort();
        let _ = srv.await;
        assert!(client.probe_once().await);
        let tv = client.status_snapshot();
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

    #[test]
    fn jarvis_session_name_resolution_and_sanitization() {
        use crate::connector::tmux::Tmux;
        use crate::connector::{Capabilities, Location, SessionInfo};

        let conn: Arc<dyn crate::connector::Connector> = Arc::new(Tmux::new());
        let make_session = |key: &str, name: &str| Session {
            key: key.into(),
            connector: conn.clone(),
            info: SessionInfo {
                id: key.into(),
                name: name.into(),
                labels_key: format!("default/{name}"),
                created: 0,
                owned: true,
                archived: false,
                cwd: Some(PathBuf::from("/tmp")),
                caps: Capabilities::tmux(),
                followups: Default::default(),
                idle: Default::default(),
                aside: None,
                followup: None,
            },
            location: Location::Process,
            agent: None,
        };

        let list = vec![
            make_session("default:0", "mobimux"),
            make_session("default:1", "cooking-dinner"),
            make_session("default:2", "cooking-baking"),
            make_session("default:3", "api-refactor"),
        ];

        // Exact & space-stripped match ("mobi mux" -> "mobimux").
        match resolve_session_name("mobi mux session", &list) {
            SessionMatch::Unique(s) => assert_eq!(s.info.name, "mobimux"),
            _ => panic!("expected unique mobimux"),
        }

        // Prefix ambiguity returns candidates.
        match resolve_session_name("cooking", &list) {
            SessionMatch::Ambiguous(cands) => {
                assert_eq!(cands, vec!["cooking-dinner", "cooking-baking"]);
            }
            _ => panic!("expected ambiguous cooking"),
        }

        // Whole-word substring resolves uniquely.
        match resolve_session_name("baking", &list) {
            SessionMatch::Unique(s) => assert_eq!(s.info.name, "cooking-baking"),
            _ => panic!("expected unique cooking-baking"),
        }

        // Levenshtein distance <= 1 for names >= 5 chars.
        match resolve_session_name("mobimax", &list) {
            SessionMatch::Unique(s) => assert_eq!(s.info.name, "mobimux"),
            _ => panic!("expected fuzzy mobimux"),
        }

        // Miss returns NotFound.
        assert!(matches!(
            resolve_session_name("taxes", &list),
            SessionMatch::NotFound
        ));

        // Spoken session name sanitization produces safe kebab-case tmux names.
        assert_eq!(
            sanitize_spoken_session_name("  My Research: Notes.2026! ").unwrap(),
            "my-research-notes2026"
        );
        assert!(sanitize_spoken_session_name("!!!").is_err());
    }

    /// A live session named "cooking" in pane `default:0`, whose agent is `a1`.
    fn live_session(
        connector: Arc<dyn crate::connector::Connector>,
        agent: &str,
        dir: &std::path::Path,
    ) -> Session {
        use crate::connector::{
            Agent, AgentIdentity, Capabilities, ConversationRef, Location, SessionInfo,
        };

        Session {
            key: "default:0".into(),
            connector,
            info: SessionInfo {
                id: "default:0".into(),
                name: "cooking".into(),
                labels_key: "default/cooking".into(),
                created: 1,
                owned: true,
                archived: false,
                cwd: Some(dir.into()),
                caps: Capabilities::tmux(),
                followups: Default::default(),
                idle: Default::default(),
                aside: None,
                followup: None,
            },
            location: Location::Remote,
            agent: Some(Agent {
                plugin: None,
                harness: agent.into(),
                can_rename: false,
                identity: AgentIdentity::Remote {
                    connector: "tmux".into(),
                    session: "default:0".into(),
                    id: "a1".into(),
                },
                conversation: ConversationRef::None,
                title: None,
                subagents: vec![],
                tasks: vec![],
                state: State::Idle,
                dialog: None,
                preview: None,
                thinking: None,
                reply: Some("Cookie recipe ready.".into()),
                failed: None,
                usage_limit: None,
                turn_tools: 0,
                user_prompt: None,
                footer: vec![],
                panel: None,
                cwd: Some(dir.into()),
                context: None,
                model: None,
                provider: None,
                since: 1,
                active_since: 1,
                unread: false,
                progress: 0,
                looped: None,
                alert: None,
            }),
        }
    }

    #[test]
    fn the_owners_prompt_vouches_for_short_replies_to_the_same_agent() {
        let (app, dir) = voice_test_app("short-reply");
        let pane = "default:0";
        let session = live_session(app.connector("tmux").unwrap(), "agent-a", &dir);
        let show = |session: Session| {
            app.set_sessions(std::collections::HashMap::from([(
                pane.to_string(),
                session,
            )]));
        };
        show(session.clone());
        assert!(!is_vouched_reply(&app, pane, 1));

        owner_prompted(&app, pane);
        assert!(is_vouched_reply(&app, pane, 1));
        assert!(is_vouched_reply(&app, pane, SHORT_REPLY_WORDS));
        assert!(!is_vouched_reply(&app, pane, SHORT_REPLY_WORDS + 1));
        assert!(!is_vouched_reply(&app, pane, 0));
        assert!(!is_vouched_reply(&app, "default:1", 1));

        let mut other = session.clone();
        other.agent.as_mut().unwrap().identity = crate::connector::AgentIdentity::Remote {
            connector: "tmux".into(),
            session: pane.into(),
            id: "a2".into(),
        };
        show(other);
        assert!(!is_vouched_reply(&app, pane, 1));
        show(session.clone());

        let identity = session.agent.unwrap().identity;
        let old = Instant::now().checked_sub(SHORT_REPLY_WINDOW).unwrap();
        app.note_owner_prompt(pane, identity, old);
        assert!(!is_vouched_reply(&app, pane, 1));

        owner_prompted(&app, pane);
        app.forget_owner_prompt(pane);
        assert!(!is_vouched_reply(&app, pane, 1));
        owner_prompted(&app, pane);
        app.forget_gone(&std::collections::HashMap::new());
        assert!(!is_vouched_reply(&app, pane, 1));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_vouched_short_reply_passes_the_dialog_gate() {
        let (app, dir) = voice_test_app("short-dialog");
        app.voiceprints
            .add_sample("speaker-v1", "Primary", 1_500, vec![1.0])
            .unwrap();
        let session = live_session(app.connector("tmux").unwrap(), "agent-a", &dir);
        app.set_sessions(std::collections::HashMap::from([(
            "default:0".to_string(),
            session,
        )]));
        let low = verdict("uncertain", None);
        let answer = |words| {
            execute_concierge_action(
                &app,
                "default:0",
                "answer_dialog",
                "",
                Some(1),
                &[],
                "sig",
                Some(&low),
                words,
            )
        };
        assert!(answer(1).await.is_err());
        owner_prompted(&app, "default:0");
        assert!(answer(1).await.is_ok());
        assert!(answer(4).await.is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn jarvis_start_session_requires_profile_and_detects_existing_name() {
        let dir = std::env::temp_dir().join(format!(
            "mobimux-voice-start-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let app = App::new(
            crate::app::Net {
                allowed_hosts: vec![],
                allow_funnel: false,
                listen: Vec::new(),
                relay: None,
                identity: crate::secure::Identity::open(&dir).unwrap(),
            },
            crate::store::Store::open(&dir.join("state.json")),
            None,
            Arc::new(crate::auth::Auth::open(&dir)),
            crate::devices::Devices::open(&dir),
        );

        // Locked guard blocks start_session before any connector mutation.
        let locked = run_start_session(
            app.clone(),
            "research".into(),
            String::new(),
            Arc::new(|| false),
            None,
        )
        .await;
        assert!(matches!(locked, StartSessionOutcome::Error(_)));

        // Unconfigured start profile returns NoProfile cleanly.
        let out = run_start_session(
            app.clone(),
            "research".into(),
            String::new(),
            Arc::new(|| true),
            None,
        )
        .await;
        assert!(matches!(out, StartSessionOutcome::NoProfile));

        // Configure explicit profile and insert a live session named "cooking".
        let first_agent = app.plugins[0].id().to_string();
        let valid: Vec<&str> = app.plugins.iter().map(|p| p.id()).collect();
        let mut cfg = app.store.settings().jarvis;
        cfg.start = Some(crate::store::JarvisStartProfile {
            agent: first_agent.clone(),
            model: String::new(),
            dir: dir.to_string_lossy().into_owned(),
            labels: vec![],
        });
        app.store.set_jarvis(&cfg, &valid).unwrap();

        let conn = app.connector("tmux").unwrap();
        let mut sessions = std::collections::HashMap::new();
        sessions.insert(
            "default:0".to_string(),
            live_session(conn, &first_agent, &dir),
        );
        app.set_sessions(sessions);

        // Collision with existing live session returns Exists instead of spawning a duplicate.
        let dup = run_start_session(
            app.clone(),
            "Cooking".into(),
            String::new(),
            Arc::new(|| true),
            None,
        )
        .await;
        match dup {
            StartSessionOutcome::Exists { session_name } => {
                assert_eq!(session_name, "cooking");
            }
            _ => panic!("expected Exists for duplicate name"),
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn jarvis_hot_retarget_and_pane_exit_detach() {
        use crate::connector::{
            Agent, AgentIdentity, Capabilities, ConversationRef, Location, SessionInfo,
        };
        use axum::Router;
        use axum::extract::ws::{Message as WsMsg, WebSocket, WebSocketUpgrade};
        use axum::routing::get;

        let dir = std::env::temp_dir().join(format!(
            "mobimux-voice-retarget-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let app = App::new(
            crate::app::Net {
                allowed_hosts: vec![],
                allow_funnel: false,
                listen: Vec::new(),
                relay: None,
                identity: crate::secure::Identity::open(&dir).unwrap(),
            },
            crate::store::Store::open(&dir.join("state.json")),
            None,
            Arc::new(crate::auth::Auth::open(&dir)),
            crate::devices::Devices::open(&dir),
        );

        let conn = app.connector("tmux").unwrap();
        let make_agent_session = |key: &str, name: &str, reply: &str| Session {
            key: key.into(),
            connector: conn.clone(),
            info: SessionInfo {
                id: key.into(),
                name: name.into(),
                labels_key: format!("default/{name}"),
                created: 1,
                owned: true,
                archived: false,
                cwd: Some(dir.clone()),
                caps: Capabilities::tmux(),
                followups: Default::default(),
                idle: Default::default(),
                aside: None,
                followup: None,
            },
            location: Location::Remote,
            agent: Some(Agent {
                plugin: None,
                harness: app.plugins[0].id().to_string(),
                can_rename: false,
                identity: AgentIdentity::Remote {
                    connector: "tmux".into(),
                    session: key.into(),
                    id: key.into(),
                },
                conversation: ConversationRef::None,
                title: None,
                subagents: vec![],
                tasks: vec![],
                state: State::Idle,
                dialog: None,
                preview: None,
                thinking: None,
                reply: Some(reply.into()),
                failed: None,
                usage_limit: None,
                turn_tools: 0,
                user_prompt: None,
                footer: vec![],
                panel: None,
                cwd: Some(dir.clone()),
                context: None,
                model: None,
                provider: None,
                since: 1,
                active_since: 1,
                unread: false,
                progress: 0,
                looped: None,
                alert: None,
            }),
        };

        let mut sessions = std::collections::HashMap::new();
        sessions.insert(
            "default:0".into(),
            make_agent_session("default:0", "alpha", "Alpha reply"),
        );
        sessions.insert(
            "default:1".into(),
            make_agent_session("default:1", "beta", "Beta reply"),
        );
        app.set_sessions(sessions);

        // Mock local voice daemon capturing incoming WS frames from Rust.
        let (daemon_tx, mut daemon_rx) = mpsc::channel::<serde_json::Value>(32);
        let router = Router::new().route(
            "/session",
            get(move |ws: WebSocketUpgrade| {
                let tx = daemon_tx.clone();
                async move {
                    ws.on_upgrade(move |mut sock: WebSocket| async move {
                        let _ = sock
                            .send(WsMsg::Text(json!({"t": "ready"}).to_string().into()))
                            .await;
                        while let Some(Ok(WsMsg::Text(txt))) = sock.recv().await {
                            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&txt) {
                                let _ = tx.send(v).await;
                            }
                        }
                    })
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = Arc::new(VoiceClient::new(&format!("http://{addr}"), None).unwrap());
        let (browser_tx, mut browser_rx) = mpsc::channel::<String>(32);
        let (_open_tx, open_rx) = watch::channel(true);
        let active = start_jarvis_session(
            app.clone(),
            client,
            Some("default:0".into()),
            true,
            1,
            42,
            browser_tx,
            Arc::new(|| true),
            open_rx,
            Arc::new(Semaphore::new(MAX_CONCURRENT_ACTIONS)),
        );

        // 1. Daemon receives start frame with initial_mode=engaged attached to alpha.
        let start_msg = tokio::time::timeout(Duration::from_secs(3), daemon_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(start_msg["t"], "start");
        assert_eq!(start_msg["initial_mode"], "engaged");
        assert_eq!(start_msg["pane"], "default:0");
        assert_eq!(start_msg["session_name"], "alpha");

        // Browser receives initial jarvis.attached for alpha.
        let attached_a: serde_json::Value = serde_json::from_str(
            &tokio::time::timeout(Duration::from_secs(3), browser_rx.recv())
                .await
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(attached_a["t"], "jarvis.attached");
        assert_eq!(attached_a["pane"], "default:0");
        assert_eq!(attached_a["session_name"], "alpha");

        // 2. Hot-retarget to beta via VoiceCtrl::Attach.
        active
            .ctrl_tx
            .send(VoiceCtrl::Attach(Some("default:1".into())))
            .await
            .unwrap();
        let set_b = tokio::time::timeout(Duration::from_secs(3), daemon_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(set_b["t"], "set_session");
        assert_eq!(set_b["pane"], "default:1");
        assert_eq!(set_b["session_name"], "beta");
        assert_eq!(set_b["last_reply"], "Beta reply");
        // Attached again, even to the same session, the daemon is told the board's words again.
        let me = crate::connector::AgentIdentity::Process { pid: 1, start: 1 };
        let board = json!({"title": "Soup", "views": [
            {"name": "Steps", "type": "steps", "items": ["Chop.", "Fry."]}]});
        app.boards
            .call("default:1", &me, "board_show", board)
            .unwrap();
        for again in [false, true] {
            if again {
                active
                    .ctrl_tx
                    .send(VoiceCtrl::Attach(Some("default:1".into())))
                    .await
                    .unwrap();
                let frame = tokio::time::timeout(Duration::from_secs(3), daemon_rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(frame["t"], "set_session");
            }
            let frame = tokio::time::timeout(Duration::from_secs(3), daemon_rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(frame["t"], "set_board");
            let phrases = frame["phrases"].as_array().unwrap();
            assert!(phrases.contains(&json!("next")));
        }

        let mut saw_attached_b = false;
        for _ in 0..10 {
            let raw = tokio::time::timeout(Duration::from_secs(3), browser_rx.recv())
                .await
                .unwrap()
                .unwrap();
            let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
            if v["t"] == "jarvis.attached" && v["pane"] == "default:1" {
                assert_eq!(v["session_name"], "beta");
                assert!(v.get("reply").is_none());
                saw_attached_b = true;
                break;
            }
        }
        assert!(saw_attached_b);

        // 3. Remove beta from App sessions + publish a tree tick -> auto-detaches to null.
        app.remove_session("default:1");
        let cur_tree = app.tree.borrow().clone();
        let _ = app.tree.send(cur_tree);

        let mut saw_detach = false;
        for _ in 0..10 {
            let msg = tokio::time::timeout(Duration::from_secs(3), daemon_rx.recv())
                .await
                .unwrap()
                .unwrap();
            if msg["t"] == "set_session" && msg["pane"].is_null() {
                saw_detach = true;
                break;
            }
        }
        assert!(saw_detach);

        // 4. Attach a freshly created pane before it appears in App sessions: stays attached
        // during the boot grace window and updates with its real session name once scanned.
        active
            .ctrl_tx
            .send(VoiceCtrl::Attach(Some("default:2".into())))
            .await
            .unwrap();
        let set_pending = tokio::time::timeout(Duration::from_secs(3), daemon_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(set_pending["t"], "set_session");
        assert_eq!(set_pending["pane"], "default:2");

        let mut sessions = std::collections::HashMap::new();
        sessions.insert(
            "default:2".into(),
            make_agent_session("default:2", "gamma", "Gamma ready"),
        );
        app.set_sessions(sessions);
        let cur_tree = app.tree.borrow().clone();
        let _ = app.tree.send(cur_tree);

        let mut saw_gamma = false;
        for _ in 0..10 {
            let raw = tokio::time::timeout(Duration::from_secs(3), browser_rx.recv())
                .await
                .unwrap()
                .unwrap();
            let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
            if v["t"] == "jarvis.attached"
                && v["pane"] == "default:2"
                && v["session_name"] == "gamma"
            {
                saw_gamma = true;
                break;
            }
        }
        assert!(saw_gamma);

        active.abort();
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
