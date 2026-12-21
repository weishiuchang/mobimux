//! The vault: the gateway's secrets (OAuth clients' secrets, refresh tokens), each sealed under one
//! data key that only the owner's passkeys release. The data key is kept wrapped once per passkey,
//! under a key derived from that passkey's PRF output (WebAuthn's `prf` extension, which the page
//! asks for with every unlock). It is in memory only from the first unlock after mobimux starts.
//!
//! Kept in `vault.json` in the state folder (0600): only ciphertext. A copy of the file without a
//! passkey opens nothing.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use aws_lc_rs::hkdf::{HKDF_SHA256, KeyType, Salt};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::store::write_private;

/// The salt the page gives the passkey (`prf.eval.first`), and the HKDF salt here: one version of
/// the vault's key derivation.
pub const PRF_SALT: &str = "mobimux vault v1";

/// The shortest PRF output taken: WebAuthn gives 32 bytes.
const PRF_MIN: usize = 32;

/// Something sealed with AES-256-GCM: its random nonce and the ciphertext with its tag, base64url.
#[derive(Clone, Serialize, Deserialize)]
struct Sealed {
    nonce: String,
    data: String,
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    /// The data key, wrapped once per passkey, by passkey id (as `auth.json` names them).
    #[serde(default)]
    wraps: BTreeMap<String, Sealed>,
    /// Each secret, sealed under the data key, by its id.
    #[serde(default)]
    records: BTreeMap<String, Sealed>,
}

/// Whether the vault can be used now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// No passkey wraps a data key yet: the first PRF output makes one.
    Missing,
    /// Wrapped, and not unlocked since mobimux started.
    Locked,
    Open,
}

/// What a passkey's PRF output did.
#[derive(Debug, PartialEq, Eq)]
pub enum Offered {
    /// It made the vault: the first passkey to wrap a data key.
    Created,
    /// It unlocked the vault.
    Opened,
    /// The vault was open, and now this passkey wraps its key too.
    Added,
    /// Nothing to do: the vault is open and this passkey already wraps its key.
    Known,
    /// The vault is locked and this passkey wraps no key: another passkey must open it.
    NotWrapped,
    /// There is no vault, and it was not asked to make one.
    NoVault,
}

pub struct Vault {
    path: PathBuf,
    file: File,
    key: Option<Zeroizing<[u8; 32]>>,
    /// Why the file could not be read: it is then never opened nor written, until moved away.
    unreadable: Option<String>,
}

struct Len32;

impl KeyType for Len32 {
    fn len(&self) -> usize {
        32
    }
}

/// The key that wraps the data key for one passkey, from its PRF output.
fn wrapping_key(passkey: &str, prf: &[u8]) -> Result<Zeroizing<[u8; 32]>> {
    if prf.len() < PRF_MIN {
        bail!("the passkey's secret is too short");
    }
    let prk = Salt::new(HKDF_SHA256, PRF_SALT.as_bytes()).extract(prf);
    let info = [b"wrap:".as_slice(), passkey.as_bytes()];
    let okm = prk
        .expand(&info, Len32)
        .map_err(|_| anyhow!("deriving the wrapping key"))?;
    let mut out = Zeroizing::new([0u8; 32]);
    okm.fill(out.as_mut())
        .map_err(|_| anyhow!("deriving the wrapping key"))?;
    Ok(out)
}

fn aead(key: &[u8; 32]) -> Result<LessSafeKey> {
    let unbound = UnboundKey::new(&AES_256_GCM, key).map_err(|_| anyhow!("bad key"))?;
    Ok(LessSafeKey::new(unbound))
}

fn seal(key: &[u8; 32], aad: &str, plain: &[u8]) -> Result<Sealed> {
    let mut nonce = [0u8; NONCE_LEN];
    getrandom::fill(&mut nonce).map_err(|e| anyhow!("no randomness: {e}"))?;
    let mut buf = plain.to_vec();
    aead(key)?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(aad.as_bytes()),
            &mut buf,
        )
        .map_err(|_| anyhow!("sealing failed"))?;
    Ok(Sealed {
        nonce: URL_SAFE_NO_PAD.encode(nonce),
        data: URL_SAFE_NO_PAD.encode(&buf),
    })
}

