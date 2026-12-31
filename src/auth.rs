//! Passkey login, always on: every connection to the agents needs a login made with a passkey, and
//! the login locks again by the owner's chosen rule (once a day, after 15 minutes away, or every
//! time mobimux is opened); a fingerprint unlocks it. A login belongs to a browser's device key,
//! which the secure channel proves (see `secure.rs`). Setting up a passkey takes a one-time code,
//! from `mobimux enroll` on the server (the only way to the first passkey) or from Settings on a
//! device that is in. The last passkey cannot be removed. Wrong codes and failed unlocks make the
//! address they came from wait longer each time (Fibonacci seconds), until one succeeds; through
//! the relay, 10 wrong codes in all end every live code.
//!
//! Kept in `auth.json` in the state folder (0600): passkeys and logins by their device's key, all
//! public keys, none of them secret.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use webauthn_rs::prelude::{
    CreationChallengeResponse, Passkey, PasskeyAuthentication, PasskeyRegistration,
    PublicKeyCredential, RegisterPublicKeyCredential, RequestChallengeResponse, Url, Uuid,
    Webauthn, WebauthnBuilder,
};

use crate::store::write_private;

/// How long a one-time setup code works.
const CODE_TTL: Duration = Duration::from_secs(10 * 60);
/// How long a passkey prompt may take.
const CEREMONY_TTL: Duration = Duration::from_secs(5 * 60);
/// How long a confirmed action may take to follow: long enough to record a voice sample.
const CONFIRM_TTL: Duration = Duration::from_secs(60);
/// Unfinished passkey prompts kept at once, and from one address; the oldest go first.
const MAX_CEREMONIES: usize = 32;
const CEREMONIES_PER_SOURCE: usize = 3;
/// The longest wait after failed tries.
const MAX_WAIT: Duration = Duration::from_secs(15 * 60);
/// Addresses whose failed tries are remembered at once; past this, those no longer waiting go.
const MAX_SOURCES: usize = 4096;
/// A login not used for this long is forgotten.
const LOGIN_KEEP: u64 = 90 * 24 * 3600;
/// How often logins' last-seen times, kept in memory, are saved.
const SAVE_EVERY: Duration = Duration::from_secs(60);
/// Wrong setup codes from the relay, in all, that end every live code.
const RELAY_CODE_TRIES: u32 = 10;
/// Letters for setup codes: no 0/O or 1/I to confuse.
const CODE_LETTERS: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// When a login locks again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LockRule {
    /// A day after the fingerprint was last given.
    #[default]
    Daily,
    /// After 15 minutes with mobimux closed or out of sight.
    Away,
    /// Whenever mobimux is opened again (a minute after it was last closed or hidden).
    Open,
}

