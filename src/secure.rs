//! The end-to-end channel between a page and mobimux, whatever carries it (see RELAY.md): a Noise
//! `IK` handshake in which the page proves its device key and reaches mobimux's identity key, then
//! sealed messages both ways. mobimux's side; the page's is `web/src/noise.ts`.

use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

/// The Noise protocol, the same in `web/src/noise.ts`: X25519, AES-256-GCM and SHA-256 are what
/// WebCrypto offers.
const PATTERN: &str = "Noise_IK_25519_AESGCM_SHA256";

/// The largest Noise message, and the plaintext one carries.
const NOISE_MAX: usize = 65_535;
const PIECE: usize = NOISE_MAX - 16;

/// A sealed message's plaintext starts with what it holds.
pub const JSON: u8 = b'J';
pub const BYTES: u8 = b'B';

/// mobimux's own key pair, in `<state>/identity.key` (0600).
pub struct Identity {
    private: Vec<u8>,
    public: Vec<u8>,
}

impl Identity {
    /// Reads the key, or makes one on first start.
    pub fn open(dir: &Path) -> Result<Self> {
        let path = dir.join("identity.key");
        if let Ok(text) = std::fs::read_to_string(&path) {
            let private = URL_SAFE_NO_PAD
                .decode(text.trim())
                .ok()
                .filter(|k| k.len() == 32)
                .with_context(|| format!("{} is not a key", path.display()))?;
            return Self::from_private(private);
        }
        let pair = builder()?
            .generate_keypair()
            .map_err(|e| anyhow!("making a key: {e}"))?;
        crate::store::write_private(&path, URL_SAFE_NO_PAD.encode(&pair.private).as_bytes())?;
        tracing::info!("made mobimux's identity key in {}", path.display());
        Self::from_private(pair.private)
    }

    fn from_private(private: Vec<u8>) -> Result<Self> {
        let secret: [u8; 32] = private
            .as_slice()
            .try_into()
            .map_err(|_| anyhow!("a key is 32 bytes"))?;
        let public = curve25519_dalek::MontgomeryPoint::mul_base_clamped(secret)
            .to_bytes()
            .to_vec();
        Ok(Identity { private, public })
    }

    /// The public key as pages pin it: base64url.
    pub fn public_text(&self) -> String {
        URL_SAFE_NO_PAD.encode(&self.public)
    }
}

fn builder() -> Result<snow::Builder<'static>> {
    Ok(snow::Builder::new(
        PATTERN.parse().map_err(|e| anyhow!("{e}"))?,
    ))
}

/// A handshake's first message, read: the device calling and what it asks for.
pub struct Opened {
    pub device: [u8; 32],
    pub payload: Vec<u8>,
    state: snow::HandshakeState,
}

/// Reads a page's first message. Fails when it was not sealed for this identity.
pub fn accept(id: &Identity, msg1: &[u8]) -> Result<Opened> {
    accept_with(builder()?.local_private_key(&id.private)?, msg1)
}

fn accept_with(b: snow::Builder<'_>, msg1: &[u8]) -> Result<Opened> {
    let mut state = b.build_responder()?;
    let mut payload = vec![0u8; msg1.len()];
    let n = state
        .read_message(msg1, &mut payload)
        .map_err(|e| anyhow!("not a handshake for this mobimux: {e}"))?;
    payload.truncate(n);
    let device: [u8; 32] = state
        .get_remote_static()
        .and_then(|k| k.try_into().ok())
        .context("no device key")?;
    Ok(Opened {
        device,
        payload,
        state,
    })
}

impl Opened {
    /// Answers with `payload`; the channel is open from then on.
    pub fn reply(mut self, payload: &[u8]) -> Result<(Vec<u8>, Channel)> {
        if payload.len() > PIECE - 64 {
            bail!("a handshake answer is at most {} bytes", PIECE - 64);
        }
        let mut msg2 = vec![0u8; payload.len() + 96];
        let n = self.state.write_message(payload, &mut msg2)?;
        msg2.truncate(n);
        let transport = self.state.into_transport_mode()?;
        Ok((msg2, Channel { transport }))
    }
}

