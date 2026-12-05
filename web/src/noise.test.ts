// Holds noise.ts to the bytes mobimux's snow produces (src/secure.rs's tests check the same file).
// Run with `npm test`.
import { strict as assert } from "node:assert";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { type Bytes, Channel, JSON_KIND, start } from "./noise.ts";

const v = JSON.parse(readFileSync("src/noise.vector.json", "utf8")) as Record<string, string>;
const hex = (s: string): Bytes => new Uint8Array(s.match(/../g)!.map((b) => parseInt(b, 16)));
const toHex = (b: Uint8Array) => [...b].map((x) => x.toString(16).padStart(2, "0")).join("");
const text = (s: string) => new TextEncoder().encode(s);

/** A key pair from a fixed private key: X25519's PKCS #8 wrapping, then its public half. */
async function pair(privateHex: string): Promise<{ keys: CryptoKeyPair; pub: Bytes }> {
  const pkcs8 = new Uint8Array([...hex("302e020100300506032b656e04220420"), ...hex(privateHex)]);
  const privateKey = await crypto.subtle.importKey("pkcs8", pkcs8, { name: "X25519" }, true, ["deriveBits"]);
  const jwk = await crypto.subtle.exportKey("jwk", privateKey);
  const pub = new Uint8Array(Buffer.from(jwk.x!, "base64url"));
  const publicKey = await crypto.subtle.importKey("raw", pub, { name: "X25519" }, true, []);
  return { keys: { privateKey, publicKey }, pub };
}

test("matches mobimux's handshake and messages byte for byte", async () => {
  const device = await pair(v.device_private);
  const ephemeral = await pair(v.device_ephemeral);
  const server = await pair(v.server_private);
  const started = await start(device.keys, device.pub, server.pub, text(v.payload1), ephemeral.keys);
  assert.equal(toHex(started.msg1), v.msg1);
  const { payload, channel } = await started.finish(hex(v.msg2));
  assert.equal(new TextDecoder().decode(payload), v.payload2);
  assert.equal(toHex(await channel.seal(JSON_KIND, text(v.page_text))), v.page_sealed);
  const opened = await channel.open(hex(v.server_sealed));
  assert.equal(opened.kind, JSON_KIND);
  assert.equal(new TextDecoder().decode(opened.body), v.server_text);
});

test("a tampered message does not open", async () => {
  const device = await pair(v.device_private);
  const ephemeral = await pair(v.device_ephemeral);
  const server = await pair(v.server_private);
  const started = await start(device.keys, device.pub, server.pub, text(v.payload1), ephemeral.keys);
  const { channel } = await started.finish(hex(v.msg2));
  const bad = hex(v.server_sealed);
  bad[bad.length - 1] ^= 1;
  await assert.rejects(channel.open(bad));
  assert.ok(channel instanceof Channel);
});
