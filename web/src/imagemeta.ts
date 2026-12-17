const IMAGE_EXT = /\.(avif|bmp|dng|gif|heic|heif|jpe?g|png|raw|svg|tiff?|webp)$/i;

/** Whether this attachment needs image metadata handling, even when the picker supplied no MIME. */
export function isImageFile(name: string, type: string): boolean {
  return type.toLowerCase().startsWith("image/") || IMAGE_EXT.test(name);
}

/** A GIF loop extension marks an animation whose later frames a canvas export would lose. */
export function isAnimatedGif(bytes: Uint8Array): boolean {
  const marker = new TextEncoder().encode("NETSCAPE2.0");
  outer: for (let i = 0; i + marker.length <= bytes.length; i++) {
    for (let j = 0; j < marker.length; j++) if (bytes[i + j] !== marker[j]) continue outer;
    return true;
  }
  return false;
}

function canvasBlob(canvas: HTMLCanvasElement | OffscreenCanvas, type: string, quality?: number): Promise<Blob> {
  if (typeof OffscreenCanvas !== "undefined" && canvas instanceof OffscreenCanvas) return canvas.convertToBlob({ type, quality });
  const html = canvas as HTMLCanvasElement;
  return new Promise((resolve, reject) => {
    html.toBlob((blob) => (blob ? resolve(blob) : reject(new Error("the canvas could not export the image"))), type, quality);
  });
}

async function imageBitmap(file: File): Promise<ImageBitmap | HTMLImageElement> {
  if (typeof createImageBitmap === "function") {
    try {
      return await createImageBitmap(file, { imageOrientation: "from-image" });
    } catch {
      // Older bitmap implementations may lack orientation options; the image element is the fallback.
    }
  }
  const url = URL.createObjectURL(file);
  try {
    const image = new Image();
    image.src = url;
    await image.decode();
    return image;
  } finally {
    // The decoded image retains its pixels after its object URL is released.
    URL.revokeObjectURL(url);
  }
}

function outputType(input: string): string {
  return input === "image/jpeg" || input === "image/png" || input === "image/webp" ? input : "image/png";
}

function outputName(name: string, type: string): string {
  const extension = type === "image/jpeg" ? "jpg" : type.slice("image/".length);
  const stem = name.replace(/\.[^.]+$/, "") || "image";
  return `${stem}.${extension}`;
}

/** Re-encodes a still raster image through a canvas, baking in orientation and dropping every
 * metadata block. Returns null when the user declines to keep an image the browser cannot strip. */
export async function stripImageMetadata(file: File, keepUnstripped: (name: string) => Promise<boolean>): Promise<File | null> {
  if (!isImageFile(file.name, file.type)) return file;
  // GIF has no EXIF container; leave animations intact rather than silently keeping one frame.
  if ((file.type === "image/gif" || /\.gif$/i.test(file.name)) && isAnimatedGif(new Uint8Array(await file.arrayBuffer()))) return file;
  try {
    const bitmap = await imageBitmap(file);
    const width = "naturalWidth" in bitmap ? bitmap.naturalWidth : bitmap.width;
    const height = "naturalHeight" in bitmap ? bitmap.naturalHeight : bitmap.height;
    if (!width || !height) throw new Error("the image has no pixels");
    const canvas = typeof OffscreenCanvas === "function"
      ? new OffscreenCanvas(width, height)
      : Object.assign(document.createElement("canvas"), { width, height });
    const context = canvas.getContext("2d");
    if (!context) throw new Error("this browser has no image canvas");
    context.drawImage(bitmap, 0, 0, width, height);
    if ("close" in bitmap) bitmap.close();
    const wanted = outputType(file.type);
    let blob = await canvasBlob(canvas, wanted, wanted === "image/png" ? undefined : 0.92);
    // A browser without WebP encoding answers PNG instead; use a type and suffix that match.
    if (blob.type !== wanted) {
      if (blob.type !== "image/png") throw new Error("this browser cannot export a stripped image");
      blob = new Blob([blob], { type: "image/png" });
    }
    return new File([blob], outputName(file.name || "image", blob.type), { type: blob.type, lastModified: file.lastModified });
  } catch {
    return (await keepUnstripped(file.name || "this image")) ? file : null;
  }
}
