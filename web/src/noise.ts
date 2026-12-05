// The page's end of the secure channel to mobimux (see RELAY.md): Noise_IK_25519_AESGCM_SHA256,
// the initiator's side, on WebCrypto, so the device's private key is used without ever being
// readable. mobimux's end is src/secure.rs; noise.vector.json holds both to the same bytes.
// Used by the page and the service worker alike: nothing here touches the DOM.

export type Bytes = Uint8Array<ArrayBuffer>;

const NAME = "Noise_IK_25519_AESGCM_SHA256";
/** The largest Noise message, and the plaintext one carries. */
const NOISE_MAX = 65535;
const PIECE = NOISE_MAX - 16;

/** A sealed message's plaintext starts with what it holds. */
export const JSON_KIND = 0x4a; // "J"
export const BYTES_KIND = 0x42; // "B"

const subtle = crypto.subtle;
const EMPTY: Bytes = new Uint8Array(0);

function concat(...parts: Uint8Array[]): Bytes {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const p of parts) {
    out.set(p, at);
    at += p.length;
  }
  return out;
}

async function sha256(...parts: Uint8Array[]): Promise<Bytes> {
  return new Uint8Array(await subtle.digest("SHA-256", concat(...parts)));
}

async function hmac(key: Bytes, ...data: Uint8Array[]): Promise<Bytes> {
  const k = await subtle.importKey("raw", key, { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  return new Uint8Array(await subtle.sign("HMAC", k, concat(...data)));
}

/** Noise's HKDF with two outputs. */
async function hkdf(ck: Bytes, ikm: Bytes): Promise<[Bytes, Bytes]> {
  const temp = await hmac(ck, ikm);
  const one = await hmac(temp, new Uint8Array([1]));
  return [one, await hmac(temp, one, new Uint8Array([2]))];
}

/** X25519 between our private key and their public key. */
async function dh(mine: CryptoKey, theirs: Bytes): Promise<Bytes> {
  const pub = await subtle.importKey("raw", theirs, { name: "X25519" }, true, []);
  return new Uint8Array(await subtle.deriveBits({ name: "X25519", public: pub }, mine, 256));
}

/** A key pair for the device or a handshake; the private half never leaves WebCrypto. */
export function newKeyPair(): Promise<CryptoKeyPair> {
  return subtle.generateKey({ name: "X25519" }, false, ["deriveBits"]) as Promise<CryptoKeyPair>;
}

export async function publicBytes(pair: CryptoKeyPair): Promise<Bytes> {
  return new Uint8Array(await subtle.exportKey("raw", pair.publicKey));
}

/** One direction's key and message counter. */
class Cipher {
  private n = 0;
  constructor(private key: CryptoKey) {}

  static async of(raw: Bytes): Promise<Cipher> {
    return new Cipher(await subtle.importKey("raw", raw, { name: "AES-GCM" }, false, ["encrypt", "decrypt"]));
  }

  private nonce(): Bytes {
    const iv = new Uint8Array(12);
    new DataView(iv.buffer).setBigUint64(4, BigInt(this.n++));
    return iv;
  }

  async encrypt(ad: Bytes, plain: Bytes): Promise<Bytes> {
    const iv = this.nonce();
    return new Uint8Array(await subtle.encrypt({ name: "AES-GCM", iv, additionalData: ad, tagLength: 128 }, this.key, plain));
  }

  async decrypt(ad: Bytes, sealed: Bytes): Promise<Bytes> {
    const iv = this.nonce();
    return new Uint8Array(await subtle.decrypt({ name: "AES-GCM", iv, additionalData: ad, tagLength: 128 }, this.key, sealed));
  }
}

/** The handshake's running hash and chaining key. */
class Symmetric {
  ck: Bytes;
  h: Bytes;
  cipher: Cipher | null = null;

  constructor() {
    const name = new TextEncoder().encode(NAME);
    this.h = new Uint8Array(32);
    this.h.set(name);
    this.ck = this.h.slice();
  }

  async mixHash(data: Bytes) {
    this.h = await sha256(this.h, data);
  }

  async mixKey(ikm: Bytes) {
    const [ck, key] = await hkdf(this.ck, ikm);
    this.ck = ck;
    this.cipher = await Cipher.of(key);
  }

  async encryptAndHash(plain: Bytes): Promise<Bytes> {
    const out = this.cipher ? await this.cipher.encrypt(this.h, plain) : plain;
    await this.mixHash(out);
    return out;
  }

  async decryptAndHash(sealed: Bytes): Promise<Bytes> {
    const out = this.cipher ? await this.cipher.decrypt(this.h, sealed) : sealed;
    await this.mixHash(sealed);
    return out;
  }
}

/** The first message of a handshake, and how to finish it with mobimux's answer. */
interface Started {
  msg1: Bytes;
  finish(msg2: Bytes): Promise<{ payload: Bytes; channel: Channel }>;
}

/** Starts a handshake as `device` (with its public half) with the server whose key is `server`,
 * carrying `payload`. `ephemeral` is for tests only. */
export async function start(device: CryptoKeyPair, devicePublic: Bytes, server: Bytes, payload: Bytes, ephemeral?: CryptoKeyPair): Promise<Started> {
  const s = new Symmetric();
  await s.mixHash(EMPTY); // the prologue
  await s.mixHash(server); // the responder's key, known beforehand
  const e = ephemeral ?? (await newKeyPair());
  const ePub = await publicBytes(e);
  await s.mixHash(ePub);
  await s.mixKey(await dh(e.privateKey, server)); // es
  const sealedStatic = await s.encryptAndHash(devicePublic);
  await s.mixKey(await dh(device.privateKey, server)); // ss
  const sealedPayload = await s.encryptAndHash(payload);
  return {
    msg1: concat(ePub, sealedStatic, sealedPayload),
    async finish(msg2: Bytes) {
      if (msg2.length < 48) throw new Error("A short handshake answer");
      const re = msg2.slice(0, 32);
      await s.mixHash(re);
      await s.mixKey(await dh(e.privateKey, re)); // ee
      await s.mixKey(await dh(device.privateKey, re)); // se
      const answer = await s.decryptAndHash(msg2.slice(32));
      const [toServer, fromServer] = await hkdf(s.ck, EMPTY);
      return { payload: answer, channel: new Channel(await Cipher.of(toServer), await Cipher.of(fromServer)) };
    },
  };
}

/** An open channel. Messages are sealed and opened strictly in turn: each one's counter is its
 * place in the stream. */
export class Channel {
  private sending: Promise<unknown> = Promise.resolve();
  private reading: Promise<unknown> = Promise.resolve();

  constructor(
    private out: Cipher,
    private in_: Cipher,
  ) {}

  /** Seals one message: its kind and body, in as many Noise messages as it takes, each after its
   * length (two bytes, big-endian). */
  seal(kind: number, body: Uint8Array): Promise<Bytes> {
    const plain = concat(new Uint8Array([kind]), body);
    const done = this.sending.then(async () => {
      const parts: Uint8Array[] = [];
      for (let at = 0; at < plain.length; at += PIECE) {
        const sealed = await this.out.encrypt(EMPTY, plain.slice(at, at + PIECE));
        const len = new Uint8Array(2);
        new DataView(len.buffer).setUint16(0, sealed.length);
        parts.push(len, sealed);
      }
      return concat(...parts);
    });
    this.sending = done.catch(() => {});
    return done;
  }

  /** Opens one sealed message. */
  open(sealed: Uint8Array): Promise<{ kind: number; body: Bytes }> {
    const done = this.reading.then(async () => {
      const parts: Uint8Array[] = [];
      const view = new DataView(sealed.buffer, sealed.byteOffset, sealed.byteLength);
      let at = 0;
      while (at < sealed.length) {
        if (at + 2 > sealed.length) throw new Error("A cut message");
        const len = view.getUint16(at);
        if (at + 2 + len > sealed.length) throw new Error("A cut message");
        parts.push(await this.in_.decrypt(EMPTY, sealed.slice(at + 2, at + 2 + len)));
        at += 2 + len;
      }
      const plain = concat(...parts);
      if (!plain.length) throw new Error("An empty message");
      return { kind: plain[0], body: plain.slice(1) };
    });
    this.reading = done.catch(() => {});
    return done;
  }
}
