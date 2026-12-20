//! Notifications on the user's phone through Web Push (RFC 8030): the browsers subscribed and what
//! each wants to hear about, the server's own key that signs every push (VAPID, RFC 8292), and the
//! sending. Each message is encrypted for the one browser it is for (RFC 8291), so the push
//! service that carries it cannot read it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::rand_core::OsRng;
use p256::pkcs8::{DecodePrivateKey, EncodePrivateKey, LineEnding};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::screen::Dialog;
use crate::store::write_private;

/// The push services browsers subscribe with. Pushes go only to hosts under these, so a
/// subscription cannot point mobimux at any other host.
const PUSH_HOSTS: &[&str] = &[
    "fcm.googleapis.com",
    "push.services.mozilla.com",
    "push.apple.com",
    "notify.windows.com",
];
const MAX_SUBSCRIBERS: usize = 20;
const MAX_ENDPOINT: usize = 2048;
/// The most sessions with their own notification settings, per browser.
const MAX_SESSIONS: usize = 200;
/// The longest session key kept.
const MAX_SESSION_KEY: usize = 300;
/// How long a push waits at the push service for a phone that is off or out of reach.
const TTL: Duration = Duration::from_secs(12 * 3600);
/// The most of a reply a notification carries.
const BODY_MAX: usize = 300;
/// Who sends these pushes, for push services that want a contact (RFC 8292 `sub`).
const CONTACT: &str = "https://github.com/weishiuchang/mobimux";

/// Defaults for subscriptions written before the setting existed.
fn default_bell() -> bool {
    true
}

fn default_true() -> bool {
    true
}

/// What a subscribed browser wants to be told about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prefs {
    /// An agent waits on a question or a permission prompt.
    pub asking: bool,
    /// Every reply an agent writes.
    pub replies: bool,
    /// An agent stopped working.
    pub stopped: bool,
    /// A shell session's terminal rang the bell. Subscriptions written before the setting
    /// existed get the default (on); an explicit off is kept.
    #[serde(default = "default_bell")]
    pub bell: bool,
    /// A follow-up run's reviewers all finished. Subscriptions written before the setting existed
    /// get the default (on); an explicit off is kept.
    #[serde(default = "default_true")]
    pub followups: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            asking: true,
            replies: false,
            stopped: true,
            bell: true,
            followups: true,
        }
    }
}

/// A browser's push subscription, as the browser gives it, and what it wants.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Subscriber {
    pub endpoint: String,
    /// The browser's public key (P-256, uncompressed), base64url.
    pub p256dh: String,
    /// The browser's authentication secret (16 bytes), base64url.
    pub auth: String,
    /// What it wants from every session without settings of its own.
    pub prefs: Prefs,
    /// Sessions with settings of their own, by session key (`store::session_key`).
    #[serde(default)]
    pub sessions: BTreeMap<String, Prefs>,
    /// Muted for now from the home page: nothing is sent, and its settings are kept.
    #[serde(default)]
    pub paused: bool,
}

impl Subscriber {
    /// What it wants from this session: the session's own settings, else its defaults.
    fn prefs_for(&self, session: Option<&str>) -> &Prefs {
        session
            .and_then(|s| self.sessions.get(s))
            .unwrap_or(&self.prefs)
    }

    /// Whether it gets this note from this session: not while paused, else as its settings say.
    fn wants(&self, note: &Note, session: Option<&str>) -> bool {
        !self.paused && note.wanted_by(self.prefs_for(session))
    }
}

/// What a browser gets: its defaults, and the sessions with settings of their own.
#[derive(Serialize)]
pub struct State {
    pub prefs: Prefs,
    pub sessions: BTreeMap<String, Prefs>,
    pub paused: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Asking,
    Reply,
    Stopped,
    /// A shell session's terminal rang the bell.
    Bell,
    /// Queued prompts held back, or given up.
    Held,
    /// A follow-up run's reviewers all finished.
    Followup,
    /// The MCP gateway needs the owner: a call waits for approval or an unlock, or a sign-in
    /// ended.
    Gateway,
    Test,
}