impl LockRule {
    fn unlocked(self, login: &Login, connected: bool, now: u64) -> bool {
        if login.verified == 0 {
            return false;
        }
        match self {
            LockRule::Daily => now.saturating_sub(login.verified) < 24 * 3600,
            LockRule::Away => connected || now.saturating_sub(login.last_seen) < 15 * 60,
            LockRule::Open => connected || now.saturating_sub(login.last_seen) < 60,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Key {
    /// The credential's id, base64url.
    id: String,
    name: String,
    created: u64,
    last_used: u64,
    passkey: Passkey,
}

#[derive(Serialize, Deserialize)]
struct Login {
    /// The browser's device key, base64url.
    device: String,
    /// The passkey it was made with.
    key: String,
    /// When the fingerprint was last given for it; 0 once locked by hand, or by a start.
    verified: u64,
    last_seen: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct Data {
    /// The owner's user id, as passkeys know it.
    user: Option<Uuid>,
    lock: LockRule,
    keys: Vec<Key>,
    #[serde(default)]
    device_logins: Vec<Login>,
}

enum Ceremony {
    /// Setting up a passkey, with the hash of the code that allowed it.
    Register(PasskeyRegistration, String),
    Login(PasskeyAuthentication),
}

/// What an unlocked page must ask for the passkey again to do: each changes who gets in, or whose
/// voice counts as the owner's.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Guarded {
    VoiceEnroll,
    VoiceDelete { id: String },
    VoiceClear,
    PasskeyRemove { id: String },
    DeviceCode,
}

/// The guarded action one unlocked page is confirming, and the one it has confirmed. Kept with the
/// page's unlocked phase, so both end when it locks or closes.
#[derive(Default)]
pub struct Confirmations {
    asked: Option<(String, Guarded)>,
    confirmed: Option<(Guarded, Instant)>,
}

impl Confirmations {
    /// Remembers which action passkey prompt `step` is for, in place of an unfinished one.
    pub fn ask(&mut self, step: String, action: Guarded) {
        self.asked = Some((step, action));
    }

    /// Gives the action that prompt `step` of this page was for, once.
    pub fn answered(&mut self, step: &str) -> Option<Guarded> {
        self.asked
            .take_if(|(asked, _)| asked == step)
            .map(|(_, action)| action)
    }

    /// Allows `action` once, for `CONFIRM_TTL`, now that the passkey was given for it.
    pub fn confirm(&mut self, action: Guarded) {
        self.confirmed = Some((action, Instant::now() + CONFIRM_TTL));
    }

    /// Uses up the confirmation of `action`; refused when there is none.
    pub fn take(&mut self, action: &Guarded) -> Result<()> {
        self.confirmed
            .take_if(|(confirmed, _)| confirmed == action)
            .filter(|(_, until)| *until > Instant::now())
            .map(|_| ())
            .context("Confirm this with your passkey first.")
    }
}

/// Whether a device may reach the agents.
#[derive(Debug, PartialEq, Eq)]
pub enum Access {
    Unlocked,
    Locked,
}

/// Refused: the address failed too often lately and must wait this long.
#[derive(Debug)]
pub struct TooSoon(pub Duration);

impl std::fmt::Display for TooSoon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Rounded up: "1 second" is never said with more than a second left.
        let secs = self.0.as_millis().div_ceil(1000).max(1) as u64;
        let wait = if secs == 1 {
            "1 second".to_string()
        } else if secs < 120 {
            format!("{secs} seconds")
        } else {
            format!("{} minutes", secs.div_ceil(60))
        };
        write!(f, "Too many tries. Wait {wait}, then try again.")
    }
}

impl std::error::Error for TooSoon {}

/// One address's failed tries in a row, and until when it must wait.
struct Tries {
    failures: u32,
    until: Instant,
}

/// The wait after `failures` failed tries in a row: 1, 1, 2, 3, 5, 8… seconds, at most `MAX_WAIT`.
fn backoff(failures: u32) -> Duration {
    let (mut a, mut b) = (1u64, 1u64);
    for _ in 1..failures {
        (a, b) = (b, a.saturating_add(b));
        if a >= MAX_WAIT.as_secs() {
            break;
        }
    }
    Duration::from_secs(a).min(MAX_WAIT)
}

/// A passkey, as the settings page lists it.
#[derive(Serialize)]
pub struct KeyInfo {
    id: String,
    name: String,
    created: u64,
    last_used: u64,
    /// Whether the asking login was made with it.
    this: bool,
}

pub struct Auth {
    path: PathBuf,
    data: Mutex<Data>,
    /// Last-seen times changed since the file was written. They change whenever a page opens,
    /// closes or goes out of sight, so they are saved every minute and at shutdown rather than each
    /// time: after a crash they are a little old, which only makes a login lock sooner.
    unsaved: AtomicBool,
    /// Open page connections per device.
    sockets: Mutex<HashMap<String, usize>>,
    /// Setup codes not yet used, as hashes, with when they stop working.
    codes: Mutex<Vec<(String, Instant)>>,
    /// Unfinished passkey prompts by id: when started, from which address, and their state.
    ceremonies: Mutex<HashMap<String, (Instant, String, Ceremony)>>,
    /// Failed tries per address.
    tries: Mutex<HashMap<String, Tries>>,
    /// Wrong setup codes from the relay since its live codes last ended.
    relay_misses: Mutex<u32>,
    /// One relying party per origin the page is opened at.
    parties: Mutex<HashMap<String, Arc<Webauthn>>>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn sha256(s: &str) -> String {
    Sha256::digest(s.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).map_err(|e| anyhow!("no randomness: {e}"))?;
    Ok(b)
}

/// A code as typed: capitals, without dashes or spaces.
fn normal_code(code: &str) -> String {
    code.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Auth {
    /// Opens `auth.json` in `dir`, or starts empty.
    pub fn open(dir: &Path) -> Self {
        let path = dir.join("auth.json");
        let mut data = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| match serde_json::from_str::<Data>(&s) {
                Ok(d) => Some(d),
                Err(e) => {
                    tracing::warn!("{} is unreadable ({e}); no passkeys", path.display());
                    None
                }
            })
            .unwrap_or_default();
        // A start locks every device: the unlock that follows also opens the connections' vault,
        // whose key was only in memory.
        for login in &mut data.device_logins {
            login.verified = 0;
        }
        Auth {
            path,
            data: Mutex::new(data),
            unsaved: AtomicBool::new(false),
            sockets: Mutex::default(),
            codes: Mutex::default(),
            ceremonies: Mutex::default(),
            tries: Mutex::default(),
            relay_misses: Mutex::default(),
            parties: Mutex::default(),
        }
    }

    fn save(&self, data: &Data) -> Result<()> {
        write_private(&self.path, &serde_json::to_vec_pretty(data)?)?;
        self.unsaved.store(false, Ordering::Relaxed);
        Ok(())
    }

    /// Writes last-seen times that changed since the file was last written.
    pub fn flush(&self) {
        if !self.unsaved.load(Ordering::Relaxed) {
            return;
        }
        let data = lock(&self.data);
        if let Err(e) = self.save(&data) {
            tracing::warn!("could not save logins: {e:#}");
        }
    }

    /// Saves last-seen times every minute, for as long as mobimux runs.
    pub async fn keep_saved(auth: Arc<Auth>) {
        let mut every = tokio::time::interval(SAVE_EVERY);
        loop {
            every.tick().await;
            let auth = auth.clone();
            let _ = tokio::task::spawn_blocking(move || auth.flush()).await;
        }
    }

    pub fn rule(&self) -> LockRule {
        lock(&self.data).lock
    }

    /// Whether this device may reach the agents now.
    pub fn access(&self, device: &str) -> Access {
        let data = lock(&self.data);
        let connected = lock(&self.sockets).get(device).is_some_and(|&n| n > 0);
        match data.device_logins.iter().find(|l| l.device == device) {
            Some(l) if data.lock.unlocked(l, connected, now()) => Access::Unlocked,
            _ => Access::Locked,
        }
    }

    /// Marks `device` as unlocked in unit tests without running a WebAuthn ceremony.
    #[cfg(test)]
    pub(crate) fn unlock_for_test(&self, device: &str) {
        let t = now();
        let mut data = lock(&self.data);
        data.device_logins.retain(|l| l.device != device);
        data.device_logins.push(Login {
            device: device.to_string(),
            key: "test-key".to_string(),
            verified: t,
            last_seen: t,
        });
    }

    /// A page of this device came into sight.
    pub fn connected(&self, device: &str) {
        *lock(&self.sockets).entry(device.to_string()).or_default() += 1;
        self.seen(device);
    }

    /// A page of this device closed or went out of sight: the time away starts now.
    pub fn disconnected(&self, device: &str) {
        {
            let mut sockets = lock(&self.sockets);
            if let Some(n) = sockets.get_mut(device) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    sockets.remove(device);
                }
            }
        }
        self.seen(device);
    }

