// Bytes of files attached to a prompt but not sent yet. They stay in this browser's IndexedDB,
// with their metadata beside the draft in local storage, and are uploaded when the prompt is sent.
// A file already on the server (a sent message being edited) needs no entry here.

const DB = "mobimux-files";
const STORE = "files";
const VERSION = 1;

/** One unsent file's bytes, keyed by the id the draft's metadata names. */
export interface StoredFile {
  id: string;
  pane: string;
  name: string;
  type: string;
  size: number;
  blob: Blob;
  /** Image metadata has been stripped, or the user accepted an image that could not be stripped. */
  stripped: boolean;
  createdAt: number;
}

let opening: Promise<IDBDatabase> | null = null;

function open(): Promise<IDBDatabase> {
  if (opening) return opening;
  opening = new Promise((resolve, reject) => {
    const req = indexedDB.open(DB, VERSION);
    req.onupgradeneeded = () => {
      const db = req.result;
      if (!db.objectStoreNames.contains(STORE)) {
        db.createObjectStore(STORE, { keyPath: "id" }).createIndex("pane", "pane", { unique: false });
      }
    };
    req.onsuccess = () => {
      const db = req.result;
      db.onversionchange = () => db.close();
      resolve(db);
    };
    req.onerror = () => {
      opening = null;
      reject(req.error ?? new Error("IndexedDB is unavailable"));
    };
    req.onblocked = () => {
      opening = null;
      reject(new Error("IndexedDB is blocked"));
    };
  });
  return opening;
}

function write(done: (store: IDBObjectStore) => void): Promise<void> {
  return open().then(
    (db) =>
      new Promise<void>((resolve, reject) => {
        const tx = db.transaction(STORE, "readwrite");
        done(tx.objectStore(STORE));
        tx.oncomplete = () => resolve();
        tx.onerror = () => reject(tx.error ?? new Error("could not write the file"));
        tx.onabort = () => reject(tx.error ?? new Error("could not write the file"));
      }),
  );
}

/** Keeps a file's bytes on this device. */
export async function putFile(file: StoredFile): Promise<void> {
  await write((store) => {
    store.put(file);
  });
}

/** The bytes saved under `id`, or null when they are gone. */
export async function getFile(id: string): Promise<StoredFile | null> {
  const db = await open();
  return new Promise((resolve, reject) => {
    const req = db.transaction(STORE, "readonly").objectStore(STORE).get(id);
    req.onsuccess = () => resolve((req.result as StoredFile | undefined) ?? null);
    req.onerror = () => reject(req.error ?? new Error("could not read the file"));
  });
}

/** Forgets a file's bytes. */
export async function deleteFile(id: string): Promise<void> {
  await write((store) => {
    store.delete(id);
  });
}

/** Drops the bytes of panes the tree no longer has. Keys are read without their blobs. */
export async function pruneFiles(panes: Set<string>): Promise<void> {
  await write((store) => {
    const req = store.index("pane").openKeyCursor();
    req.onsuccess = () => {
      const cursor = req.result;
      if (!cursor) return;
      if (!panes.has(String(cursor.key))) store.delete(cursor.primaryKey);
      cursor.continue();
    };
  });
}