/// One notification, as the phone shows it: from the session, like a text message.
#[derive(Clone, Debug)]
pub struct Note {
    pub kind: Kind,
    pub pane: String,
    /// The session's name: who the message is from.
    pub title: String,
    pub body: String,
    /// The agent's plugin id, for its icon.
    pub agent: String,
    /// For `Stopped`: the reply it carries was already sent as a `Reply` note, so whoever gets
    /// replies does not get it twice.
    pub repeats_reply: bool,
    /// For `Asking`: the prompt on screen, whose first and last options become the
    /// notification's buttons.
    pub dialog: Option<Dialog>,
    /// Where a tap goes when it is not the pane's chat (a follow-up run).
    pub url: Option<String>,
}

impl Note {
    fn wanted_by(&self, p: &Prefs) -> bool {
        match self.kind {
            // A held queue needs the user, as a question does.
            Kind::Asking | Kind::Held | Kind::Gateway => p.asking,
            Kind::Reply => p.replies,
            Kind::Stopped => p.stopped && !(self.repeats_reply && p.replies),
            Kind::Bell => p.bell,
            Kind::Followup => p.followups,
            Kind::Test => true,
        }
    }

    fn payload(&self) -> String {
        let at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        json!({
            "kind": self.kind,
            "pane": self.pane,
            "title": self.title,
            "body": message_text(&self.body),
            "agent": self.agent,
            "at": at,
            "answers": self.dialog.as_ref().map(answers),
            "sig": self.dialog.as_ref().map(|d| d.sig.as_str()),
            "url": self.url,
        })
        .to_string()
    }
}

/// The buttons a notification offers for a prompt: its first option (allow, yes) and its last
/// (deny, no), each named shortly (`No, and tell the agent what to do instead (esc)` is `No`).
/// Phones show at most two. None for a question form (one of several questions, checkboxes):
/// a tap there would answer part of it blind.
fn answers(d: &Dialog) -> Vec<serde_json::Value> {
    if !d.steps.is_empty() || d.options.iter().any(|o| o.check) {
        return Vec::new();
    }
    let mut picked: Vec<&crate::screen::DialogOption> = d
        .options
        .first()
        .into_iter()
        .chain(d.options.last())
        .filter(|o| !o.free)
        .collect();
    picked.dedup_by_key(|o| o.n);
    picked
        .into_iter()
        .map(|o| json!({"n": o.n, "title": short_label(&o.label)}))
        .collect()
}

/// An option's label up to its first comma or bracket, at most 24 characters.
fn short_label(label: &str) -> String {
    let cut = label.find([',', '(']).map_or(label, |i| &label[..i]).trim();
    let cut = if cut.is_empty() { label.trim() } else { cut };
    let mut out: String = cut.chars().take(24).collect();
    if cut.chars().count() > 24 {
        out.push('…');
    }
    out
}