    fn seen(&self, device: &str) {
        let mut data = lock(&self.data);
        if let Some(l) = data.device_logins.iter_mut().find(|l| l.device == device) {
            l.last_seen = now();
            self.unsaved.store(true, Ordering::Relaxed);
        }
    }

    /// Makes a one-time setup code, shown as `XXXX-XXXX`.
    pub fn new_code(&self) -> Result<String> {
        let bytes = random::<8>()?;
        let code: String = bytes
            .iter()
            .map(|b| CODE_LETTERS[*b as usize % CODE_LETTERS.len()] as char)
            .collect();
        let mut codes = lock(&self.codes);
        codes.retain(|(_, until)| *until > Instant::now());
        codes.push((sha256(&code), Instant::now() + CODE_TTL));
        // At most five at once: the oldest go.
        let extra = codes.len().saturating_sub(5);
        codes.drain(..extra);
        Ok(format!("{}-{}", &code[..4], &code[4..]))
    }

    /// Checks a setup code, by its hash; `take` uses it up.
    fn check_code(&self, hash: &str, take: bool) -> Result<()> {
        let mut codes = lock(&self.codes);
        codes.retain(|(_, until)| *until > Instant::now());
        let at = codes
            .iter()
            .position(|(h, _)| h == hash)
            .context("That code is wrong or has expired. Make a new one.")?;
        if take {
            codes.remove(at);
        }
        Ok(())
    }