fn unseal(key: &[u8; 32], aad: &str, sealed: &Sealed) -> Result<Zeroizing<Vec<u8>>> {
    let nonce: [u8; NONCE_LEN] = URL_SAFE_NO_PAD
        .decode(&sealed.nonce)
        .ok()
        .and_then(|n| n.try_into().ok())
        .context("a bad nonce")?;
    let mut buf = Zeroizing::new(URL_SAFE_NO_PAD.decode(&sealed.data).context("bad data")?);
    let plain_len = aead(key)?
        .open_in_place(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(aad.as_bytes()),
            buf.as_mut_slice(),
        )
        .map_err(|_| anyhow!("does not open with this key"))?
        .len();
    buf.truncate(plain_len);
    Ok(buf)
}

impl Vault {
    /// Opens `vault.json` in `dir`, locked; or an empty vault when there is none.
    pub fn open(dir: &Path) -> Self {
        let path = dir.join("vault.json");
        let mut unreadable = None;
        let file = match std::fs::read_to_string(&path) {
            Ok(s) => serde_json::from_str(&s).unwrap_or_else(|e| {
                tracing::warn!("{} is unreadable ({e})", path.display());
                unreadable = Some(format!(
                    "{} could not be read ({e}), so it is left alone: move it away to start again",
                    path.display()
                ));
                File::default()
            }),
            Err(_) => File::default(),
        };
        Vault {
            path,
            file,
            key: None,
            unreadable,
        }
    }

    pub fn status(&self) -> Status {
        if self.key.is_some() {
            Status::Open
        } else if self.file.wraps.is_empty() && self.unreadable.is_none() {
            Status::Missing
        } else {
            Status::Locked
        }
    }

    /// The passkeys that wrap the data key.
    pub fn passkeys(&self) -> Vec<String> {
        self.file.wraps.keys().cloned().collect()
    }

    fn save(&self) -> Result<()> {
        if let Some(why) = &self.unreadable {
            bail!("{why}");
        }
        write_private(&self.path, &serde_json::to_vec_pretty(&self.file)?)
    }

    /// Takes one passkey's PRF output, given with a successful unlock by that passkey. `create`:
    /// make the vault when there is none (when adding a first connection), rather than leave it.
    pub fn offer(&mut self, passkey: &str, prf: &[u8], create: bool) -> Result<Offered> {
        if let Some(why) = &self.unreadable {
            bail!("{why}");
        }
        let wrap = wrapping_key(passkey, prf)?;
        let aad = format!("wrap:{passkey}");
        if let Some(key) = &self.key {
            if self.file.wraps.contains_key(passkey) {
                return Ok(Offered::Known);
            }
            let sealed = seal(&wrap, &aad, key.as_ref())?;
            self.file.wraps.insert(passkey.to_string(), sealed);
            self.save()?;
            return Ok(Offered::Added);
        }
        if self.file.wraps.is_empty() {
            if !create {
                return Ok(Offered::NoVault);
            }
            let mut key = Zeroizing::new([0u8; 32]);
            getrandom::fill(key.as_mut()).map_err(|e| anyhow!("no randomness: {e}"))?;
            let sealed = seal(&wrap, &aad, key.as_ref())?;
            self.file.wraps.insert(passkey.to_string(), sealed);
            // Records sealed under a key no passkey wraps any more could never open again.
            self.file.records.clear();
            self.save()?;
            self.key = Some(key);
            return Ok(Offered::Created);
        }
        let Some(sealed) = self.file.wraps.get(passkey) else {
            return Ok(Offered::NotWrapped);
        };
        let plain = unseal(&wrap, &aad, sealed)
            .context("that passkey's secret did not open the connections' vault")?;
        let key: [u8; 32] = plain
            .as_slice()
            .try_into()
            .context("the vault's key is damaged")?;
        self.key = Some(Zeroizing::new(key));
        Ok(Offered::Opened)
    }

    fn open_key(&self) -> Result<&[u8; 32]> {
        self.key
            .as_deref()
            .context("the connections' vault is locked: unlock mobimux with a passkey")
    }

    /// Seals `secret` as record `id`, replacing what was there.
    pub fn put(&mut self, id: &str, secret: &[u8]) -> Result<()> {
        let sealed = seal(self.open_key()?, &format!("record:{id}"), secret)?;
        self.file.records.insert(id.to_string(), sealed);
        self.save()
    }