/// An open channel: seals messages to the page and opens the page's.
pub struct Channel {
    transport: snow::TransportState,
}

impl Channel {
    /// Seals one message: `kind` (`JSON` or `BYTES`) and its body, in as many Noise messages as it
    /// takes, each after its length (`u16`, big-endian).
    pub fn seal(&mut self, kind: u8, body: &[u8]) -> Result<Vec<u8>> {
        let mut plain = Vec::with_capacity(body.len() + 1);
        plain.push(kind);
        plain.extend_from_slice(body);
        let mut out = Vec::with_capacity(plain.len() + plain.len() / PIECE * 18 + 18);
        let mut buf = vec![0u8; NOISE_MAX];
        for piece in plain.chunks(PIECE) {
            let n = self.transport.write_message(piece, &mut buf)?;
            out.extend_from_slice(&(n as u16).to_be_bytes());
            out.extend_from_slice(&buf[..n]);
        }
        Ok(out)
    }

    /// Opens one sealed message: its kind and body.
    pub fn open(&mut self, sealed: &[u8]) -> Result<(u8, Vec<u8>)> {
        let mut plain = Vec::with_capacity(sealed.len());
        let mut buf = vec![0u8; NOISE_MAX];
        let mut rest = sealed;
        while !rest.is_empty() {
            let [hi, lo, tail @ ..] = rest else {
                bail!("a cut message");
            };
            let len = u16::from_be_bytes([*hi, *lo]) as usize;
            if tail.len() < len {
                bail!("a cut message");
            }
            let n = self
                .transport
                .read_message(&tail[..len], &mut buf)
                .map_err(|e| anyhow!("a message that does not open: {e}"))?;
            plain.extend_from_slice(&buf[..n]);
            rest = &tail[len..];
        }
        let Some((&kind, body)) = plain.split_first() else {
            bail!("an empty message");
        };
        Ok((kind, body.to_vec()))
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A page's first handshake message to `server`, as device key `device`, asking for `first`.
    pub fn initiator(
        server: &Identity,
        device: &[u8; 32],
        first: &serde_json::Value,
    ) -> (Vec<u8>, snow::HandshakeState) {
        let mut state = builder()
            .unwrap()
            .local_private_key(device)
            .unwrap()
            .remote_public_key(&server.public)
            .unwrap()
            .build_initiator()
            .unwrap();
        let mut msg1 = vec![0u8; 4096];
        let n = state
            .write_message(first.to_string().as_bytes(), &mut msg1)
            .unwrap();
        msg1.truncate(n);
        (msg1, state)
    }

    /// The name the server knows device key `private` by.
    pub fn device_of(private: &[u8; 32]) -> String {
        use base64::Engine;
        let public = curve25519_dalek::MontgomeryPoint::mul_base_clamped(*private);
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(public.as_bytes())
    }

    /// The page's end of a handshake, finished with mobimux's answer: its payload and the channel.
    pub fn finish(mut state: snow::HandshakeState, msg2: &[u8]) -> (serde_json::Value, Channel) {
        let mut buf = vec![0u8; 65_535];
        let n = state.read_message(msg2, &mut buf).unwrap();
        let payload = serde_json::from_slice(&buf[..n]).unwrap();
        let transport = state.into_transport_mode().unwrap();
        (payload, Channel { transport })
    }

    /// The handshake and first messages with fixed keys, which `web/src/noise.test.ts` must also
    /// produce byte for byte.
    #[derive(serde::Deserialize)]
    struct Vector {
        device_private: String,
        device_ephemeral: String,
        server_private: String,
        server_ephemeral: String,
        payload1: String,
        payload2: String,
        msg1: String,
        msg2: String,
        /// A page message (`J` + text) after the handshake, and mobimux's answer.
        page_text: String,
        page_sealed: String,
        server_text: String,
        server_sealed: String,
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn matches_the_pages_vector() {
        let v: Vector = serde_json::from_str(include_str!("../web/src/noise.vector.json")).unwrap();
        let server = Identity::from_private(hex(&v.server_private)).unwrap();
        // The page's side, with snow, from the same fixed keys.
        let mut page = builder()
            .unwrap()
            .local_private_key(&hex(&v.device_private))
            .unwrap()
            .remote_public_key(&server.public)
            .unwrap()
            .fixed_ephemeral_key_for_testing_only(&hex(&v.device_ephemeral))
            .build_initiator()
            .unwrap();
        let mut msg1 = vec![0u8; 1024];
        let n = page
            .write_message(v.payload1.as_bytes(), &mut msg1)
            .unwrap();
        msg1.truncate(n);
        assert_eq!(msg1, hex(&v.msg1), "message 1");

        let server_e = hex(&v.server_ephemeral);
        let b = builder()
            .unwrap()
            .local_private_key(&server.private)
            .unwrap()
            .fixed_ephemeral_key_for_testing_only(&server_e);
        let opened = accept_with(b, &msg1).unwrap();
        assert_eq!(opened.payload, v.payload1.as_bytes());
        let device_public = Identity::from_private(hex(&v.device_private))
            .unwrap()
            .public;
        assert_eq!(opened.device.to_vec(), device_public);
        let (msg2, mut chan) = opened.reply(v.payload2.as_bytes()).unwrap();
        assert_eq!(msg2, hex(&v.msg2), "message 2");

        let mut buf = vec![0u8; 1024];
        let n = page.read_message(&msg2, &mut buf).unwrap();
        assert_eq!(&buf[..n], v.payload2.as_bytes());
        let mut page = Channel {
            transport: page.into_transport_mode().unwrap(),
        };
        let sealed = page.seal(JSON, v.page_text.as_bytes()).unwrap();
        assert_eq!(sealed, hex(&v.page_sealed), "page's message");
        assert_eq!(
            chan.open(&sealed).unwrap(),
            (JSON, v.page_text.as_bytes().to_vec())
        );
        let sealed = chan.seal(JSON, v.server_text.as_bytes()).unwrap();
        assert_eq!(sealed, hex(&v.server_sealed), "mobimux's message");
    }

    #[test]
    fn long_messages_go_in_pieces_and_tampering_is_caught() {
        let server = Identity::from_private(vec![7u8; 32]).unwrap();
        let mut page = builder()
            .unwrap()
            .local_private_key(&[9u8; 32])
            .unwrap()
            .remote_public_key(&server.public)
            .unwrap()
            .build_initiator()
            .unwrap();
        let mut msg1 = vec![0u8; 1024];
        let n = page.write_message(b"{}", &mut msg1).unwrap();
        let (msg2, mut chan) = accept(&server, &msg1[..n]).unwrap().reply(b"{}").unwrap();
        page.read_message(&msg2, &mut [0u8; 1024]).unwrap();
        let mut page = Channel {
            transport: page.into_transport_mode().unwrap(),
        };
        let big: Vec<u8> = (0..200_000u32).map(|i| i as u8).collect();
        let sealed = chan.seal(BYTES, &big).unwrap();
        assert_eq!(page.open(&sealed).unwrap(), (BYTES, big));
        let mut bad = chan.seal(JSON, b"hello").unwrap();
        let last = bad.len() - 1;
        bad[last] ^= 1;
        assert!(page.open(&bad).is_err());
        // Another identity cannot read a page's first message.
        let other = Identity::from_private(vec![8u8; 32]).unwrap();
        let mut page2 = builder()
            .unwrap()
            .local_private_key(&[9u8; 32])
            .unwrap()
            .remote_public_key(&server.public)
            .unwrap()
            .build_initiator()
            .unwrap();
        let n = page2.write_message(b"{}", &mut msg1).unwrap();
        assert!(accept(&other, &msg1[..n]).is_err());
    }
}