    /// Runs one try from `who` (an address): refused while it must wait; a failure makes it wait
    /// longer, a success forgets its failures.
    fn attempt<T>(&self, who: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
        if let Some(t) = lock(&self.tries).get(who) {
            let left = t.until.saturating_duration_since(Instant::now());
            if !left.is_zero() {
                return Err(TooSoon(left).into());
            }
        }
        let result = f();
        let mut tries = lock(&self.tries);
        match &result {
            Ok(_) => {
                tries.remove(who);
            }
            Err(e) => {
                if tries.len() >= MAX_SOURCES && !tries.contains_key(who) {
                    tries.retain(|_, t| t.until > Instant::now());
                    if tries.len() >= MAX_SOURCES {
                        // Every slot is waiting: let the one waiting least go.
                        if let Some(k) = tries
                            .iter()
                            .min_by_key(|(_, t)| t.until)
                            .map(|(k, _)| k.clone())
                        {
                            tries.remove(&k);
                        }
                    }
                }
                let t = tries.entry(who.to_string()).or_insert(Tries {
                    failures: 0,
                    until: Instant::now(),
                });
                t.failures = t.failures.saturating_add(1);
                t.until = Instant::now() + backoff(t.failures);
                tracing::warn!(%who, failures = t.failures, "a passkey try failed: {e:#}");
            }
        }
        result
    }

    /// The relying party for the origin the page was opened at (already checked against the hosts
    /// mobimux answers to). A passkey belongs to that host name.
    fn party(&self, origin: &str) -> Result<Arc<Webauthn>> {
        if let Some(p) = lock(&self.parties).get(origin) {
            return Ok(p.clone());
        }
        let url = Url::parse(origin).context("bad origin")?;
        let host = url.host_str().context("origin without a host")?.to_string();
        let party = WebauthnBuilder::new(&host, &url)
            .and_then(|b| b.rp_name("mobimux").build())
            .map_err(|e| anyhow!("passkeys need a host name, not an address ({e})"))?;
        let party = Arc::new(party);
        lock(&self.parties).insert(origin.to_string(), party.clone());
        Ok(party)
    }

    /// Keeps a started prompt from `who`. One address keeps at most `CEREMONIES_PER_SOURCE`, so
    /// it cannot push out the owner's.
    fn remember(&self, who: &str, ceremony: Ceremony) -> Result<String> {
        let id = URL_SAFE_NO_PAD.encode(random::<16>()?);
        let mut all = lock(&self.ceremonies);
        all.retain(|_, (at, _, _)| at.elapsed() < CEREMONY_TTL);
        let oldest = |all: &HashMap<String, (Instant, String, Ceremony)>, mine: bool| {
            all.iter()
                .filter(|(_, (_, from, _))| !mine || from == who)
                .min_by_key(|(_, (at, _, _))| *at)
                .map(|(k, _)| k.clone())
        };
        while all.values().filter(|(_, from, _)| from == who).count() >= CEREMONIES_PER_SOURCE {
            let Some(k) = oldest(&all, true) else { break };
            all.remove(&k);
        }
        while all.len() >= MAX_CEREMONIES {
            let Some(k) = oldest(&all, false) else { break };
            all.remove(&k);
        }
        all.insert(id.clone(), (Instant::now(), who.to_string(), ceremony));
        Ok(id)
    }

    fn recall(&self, id: &str) -> Result<Ceremony> {
        let mut all = lock(&self.ceremonies);
        all.retain(|_, (at, _, _)| at.elapsed() < CEREMONY_TTL);
        all.remove(id)
            .map(|(_, _, c)| c)
            .context("That took too long. Try again.")
    }

    /// Starts setting up a passkey, allowed by a setup code. `relay`: the try came through the
    /// relay, where wrong codes also count towards ending every live code.
    pub fn register_start(
        &self,
        who: &str,
        origin: &str,
        code: &str,
        relay: bool,
    ) -> Result<(String, CreationChallengeResponse)> {
        let code = sha256(&normal_code(code));
        self.attempt(who, || self.check_code(&code, false))
            .inspect_err(|e| self.relay_miss(relay, e))?;
        let party = self.party(origin)?;
        let (user, exclude) = {
            let mut data = lock(&self.data);
            let user = *data.user.get_or_insert_with(Uuid::new_v4);
            let exclude = data
                .keys
                .iter()
                .map(|k| k.passkey.cred_id().clone())
                .collect();
            self.save(&data)?;
            (user, exclude)
        };
        let (options, state) = party
            .start_passkey_registration(user, "mobimux", "mobimux owner", Some(exclude))
            .map_err(|e| anyhow!("could not start: {e}"))?;
        let id = self.remember(who, Ceremony::Register(state, code))?;
        Ok((id, options))
    }