/// An agent's text as a notification shows it: Markdown's marks dropped, a table's rows as cells
/// joined by dots, blank lines and table rules left out, cut to `BODY_MAX` characters.
pub fn message_text(text: &str) -> String {
    let lines: Vec<String> = text
        .lines()
        .map(|l| {
            let l = l
                .trim()
                .trim_start_matches('#')
                .trim_start_matches('>')
                .trim();
            let l = l.replace(['*', '`'], "");
            match l.strip_prefix('|').and_then(|r| r.strip_suffix('|')) {
                Some(row) => row
                    .split('|')
                    .map(str::trim)
                    .collect::<Vec<_>>()
                    .join(" · "),
                None => l,
            }
        })
        .filter(|l| !l.is_empty() && !l.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ' | '·')))
        .collect();
    let joined = lines.join("\n");
    if joined.chars().count() <= BODY_MAX {
        return joined;
    }
    let mut cut: String = joined.chars().take(BODY_MAX).collect();
    cut.truncate(cut.trim_end().len());
    cut.push('…');
    cut
}

pub struct Push {
    key: SigningKey,
    /// The public half of `key`, base64url, as browsers take it (`applicationServerKey`).
    public: String,
    /// Where the subscribers are kept.
    path: PathBuf,
    subs: Mutex<Vec<Subscriber>>,
    http: reqwest::Client,
}

fn decode(b64: &str) -> Result<Vec<u8>> {
    let clean: String = b64
        .trim()
        .trim_end_matches('=')
        .chars()
        .map(|c| match c {
            '+' => '-',
            '/' => '_',
            c => c,
        })
        .collect();
    Ok(URL_SAFE_NO_PAD.decode(clean)?)
}

/// Loads one of the server's P-256 signing keys (`what` names it), or makes it the first time.
/// The key stays on this machine, readable only by the user. Browsers subscribe against the push
/// key's public half, so a new one means every phone subscribes again; the relay holds the relay
/// key's.
pub fn load_key(path: &Path, what: &str) -> Result<SigningKey> {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::read_to_string(path) {
        Ok(pem) => {
            let mode = std::fs::metadata(path)?.permissions().mode();
            if mode & 0o077 != 0 {
                tracing::warn!("{} was readable by others; made it private", path.display());
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
            }
            SigningKey::from_pkcs8_pem(&pem)
                .with_context(|| format!("reading the {what} in {}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let key = SigningKey::random(&mut OsRng);
            let pem = key
                .to_pkcs8_pem(LineEnding::LF)
                .with_context(|| format!("encoding the {what}"))?;
            write_private(path, pem.as_bytes())
                .with_context(|| format!("saving the {what} to {}", path.display()))?;
            tracing::info!("made a {what} in {}", path.display());
            Ok(key)
        }
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

impl Push {
    /// Opens push in mobimux's state folder: the key in `pki/vapid.pem`, the subscribers in
    /// `push.json`. Both are readable only by the user.
    pub fn open(dir: &Path) -> Result<Self> {
        let key = load_key(&dir.join("pki").join("vapid.pem"), "push key")?;
        let public = URL_SAFE_NO_PAD.encode(key.verifying_key().to_encoded_point(false).as_bytes());
        let path = dir.join("push.json");
        let subs = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        // TLS on aws-lc, which offers the post-quantum hybrid X25519MLKEM768 first (push services
        // without it get a classical exchange). Installing twice is harmless.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .context("setting up the HTTPS client for push")?;
        Ok(Push {
            key,
            public,
            path,
            subs: Mutex::new(subs),
            http,
        })
    }

    pub fn public_key(&self) -> &str {
        &self.public
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Subscriber>> {
        self.subs.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save(&self, subs: &[Subscriber]) -> Result<()> {
        write_private(&self.path, serde_json::to_string_pretty(subs)?.as_bytes())
            .context("saving push subscriptions")
    }

    /// Adds a browser, or updates it if it subscribed before.
    pub fn subscribe(&self, sub: Subscriber) -> Result<()> {
        check_endpoint(&sub.endpoint)?;
        p256::PublicKey::from_sec1_bytes(&decode(&sub.p256dh)?)
            .ok()
            .context("The browser's push key is not valid")?;
        if decode(&sub.auth)?.len() != 16 {
            bail!("The browser's push secret is not valid");
        }
        let mut subs = self.lock();
        let mut sub = sub;
        // Subscribing again keeps the sessions' own settings.
        if let Some(old) = subs.iter().find(|s| s.endpoint == sub.endpoint) {
            sub.sessions = old.sessions.clone();
        }
        subs.retain(|s| s.endpoint != sub.endpoint);
        if subs.len() >= MAX_SUBSCRIBERS {
            bail!("Too many browsers get notifications; turn them off on one first");
        }
        subs.push(sub);
        self.save(&subs)
    }

    pub fn set_prefs(&self, endpoint: &str, prefs: Prefs) -> Result<()> {
        let mut subs = self.lock();
        let sub = subs
            .iter_mut()
            .find(|s| s.endpoint == endpoint)
            .context("This browser does not get notifications")?;
        sub.prefs = prefs;
        self.save(&subs)
    }

    /// Mutes this browser for now, or lets it be notified again.
    pub fn set_paused(&self, endpoint: &str, paused: bool) -> Result<()> {
        let mut subs = self.lock();
        let sub = subs
            .iter_mut()
            .find(|s| s.endpoint == endpoint)
            .context("This browser does not get notifications")?;
        sub.paused = paused;
        self.save(&subs)
    }

    /// Gives one session its own settings for this browser, or with `None`, has it follow the
    /// defaults again.
    pub fn set_session_prefs(
        &self,
        endpoint: &str,
        session: &str,
        prefs: Option<Prefs>,
    ) -> Result<()> {
        if session.is_empty() || session.len() > MAX_SESSION_KEY {
            bail!("That is not a session");
        }
        let mut subs = self.lock();
        let sub = subs
            .iter_mut()
            .find(|s| s.endpoint == endpoint)
            .context("This browser does not get notifications")?;
        match prefs {
            Some(p) => {
                if !sub.sessions.contains_key(session) && sub.sessions.len() >= MAX_SESSIONS {
                    bail!(
                        "Too many sessions have their own notification settings; reset some first"
                    );
                }
                sub.sessions.insert(session.to_string(), p);
            }
            None => {
                sub.sessions.remove(session);
            }
        }
        self.save(&subs)
    }

    /// A renamed session keeps its own settings.
    pub fn rename_session(&self, from: &str, to: &str) -> Result<()> {
        let mut subs = self.lock();
        let mut changed = false;
        for sub in subs.iter_mut() {
            if let Some(p) = sub.sessions.remove(from) {
                sub.sessions.insert(to.to_string(), p);
                changed = true;
            }
        }
        if changed { self.save(&subs) } else { Ok(()) }
    }

    pub fn unsubscribe(&self, endpoint: &str) -> Result<()> {
        let mut subs = self.lock();
        subs.retain(|s| s.endpoint != endpoint);
        self.save(&subs)
    }

    /// What a browser wants, if it is subscribed.
    pub fn state(&self, endpoint: &str) -> Option<State> {
        self.lock()
            .iter()
            .find(|s| s.endpoint == endpoint)
            .map(|s| State {
                prefs: s.prefs,
                sessions: s.sessions.clone(),
                paused: s.paused,
            })
    }

    /// Whether any browser wants a shell bell from this session (`store::session_key`), unless
    /// its notifications are paused. Tells the monitor to keep that session's bell hook.
    pub fn wants_bell(&self, session: &str) -> bool {
        self.lock()
            .iter()
            .any(|s| !s.paused && s.prefs_for(Some(session)).bell)
    }

    /// Sends a note to every browser that wants it from its session (`store::session_key`), in
    /// the background.
    pub fn notify(self: &Arc<Self>, note: Note, session: Option<&str>) {
        let targets: Vec<Subscriber> = self
            .lock()
            .iter()
            .filter(|s| s.wants(&note, session))
            .cloned()
            .collect();
        if targets.is_empty() {
            tracing::debug!(kind = ?note.kind, pane = %note.pane, "no phone wants this notification");
            return;
        }
        let me = self.clone();
        tokio::spawn(async move {
            for sub in targets {
                match me.deliver(&sub, &note).await {
                    Ok(()) => {
                        tracing::info!(kind = ?note.kind, pane = %note.pane, "sent a notification")
                    }
                    Err(e) => tracing::warn!("push for {} failed: {e:#}", note.pane),
                }
            }
        });
    }

    /// Sends a test note to one browser, and says whether the push service took it.
    pub async fn test(&self, endpoint: &str) -> Result<()> {
        let sub = self
            .lock()
            .iter()
            .find(|s| s.endpoint == endpoint)
            .cloned()
            .context("This browser does not get notifications")?;
        let note = Note {
            kind: Kind::Test,
            pane: String::new(),
            title: "mobimux".into(),
            body: "Notifications work. Each agent's messages will come from its session's name."
                .into(),
            agent: String::new(),
            repeats_reply: false,
            dialog: None,
            url: None,
        };
        self.deliver(&sub, &note).await
    }

    async fn deliver(&self, sub: &Subscriber, note: &Note) -> Result<()> {
        let (status, why) = self.send(sub, note).await?;
        if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::GONE {
            // The browser dropped the subscription (notifications blocked, site data cleared).
            tracing::info!("a push subscription has ended ({status}: {why}); forgetting it");
            let mut subs = self.lock();
            subs.retain(|s| s.endpoint != sub.endpoint);
            self.save(&subs)?;
            bail!("This browser's subscription has ended");
        }
        if !status.is_success() {
            bail!("the push service answered {status}: {why}");
        }
        Ok(())
    }

    /// Sends one push; returns the push service's answer and the start of what it said.
    async fn send(&self, sub: &Subscriber, note: &Note) -> Result<(reqwest::StatusCode, String)> {
        let uri: http::Uri = sub.endpoint.parse().context("bad push endpoint")?;
        let ua_public = p256::PublicKey::from_sec1_bytes(&decode(&sub.p256dh)?)
            .ok()
            .context("bad browser key")?;
        let auth = decode(&sub.auth)?;
        if auth.len() != 16 {
            bail!("bad browser secret");
        }
        let request = web_push_native::WebPushBuilder::new(
            uri.clone(),
            ua_public,
            web_push_native::Auth::clone_from_slice(&auth),
        )
        .with_valid_duration(TTL)
        .build(note.payload())
        .map_err(|e| anyhow::anyhow!("encrypting the push: {e}"))?;
        let (parts, body) = request.into_parts();
        let response = self
            .http
            .post(&sub.endpoint)
            .headers(parts.headers)
            .header("Authorization", self.vapid(&uri)?)
            .header("Urgency", urgency(note.kind))
            // A newer push about the same pane replaces one still waiting for the phone.
            .header("Topic", topic(&note.pane))
            .body(body)
            .send()
            .await
            // The endpoint is the phone's address at the push service: kept out of the log.
            .map_err(reqwest::Error::without_url)
            .context("reaching the push service")?;
        let status = response.status();
        let why: String = response
            .text()
            .await
            .unwrap_or_default()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(200)
            .collect();
        Ok((status, why))
    }

    /// The `Authorization` header: a short-lived token signed with the server's key (RFC 8292).
    fn vapid(&self, endpoint: &http::Uri) -> Result<String> {
        let aud = format!(
            "{}://{}",
            endpoint.scheme_str().unwrap_or("https"),
            endpoint.authority().context("push endpoint has no host")?
        );
        let exp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() + 12 * 3600;
        let header = URL_SAFE_NO_PAD.encode(br#"{"typ":"JWT","alg":"ES256"}"#);
        let claims = URL_SAFE_NO_PAD.encode(serde_json::to_vec(
            &json!({"aud": aud, "exp": exp, "sub": CONTACT}),
        )?);
        let input = format!("{header}.{claims}");
        let signature: Signature = self.key.sign(input.as_bytes());
        Ok(format!(
            "vapid t={input}.{}, k={}",
            URL_SAFE_NO_PAD.encode(signature.to_bytes()),
            self.public
        ))
    }
}

/// How urgently the push service should deliver a note. Every note is for the user now, so a
/// dozing phone is asked to deliver it at once rather than hold it until the phone wakes.
fn urgency(_kind: Kind) -> &'static str {
    "high"
}

/// A push `Topic` for a pane: up to 32 characters of the base64url alphabet.
fn topic(pane: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    pane.hash(&mut h);
    format!("pane{:016x}", h.finish())
}

fn check_endpoint(endpoint: &str) -> Result<()> {
    if endpoint.len() > MAX_ENDPOINT {
        bail!("The push address is too long");
    }
    let uri: http::Uri = endpoint
        .parse()
        .ok()
        .context("The push address is not valid")?;
    let host = uri.host().unwrap_or_default();
    let known = PUSH_HOSTS
        .iter()
        .any(|h| host == *h || host.ends_with(&format!(".{h}")));
    if uri.scheme_str() != Some("https") || !known {
        bail!("mobimux sends notifications only through the browsers' own push services");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::elliptic_curve::sec1::ToEncodedPoint;

    fn browser() -> (p256::SecretKey, [u8; 16], Subscriber) {
        let secret = p256::SecretKey::random(&mut OsRng);
        let auth = [7u8; 16];
        let sub = Subscriber {
            endpoint: "https://fcm.googleapis.com/fcm/send/abc".into(),
            p256dh: URL_SAFE_NO_PAD.encode(secret.public_key().to_encoded_point(false).as_bytes()),
            auth: URL_SAFE_NO_PAD.encode(auth),
            prefs: Prefs::default(),
            sessions: BTreeMap::new(),
            paused: false,
        };
        (secret, auth, sub)
    }

    #[test]
    fn a_key_is_made_once_and_kept_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("mobimux-push-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = Push::open(&dir).unwrap();
        let b = Push::open(&dir).unwrap();
        assert_eq!(a.public_key(), b.public_key());
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir.join("pki/vapid.pem")), 0o600);
        assert_eq!(mode(&dir.join("pki")), 0o700);
        let (_, _, sub) = browser();
        a.subscribe(sub.clone()).unwrap();
        assert_eq!(mode(&dir.join("push.json")), 0o600);
        assert_eq!(
            Push::open(&dir)
                .unwrap()
                .state(&sub.endpoint)
                .map(|s| s.prefs),
            Some(Prefs::default())
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_session_can_have_its_own_settings_and_go_back_to_the_defaults() {
        let dir = std::env::temp_dir().join(format!("mobimux-push-s-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let push = Push::open(&dir).unwrap();
        let (_, _, sub) = browser();
        let end = sub.endpoint.clone();
        push.subscribe(sub.clone()).unwrap();
        let quiet = Prefs {
            asking: false,
            replies: false,
            stopped: false,
            bell: false,
            followups: false,
        };
        let chatty = Prefs {
            asking: true,
            replies: true,
            stopped: true,
            bell: true,
            followups: true,
        };
        push.set_session_prefs(&end, "default/work", Some(quiet))
            .unwrap();
        let wants = |push: &Push, session: Option<&str>, kind| {
            let note = Note {
                kind,
                pane: "default:1".into(),
                title: "work".into(),
                body: "hi".into(),
                agent: "claude".into(),
                repeats_reply: false,
                dialog: None,
                url: None,
            };
            let subs = push.lock();
            subs[0].wants(&note, session)
        };
        // The session's own settings, the defaults elsewhere.
        assert!(!wants(&push, Some("default/work"), Kind::Asking));
        assert!(wants(&push, Some("default/other"), Kind::Asking));
        assert!(wants(&push, None, Kind::Asking));
        // Paused: nothing, whatever the settings; resumed: as before.
        push.set_paused(&end, true).unwrap();
        assert!(!wants(&push, Some("default/other"), Kind::Asking));
        push.set_paused(&end, false).unwrap();
        assert!(wants(&push, Some("default/other"), Kind::Asking));
        // Defaults changed: a session with its own settings keeps them.
        push.set_prefs(&end, chatty).unwrap();
        assert!(wants(&push, Some("default/other"), Kind::Reply));
        assert!(!wants(&push, Some("default/work"), Kind::Reply));
        // Kept on subscribing again and over a restart; moved with a rename.
        push.subscribe(sub).unwrap();
        push.rename_session("default/work", "default/job").unwrap();
        let push = Push::open(&dir).unwrap();
        let state = push.state(&end).unwrap();
        assert_eq!(state.sessions.keys().collect::<Vec<_>>(), ["default/job"]);
        assert!(!wants(&push, Some("default/job"), Kind::Asking));
        // Reset: it follows the defaults again.
        push.set_session_prefs(&end, "default/job", None).unwrap();
        assert!(push.state(&end).unwrap().sessions.is_empty());
        assert!(wants(&push, Some("default/job"), Kind::Asking));
        assert!(push.set_session_prefs(&end, "", Some(quiet)).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_push_services_are_accepted() {
        assert!(check_endpoint("https://fcm.googleapis.com/fcm/send/x").is_ok());
        assert!(check_endpoint("https://updates.push.services.mozilla.com/wpush/v2/x").is_ok());
        assert!(check_endpoint("http://fcm.googleapis.com/fcm/send/x").is_err());
        assert!(check_endpoint("https://evil-fcm.googleapis.com.example/x").is_err());
        assert!(check_endpoint("https://127.0.0.1/x").is_err());
    }

    #[test]
    fn a_push_decrypts_in_the_browser_and_is_signed() {
        let dir = std::env::temp_dir().join(format!("mobimux-push2-{}", std::process::id()));
        let push = Push::open(&dir).unwrap();
        let (secret, auth, sub) = browser();
        let note = Note {
            kind: Kind::Stopped,
            pane: "default:3".into(),
            title: "api".into(),
            body: "## Done\n\n**Fixed** the *`parser`*.\n\n| a | b |\n|---|---|\n| 1 | 2 |".into(),
            agent: "claude".into(),
            repeats_reply: false,
            dialog: None,
            url: None,
        };
        let request = web_push_native::WebPushBuilder::new(
            sub.endpoint.parse().unwrap(),
            p256::PublicKey::from_sec1_bytes(&decode(&sub.p256dh).unwrap()).unwrap(),
            web_push_native::Auth::clone_from_slice(&auth),
        )
        .build(note.payload())
        .unwrap();
        let plain = web_push_native::decrypt(
            request.into_body(),
            &secret,
            &web_push_native::Auth::clone_from_slice(&auth),
        )
        .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&plain).unwrap();
        assert_eq!(v["title"], "api");
        assert_eq!(v["body"], "Done\nFixed the parser.\na · b\n1 · 2");

        // The token verifies against the public key the browser subscribes with.
        use p256::ecdsa::signature::Verifier;
        let header = push
            .vapid(&"https://fcm.googleapis.com/fcm/send/abc".parse().unwrap())
            .unwrap();
        let t = header
            .strip_prefix("vapid t=")
            .unwrap()
            .split(", k=")
            .next()
            .unwrap();
        let (input, sig) = t.rsplit_once('.').unwrap();
        let key = p256::ecdsa::VerifyingKey::from_sec1_bytes(&decode(push.public_key()).unwrap())
            .unwrap();
        let sig = Signature::from_slice(&decode(sig).unwrap()).unwrap();
        key.verify(input.as_bytes(), &sig).unwrap();
        let claims: serde_json::Value =
            serde_json::from_slice(&decode(input.split('.').nth(1).unwrap()).unwrap()).unwrap();
        assert_eq!(claims["aud"], "https://fcm.googleapis.com");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn every_note_is_urgent() {
        for kind in [
            Kind::Asking,
            Kind::Reply,
            Kind::Stopped,
            Kind::Bell,
            Kind::Held,
            Kind::Followup,
            Kind::Gateway,
            Kind::Test,
        ] {
            assert_eq!(urgency(kind), "high");
        }
    }

    #[test]
    fn a_prompt_gets_its_first_and_last_options_as_buttons() {
        let opt = |n, label: &str| crate::screen::DialogOption {
            n,
            label: label.into(),
            ..Default::default()
        };
        let d = Dialog {
            question: "Do you want to proceed?".into(),
            options: vec![
                opt(1, "Yes"),
                opt(2, "Yes, and don't ask again for cargo commands"),
                opt(3, "No, and tell Claude what to do differently (esc)"),
            ],
            sig: "abc".into(),
            ..Default::default()
        };
        assert_eq!(
            answers(&d),
            [
                json!({"n": 1, "title": "Yes"}),
                json!({"n": 3, "title": "No"})
            ]
        );
        let one = Dialog {
            options: vec![opt(1, "Continue with the installation of everything")],
            ..d.clone()
        };
        assert_eq!(
            answers(&one),
            [json!({"n": 1, "title": "Continue with the instal…"})]
        );
        assert_eq!(short_label("(esc)"), "(esc)");
        let form = Dialog {
            steps: vec![crate::screen::DialogStep {
                title: "Color".into(),
                done: false,
            }],
            ..d.clone()
        };
        assert!(answers(&form).is_empty());
    }

    #[test]
    fn notes_go_to_those_who_want_them() {
        let note = |kind, repeats_reply| Note {
            kind,
            pane: String::new(),
            title: String::new(),
            body: String::new(),
            agent: String::new(),
            repeats_reply,
            dialog: None,
            url: None,
        };
        let all = Prefs {
            asking: true,
            replies: true,
            stopped: true,
            bell: true,
            followups: true,
        };
        assert!(note(Kind::Asking, false).wanted_by(&Prefs::default()));
        assert!(!note(Kind::Reply, false).wanted_by(&Prefs::default()));
        assert!(note(Kind::Stopped, false).wanted_by(&Prefs::default()));
        assert!(note(Kind::Stopped, true).wanted_by(&Prefs::default()));
        assert!(note(Kind::Bell, false).wanted_by(&Prefs::default()));
        assert!(note(Kind::Followup, false).wanted_by(&Prefs::default()));
        let quiet_stops = Prefs {
            stopped: false,
            ..Prefs::default()
        };
        assert!(!note(Kind::Stopped, false).wanted_by(&quiet_stops));
        assert!(!note(Kind::Stopped, true).wanted_by(&all));
        assert!(note(Kind::Stopped, false).wanted_by(&all));
        assert!(note(Kind::Bell, false).wanted_by(&all));
    }

    #[test]
    fn old_subscriptions_default_to_the_bell() {
        // A push.json written before the bell setting existed: the default is on.
        let prefs: Prefs =
            serde_json::from_str(r#"{"asking":true,"replies":false,"stopped":true}"#).unwrap();
        assert_eq!(
            prefs,
            Prefs {
                asking: true,
                replies: false,
                stopped: true,
                bell: true,
                followups: true,
            }
        );
        // An explicit off is not overwritten.
        let off: Prefs =
            serde_json::from_str(r#"{"asking":true,"replies":false,"stopped":true,"bell":false}"#)
                .unwrap();
        assert!(!off.bell);
    }

    #[test]
    fn long_text_is_cut() {
        let t = message_text(&"word ".repeat(200));
        assert_eq!(t.chars().count(), BODY_MAX);
        assert!(t.ends_with('…'));
    }
}
