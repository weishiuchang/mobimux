// Files and screenshots sent with a prompt. Unsent files stay in this browser's IndexedDB; when
// the prompt is sent, each is uploaded to the server, which keeps it in mobimux's data folder, and
// the prompt names it on a line of its own for the agent to read with its own tools.

import { sealedFetch } from "./channel";

/** The largest file the server takes (it says the same). */
export const MAX_BYTES = 25 * 1024 * 1024;
const LINE = "Attached: ";
/** The prefix the server puts before a file's own name to make it unique. */
const UNIQUE = /^\d+-\d+-/;

export interface Attachment {
  /** The file's name as the user knows it. */
  name: string;
  /** Where the server saved it. */
  path: string;
}

/** A file attached to a draft: bytes in IndexedDB until it is sent, or a server path already. */
export interface DraftFile {
  /** IndexedDB key for the bytes; empty once the file is on the server. */
  id: string;
  /** The file's name as the user knows it. */
  name: string;
  /** Its media type and size, for the preview and the upload. */
  type: string;
  size: number;
  /** Where the server saved it, once uploaded; null while it is only on this device. */
  path: string | null;
  /** Image metadata has been handled; absent means a draft saved before this choice was recorded. */
  stripped: boolean;
}

/** Uploads a file and returns where the server saved it. */
export async function upload(file: Blob, name: string): Promise<string> {
  if (file.size > MAX_BYTES) throw new Error(`larger than ${MAX_BYTES / 1024 / 1024} MB`);
  const res = await sealedFetch(new Request(`/upload?name=${encodeURIComponent(name)}`, { method: "POST", body: file }));
  if (!res.ok) throw new Error((await res.text()) || `the server said ${res.status}`);
  return ((await res.json()) as { path: string }).path;
}

/** A prompt with its files named after the text, one per line. */
export function withAttachments(text: string, files: Attachment[]): string {
  const lines = files.map((f) => LINE + f.path);
  const body = text.trimEnd();
  return lines.length ? (body ? `${body}\n\n${lines.join("\n")}` : lines.join("\n")) : text;
}

/** The text of a prompt and the uploaded files named at its end. */
export function splitAttachments(prompt: string): { text: string; files: Attachment[] } {
  const lines = prompt.trimEnd().split("\n");
  const files: Attachment[] = [];
  while (lines.length) {
    const last = lines[lines.length - 1];
    const path = last.startsWith(LINE) ? last.slice(LINE.length) : "";
    if (!path.startsWith("/") || !path.includes("/mobimux/uploads/")) break;
    files.unshift({ name: fileName(path), path });
    lines.pop();
  }
  return { text: files.length ? lines.join("\n").trimEnd() : prompt, files };
}

/** A saved file's name without the folder and the server's unique prefix. */
export function fileName(path: string): string {
  return (path.split("/").pop() ?? path).replace(UNIQUE, "");
}