    /// Counts a wrong code from the relay; enough of them end every live code.
    fn relay_miss(&self, relay: bool, e: &anyhow::Error) {
        if !relay || e.downcast_ref::<TooSoon>().is_some() {
            return;
        }
        let mut misses = lock(&self.relay_misses);
        *misses += 1;
        if *misses >= RELAY_CODE_TRIES {
            *misses = 0;
            lock(&self.codes).clear();
            tracing::warn!(
                "{RELAY_CODE_TRIES} wrong setup codes came through the relay: every code made so far is ended"
            );
        }
    }

    /// Finishes setting up a passkey, using up its code, and logs `device` in with it.
    pub fn register_finish(
        &self,
        who: &str,
        origin: &str,
        id: &str,
        name: &str,
        credential: &RegisterPublicKeyCredential,
        device: &str,
    ) -> Result<()> {
        let passkey = self.attempt(who, || {
            let Ceremony::Register(state, code) = self.recall(id)? else {
                bail!("That was not a passkey setup.");
            };
            let passkey = self
                .party(origin)?
                .finish_passkey_registration(credential, &state)
                .map_err(|e| anyhow!("The passkey was not accepted ({e})."))?;
            // The code must still be good, and is used up now.
            self.check_code(&code, true)?;
            Ok(passkey)
        })?;
        let key = URL_SAFE_NO_PAD.encode(passkey.cred_id().as_slice());
        let name: String = name.trim().chars().take(60).collect();
        let t = now();
        let mut data = lock(&self.data);
        data.keys.push(Key {
            id: key.clone(),
            name: if name.is_empty() {
                "Passkey".into()
            } else {
                name
            },
            created: t,
            last_used: t,
            passkey,
        });
        Self::new_login(&mut data, &key, device);
        self.save(&data)?;
        *lock(&self.relay_misses) = 0;
        tracing::info!("a passkey was set up");
        Ok(())
    }

    /// Starts unlocking with any of the passkeys set up.
    pub fn login_start(
        &self,
        who: &str,
        origin: &str,
    ) -> Result<(String, RequestChallengeResponse)> {
        let keys: Vec<Passkey> = lock(&self.data)
            .keys
            .iter()
            .map(|k| k.passkey.clone())
            .collect();
        if keys.is_empty() {
            bail!("No passkey is set up yet. Run mobimux enroll on the server for a setup code.");
        }
        let (options, state) = self
            .party(origin)?
            .start_passkey_authentication(&keys)
            .map_err(|e| anyhow!("could not start: {e}"))?;
        Ok((self.remember(who, Ceremony::Login(state))?, options))
    }

    /// Finishes unlocking: `device` is logged in. Gives the passkey it was.
    pub fn login_finish(
        &self,
        who: &str,
        origin: &str,
        id: &str,
        credential: &PublicKeyCredential,
        device: &str,
    ) -> Result<String> {
        self.attempt(who, || {
            let Ceremony::Login(state) = self.recall(id)? else {
                bail!("That was not an unlock.");
            };
            let result = self
                .party(origin)?
                .finish_passkey_authentication(credential, &state)
                .map_err(|e| anyhow!("The passkey was not accepted ({e})."))?;
            let key = URL_SAFE_NO_PAD.encode(result.cred_id().as_slice());
            let mut data = lock(&self.data);
            let Some(k) = data.keys.iter_mut().find(|k| k.id == key) else {
                bail!("That passkey was removed. Set it up again with a code.");
            };
            k.passkey.update_credential(&result);
            k.last_used = now();
            Self::new_login(&mut data, &key, device);
            self.save(&data)?;
            Ok(key)
        })
    }

    /// Logs `device` in with passkey `key`, in place of its earlier login.
    fn new_login(data: &mut Data, key: &str, device: &str) {
        let t = now();
        data.device_logins
            .retain(|l| l.device != device && t.saturating_sub(l.last_seen) < LOGIN_KEEP);
        data.device_logins.push(Login {
            device: device.to_string(),
            key: key.to_string(),
            verified: t,
            last_seen: t,
        });
    }