    /// Record `id`, opened; None when there is none.
    pub fn get(&self, id: &str) -> Result<Option<Zeroizing<Vec<u8>>>> {
        let key = self.open_key()?;
        self.file
            .records
            .get(id)
            .map(|s| unseal(key, &format!("record:{id}"), s))
            .transpose()
    }

    /// Removes record `id`; works locked too.
    pub fn remove(&mut self, id: &str) -> Result<()> {
        if self.file.records.remove(id).is_some() {
            self.save()?;
        }
        Ok(())
    }

    /// Whether removing this passkey would leave no passkey to open the secrets with.
    pub fn needs(&self, passkey: &str) -> bool {
        !self.file.records.is_empty()
            && self.file.wraps.len() == 1
            && self.file.wraps.contains_key(passkey)
    }

    /// The passkey is gone: its wrapping goes too.
    pub fn forget_passkey(&mut self, passkey: &str) -> Result<()> {
        if self.file.wraps.remove(passkey).is_some() {
            if self.file.wraps.is_empty() {
                self.file.records.clear();
                self.key = None;
            }
            self.save()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("mobimux-test-vault-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn a_passkey_makes_opens_and_shares_the_vault() {
        let d = dir("share");
        let a = [7u8; 32];
        let b = [9u8; 32];
        let mut v = Vault::open(&d);
        assert_eq!(v.status(), Status::Missing);
        assert!(v.put("x", b"secret").is_err());
        // An unlock alone makes none; adding a connection (`create = true`) does.
        assert_eq!(v.offer("A", &a, false).unwrap(), Offered::NoVault);
        assert!(!d.join("vault.json").exists());
        assert_eq!(v.offer("A", &a, true).unwrap(), Offered::Created);
        v.put("x", b"secret").unwrap();
        assert_eq!(v.offer("A", &a, true).unwrap(), Offered::Known);
        assert_eq!(v.offer("B", &b, true).unwrap(), Offered::Added);
        // Nothing in the clear on disk.
        let raw = std::fs::read_to_string(d.join("vault.json")).unwrap();
        assert!(!raw.contains("secret"));
        // After a restart: locked until a passkey that wraps the key offers its secret.
        let mut v = Vault::open(&d);
        assert_eq!(v.status(), Status::Locked);
        assert!(v.get("x").is_err());
        assert_eq!(v.offer("C", &a, true).unwrap(), Offered::NotWrapped);
        assert!(v.offer("A", &b, true).is_err(), "another passkey's secret");
        assert_eq!(v.offer("B", &b, true).unwrap(), Offered::Opened);
        assert_eq!(v.get("x").unwrap().unwrap().as_slice(), b"secret");
        assert!(v.get("y").unwrap().is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_record_does_not_open_under_another_name() {
        let d = dir("swap");
        let mut v = Vault::open(&d);
        v.offer("A", &[1u8; 32], true).unwrap();
        v.put("x", b"one").unwrap();
        let moved = v.file.records["x"].clone();
        v.file.records.insert("y".into(), moved);
        assert!(v.get("y").is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_last_passkey_with_secrets_is_needed() {
        let d = dir("last");
        let mut v = Vault::open(&d);
        v.offer("A", &[1u8; 32], true).unwrap();
        assert!(!v.needs("A"), "no secrets yet");
        v.put("x", b"one").unwrap();
        assert!(v.needs("A"));
        v.offer("B", &[2u8; 32], true).unwrap();
        assert!(!v.needs("A"));
        v.forget_passkey("A").unwrap();
        assert_eq!(v.passkeys(), ["B"]);
        v.forget_passkey("B").unwrap();
        assert_eq!(v.status(), Status::Missing);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn short_secrets_are_refused() {
        let d = dir("short");
        let mut v = Vault::open(&d);
        assert!(v.offer("A", &[1u8; 16], true).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn an_unreadable_file_is_never_overwritten() {
        let d = dir("bad");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("vault.json"), "{not json").unwrap();
        let mut v = Vault::open(&d);
        assert_eq!(v.status(), Status::Locked);
        let why = v.offer("A", &[1u8; 32], true).unwrap_err().to_string();
        assert!(why.contains("could not be read"), "{why}");
        assert!(v.put("x", b"y").is_err());
        v.forget_passkey("A").unwrap();
        assert!(v.save().is_err());
        assert_eq!(
            std::fs::read_to_string(d.join("vault.json")).unwrap(),
            "{not json"
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}
