import assert from "node:assert/strict";
import { test } from "node:test";
import { isAnimatedGif, isImageFile, stripImageMetadata } from "./imagemeta.ts";

test("images are recognized by MIME and by camera/raw filename extensions", () => {
  for (const [name, type] of [
    ["photo", "image/jpeg"],
    ["photo.HEIC", ""],
    ["scan.tiff", "application/octet-stream"],
    ["scene.dng", ""],
    ["notes.txt", "text/plain"],
    ["picture.jpg.txt", ""],
  ] as const) {
    assert.equal(isImageFile(name, type), !name.endsWith(".txt") && name !== "notes.txt");
  }
});

test("only animated GIFs are preserved without canvas re-encoding", () => {
  const still = new TextEncoder().encode("GIF89a single frame");
  const animated = new TextEncoder().encode("GIF89a ... NETSCAPE2.0 ... looping");
  assert.equal(isAnimatedGif(still), false);
  assert.equal(isAnimatedGif(animated), true);
  assert.equal(isAnimatedGif(new Uint8Array()), false);
});

test("canvas stripping bakes orientation and replaces every metadata-bearing source byte", async (t) => {
  const old = { bitmap: globalThis.createImageBitmap, canvas: globalThis.OffscreenCanvas };
  t.after(() => Object.assign(globalThis, { createImageBitmap: old.bitmap, OffscreenCanvas: old.canvas }));
  let orientation = "";
  let closed = false;
  let quality = 0;
  const draws: unknown[][] = [];
  class Canvas {
    getContext() {
      return { drawImage: (...args: unknown[]) => draws.push(args) };
    }
    async convertToBlob(options: { type: string; quality: number }) {
      quality = options.quality;
      return new Blob(["fresh pixels"], { type: options.type });
    }
  }
  const bitmap = { width: 2, height: 3, close: () => { closed = true; } };
  Object.assign(globalThis, {
    createImageBitmap: async (_file: File, options: { imageOrientation: string }) => {
      orientation = options.imageOrientation;
      return bitmap;
    },
    OffscreenCanvas: Canvas,
  });
  const original = new File(["EXIF GPS XMP IPTC MakerNotes"], "photo.jpeg", { type: "image/jpeg" });
  const stripped = await stripImageMetadata(original, async () => assert.fail("a decodable image needs no warning"));
  assert.ok(stripped);
  assert.equal(orientation, "from-image");
  assert.equal(closed, true);
  assert.deepEqual(draws, [[bitmap, 0, 0, 2, 3]]);
  assert.equal(quality, 0.92);
  assert.equal(stripped.name, "photo.jpg");
  assert.equal(stripped.type, "image/jpeg");
  assert.equal(await stripped.text(), "fresh pixels");
});

test("an animated GIF is attached byte for byte and a non-image bypasses decoding", async () => {
  const input = new File(["GIF89a NETSCAPE2.0 frames"], "demo.gif", { type: "image/gif" });
  const out = await stripImageMetadata(input, async () => assert.fail("animated GIFs need no warning"));
  assert.equal(out, input);
  const text = new File(["plain text"], "notes.txt", { type: "text/plain" });
  assert.equal(await stripImageMetadata(text, async () => assert.fail("non-images need no warning")), text);
});

test("unsupported images require explicit approval and cancellation drops them", async (t) => {
  const old = { bitmap: globalThis.createImageBitmap, image: globalThis.Image, create: URL.createObjectURL, revoke: URL.revokeObjectURL };
  t.after(() => Object.assign(globalThis, { createImageBitmap: old.bitmap, Image: old.image }));
  t.after(() => Object.assign(URL, { createObjectURL: old.create, revokeObjectURL: old.revoke }));
  Object.assign(globalThis, {
    createImageBitmap: async () => { throw new Error("unsupported"); },
    Image: class {
      src = "";
      async decode() { throw new Error("unsupported"); }
    },
  });
  Object.assign(URL, { createObjectURL: () => "blob:test", revokeObjectURL: () => {} });
  const image = new File(["unknown camera bytes"], "capture.heic", { type: "image/heic" });
  let warnings = 0;
  assert.equal(await stripImageMetadata(image, async (name) => {
    warnings++;
    assert.equal(name, "capture.heic");
    return false;
  }), null);
  assert.equal(await stripImageMetadata(image, async () => { warnings++; return true; }), image);
  assert.equal(warnings, 2);
});