    /// Locks a device's login now; it asks for the fingerprint again.
    pub fn lock_now(&self, device: &str) -> Result<()> {
        let mut data = lock(&self.data);
        if let Some(l) = data.device_logins.iter_mut().find(|l| l.device == device) {
            l.verified = 0;
        }
        self.save(&data)
    }

    pub fn set_rule(&self, rule: LockRule) -> Result<()> {
        let mut data = lock(&self.data);
        data.lock = rule;
        self.save(&data)
    }

    /// The passkey a device's login was made with: its id and its name (the device, as the user
    /// named it).
    pub fn key_of(&self, device: &str) -> Option<(String, String)> {
        let data = lock(&self.data);
        let login = data.device_logins.iter().find(|l| l.device == device)?;
        data.keys
            .iter()
            .find(|k| k.id == login.key)
            .map(|k| (k.id.clone(), k.name.clone()))
    }

    /// The ids of the passkeys there are.
    pub fn key_ids(&self) -> Vec<String> {
        lock(&self.data).keys.iter().map(|k| k.id.clone()).collect()
    }

    /// The passkeys, newest last, marking the one `device`'s login was made with.
    pub fn keys(&self, device: &str) -> Vec<KeyInfo> {
        let data = lock(&self.data);
        let mine = data
            .device_logins
            .iter()
            .find(|l| l.device == device)
            .map(|l| l.key.as_str());
        data.keys
            .iter()
            .map(|k| KeyInfo {
                id: k.id.clone(),
                name: k.name.clone(),
                created: k.created,
                last_used: k.last_used,
                this: mine == Some(k.id.as_str()),
            })
            .collect()
    }

    /// Removes a passkey and ends the logins made with it. The last one stays.
    pub fn remove(&self, id: &str) -> Result<()> {
        let mut data = lock(&self.data);
        if !data.keys.iter().any(|k| k.id == id) {
            bail!("No such passkey.");
        }
        if data.keys.len() == 1 {
            bail!("That is the only passkey. Add another device first, then remove this one.");
        }
        let name = data
            .keys
            .iter()
            .find(|k| k.id == id)
            .map(|k| k.name.clone());
        data.keys.retain(|k| k.id != id);
        data.device_logins.retain(|l| l.key != id);
        self.save(&data)?;
        tracing::info!(
            key = short_key(id),
            name = name.as_deref().unwrap_or(""),
            "a passkey was removed"
        );
        Ok(())
    }
}

/// A passkey's id as people compare it: its first 8 characters, as the pages show it too.
pub fn short_key(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

/// The control socket `mobimux enroll` asks the running server through, beside the state file.
pub fn control_socket(dir: &Path) -> PathBuf {
    dir.join("control.sock")
}

/// Answers `mobimux enroll` on `<state>/control.sock`: a new setup code on the first line,
/// mobimux's public key on the second, then the addresses phones open it at, one per line.
pub async fn serve_control(auth: Arc<Auth>, dir: PathBuf, key: String, urls: Vec<String>) {
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::AsyncWriteExt;
    let path = control_socket(&dir);
    let _ = std::fs::remove_file(&path);
    let listener = match tokio::net::UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!(
                "no control socket at {} ({e}); mobimux enroll will not work",
                path.display()
            );
            return;
        }
    };
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    loop {
        let Ok((mut stream, _)) = listener.accept().await else {
            continue;
        };
        let answer = match auth.new_code() {
            Ok(code) => format!(
                "{code}\n{key}\n{}",
                urls.iter().map(|u| format!("{u}\n")).collect::<String>()
            ),
            Err(e) => format!("error: {e:#}\n"),
        };
        let _ = stream.write_all(answer.as_bytes()).await;
    }
}

/// `mobimux enroll`: asks the running server for a setup code and says how to use it, with a QR
/// code of a link that opens mobimux at `url` (else at the relay or the first allowed host) with
/// the code and mobimux's key filled in. They ride in the link's fragment, which the browser never
/// sends; the key lets the phone check it reached this mobimux.
pub fn enroll(dir: &Path, url: Option<&str>) -> Result<()> {
    use std::io::Read;
    let path = control_socket(dir);
    let mut stream = std::os::unix::net::UnixStream::connect(&path)
        .with_context(|| format!("is mobimux running? (no answer at {})", path.display()))?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer)?;
    let mut lines = answer.lines();
    let code = lines.next().unwrap_or_default().trim();
    if let Some(e) = code.strip_prefix("error: ") {
        bail!("{e}");
    }
    let key = lines.next().unwrap_or_default().trim();
    let base = url
        .map(str::to_string)
        .or_else(|| lines.next().map(|u| u.trim().to_string()));
    if let Some(base) = base {
        let link = format!("{}/#/setup/{code}/{key}", base.trim_end_matches('/'));
        let qr = qrcode::QrCode::new(link.as_bytes()).context("making the QR code")?;
        let picture = qr
            .render::<qrcode::render::unicode::Dense1x2>()
            .dark_color(qrcode::render::unicode::Dense1x2::Light)
            .light_color(qrcode::render::unicode::Dense1x2::Dark)
            .build();
        println!(
            "Scan this with the phone's camera to open mobimux with the code filled in, then tap \
             Create passkey:\n\n{picture}\n{link}\n"
        );
    }
    println!(
        "Setup code: {code}\n\nOr, on the phone or computer, open mobimux, tap Set up this device \
         on the lock screen, type the code and tap Create passkey.\nThe code works once, for 10 \
         minutes."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn login(verified: u64, last_seen: u64) -> Login {
        Login {
            device: String::new(),
            key: String::new(),
            verified,
            last_seen,
        }
    }

    #[test]
    fn lock_rules() {
        let t = 1_000_000;
        let fresh = login(t - 3600, t - 3600);
        assert!(LockRule::Daily.unlocked(&fresh, false, t));
        assert!(!LockRule::Daily.unlocked(&login(t - 25 * 3600, t), true, t));
        assert!(!LockRule::Away.unlocked(&fresh, false, t));
        assert!(LockRule::Away.unlocked(&fresh, true, t));
        assert!(LockRule::Away.unlocked(&login(t - 3600, t - 600), false, t));
        assert!(!LockRule::Open.unlocked(&login(t - 3600, t - 120), false, t));
        assert!(LockRule::Open.unlocked(&login(t - 3600, t - 30), false, t));
        // Locked by hand.
        assert!(!LockRule::Away.unlocked(&login(0, t), true, t));
    }

    #[test]
    fn codes_work_once() {
        let dir = std::env::temp_dir().join(format!("mobimux-auth-test-{}", std::process::id()));
        let auth = Auth::open(&dir);
        let code = auth.new_code().unwrap();
        assert_eq!(code.len(), 9);
        let typed = sha256(&normal_code(&code.to_lowercase().replace('-', " ")));
        assert!(auth.check_code(&typed, false).is_ok());
        assert!(auth.check_code(&typed, true).is_ok());
        assert!(auth.check_code(&typed, true).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_confirmation_allows_its_own_action_once() {
        let remove = |id: &str| Guarded::PasskeyRemove { id: id.into() };
        let mut c = Confirmations::default();
        assert!(c.take(&Guarded::DeviceCode).is_err());
        // Only the prompt this page started, and only once.
        c.ask("step".into(), remove("a"));
        assert_eq!(c.answered("other"), None);
        assert_eq!(c.answered("step"), Some(remove("a")));
        assert_eq!(c.answered("step"), None);
        // Not for another passkey or action; then once for its own.
        c.confirm(remove("a"));
        assert!(c.take(&remove("b")).is_err());
        assert!(c.take(&Guarded::VoiceClear).is_err());
        assert!(c.take(&remove("a")).is_ok());
        assert!(c.take(&remove("a")).is_err());
        // Not once it is old.
        c.confirmed = Some((Guarded::VoiceEnroll, Instant::now()));
        assert!(c.take(&Guarded::VoiceEnroll).is_err());
    }

    #[test]
    fn failed_tries_wait_longer_each_time() {
        let waits: Vec<u64> = (1..=8).map(|n| backoff(n).as_secs()).collect();
        assert_eq!(waits, [1, 1, 2, 3, 5, 8, 13, 21]);
        assert_eq!(backoff(40), MAX_WAIT);
        assert_eq!(backoff(u32::MAX), MAX_WAIT);
        let dir = std::env::temp_dir().join(format!("mobimux-auth-tries-{}", std::process::id()));
        let auth = Auth::open(&dir);
        let wrong =
            || auth.register_start("1.2.3.4", "https://box.tail1.ts.net", "WRON-GCOD", false);
        assert!(wrong().unwrap_err().downcast_ref::<TooSoon>().is_none());
        // Refused at once, without checking the code, while it waits; another address is not.
        assert!(wrong().unwrap_err().downcast_ref::<TooSoon>().is_some());
        let other = auth.register_start("5.6.7.8", "https://box.tail1.ts.net", "WRON-GCOD", false);
        assert!(other.unwrap_err().downcast_ref::<TooSoon>().is_none());
        assert_eq!(lock(&auth.tries)["1.2.3.4"].failures, 1);
        // A good code works once the wait is over, and forgets the failures.
        lock(&auth.tries).get_mut("1.2.3.4").unwrap().until = Instant::now();
        let code = auth.new_code().unwrap();
        assert!(
            auth.register_start("1.2.3.4", "https://box.tail1.ts.net", &code, false)
                .is_ok()
        );
        assert!(!lock(&auth.tries).contains_key("1.2.3.4"));
        assert!(
            TooSoon(Duration::from_secs(300))
                .to_string()
                .contains("5 minutes")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn one_address_cannot_push_out_anothers_prompts() {
        let dir = std::env::temp_dir().join(format!("mobimux-auth-cer-{}", std::process::id()));
        let auth = Auth::open(&dir);
        let code = auth.new_code().unwrap();
        let mine = auth
            .register_start("me", "https://box.tail1.ts.net", &code, false)
            .unwrap()
            .0;
        for _ in 0..(MAX_CEREMONIES * 2) {
            let code = auth.new_code().unwrap();
            auth.register_start("them", "https://box.tail1.ts.net", &code, false)
                .unwrap();
        }
        let all = lock(&auth.ceremonies);
        assert!(all.contains_key(&mine));
        assert_eq!(
            all.values().filter(|(_, from, _)| from == "them").count(),
            CEREMONIES_PER_SOURCE
        );
        drop(all);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn locked_until_a_passkey_is_set_up() {
        let dir = std::env::temp_dir().join(format!("mobimux-auth-locked-{}", std::process::id()));
        let auth = Auth::open(&dir);
        assert_eq!(auth.access("anything"), Access::Locked);
        assert!(auth.login_start("me", "https://box.tail1.ts.net").is_err());
        assert!(auth.party("http://127.0.0.1:7820").is_err());
        assert!(auth.party("https://box.tail1.ts.net:8443").is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_start_locks_every_device() {
        let dir = std::env::temp_dir().join(format!("mobimux-auth-start-{}", std::process::id()));
        let auth = Auth::open(&dir);
        let unlocked = |auth: &Auth| {
            let data = lock(&auth.data);
            let login = &data.device_logins[0];
            data.lock.unlocked(login, true, now())
        };
        lock(&auth.data).device_logins.push(login(now(), now()));
        assert!(unlocked(&auth));
        auth.save(&lock(&auth.data)).unwrap();
        assert!(!unlocked(&Auth::open(&dir)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn last_seen_is_saved_by_flush_not_each_time() {
        let dir = std::env::temp_dir().join(format!("mobimux-auth-seen-{}", std::process::id()));
        let auth = Auth::open(&dir);
        lock(&auth.data).device_logins.push(login(1, 1));
        auth.connected("");
        assert!(!auth.path.exists());
        auth.flush();
        let saved: Data =
            serde_json::from_str(&std::fs::read_to_string(&auth.path).unwrap()).unwrap();
        assert!(saved.device_logins[0].last_seen > 1);
        assert!(!auth.unsaved.load(Ordering::Relaxed));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wrong_codes_through_the_relay_end_every_code() {
        let dir = std::env::temp_dir().join(format!("mobimux-auth-relay-{}", std::process::id()));
        let auth = Auth::open(&dir);
        let code = auth.new_code().unwrap();
        for i in 0..RELAY_CODE_TRIES {
            // A new address each time: the per-address waits do not stop this.
            let who = format!("10.0.0.{i}");
            assert!(
                auth.register_start(&who, "https://relay.example", "WRON-GCOD", true)
                    .is_err()
            );
        }
        let late = auth.register_start("10.0.1.1", "https://relay.example", &code, true);
        assert!(
            late.unwrap_err()
                .to_string()
                .contains("wrong or has expired")
        );
        // Not counted from the tailnet.
        let code = auth.new_code().unwrap();
        for i in 0..RELAY_CODE_TRIES {
            let who = format!("100.64.0.{i}");
            assert!(
                auth.register_start(&who, "https://box.tail1.ts.net", "WRON-GCOD", false)
                    .is_err()
            );
        }
        assert!(
            auth.register_start("100.64.1.1", "https://box.tail1.ts.net", &code, false)
                .is_ok()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
