// Edits to a machine's files not saved yet (T3 Code's fileSaveSessions.ts and
// the unsaved query data it keeps): by file, so they outlive the tab showing
// them, until saved or discarded.
import { create } from "zustand";
import { ApiError, errorMessage } from "@/api/client";
import { saveMachineFile } from "@/api/machines";
import { notify } from "@/components/notices";

export type FileDraft = {
  /** What the editor holds. */
  text: string;
  /** What the edit started from, or was last saved as. */
  base: string;
  /** The SHA-256 of `base`'s bytes, which a save says it replaces (409 if the file holds anything else). */
  sha256: string;
  /** The file began with a UTF-8 byte order mark, which saving keeps. */
  bom: boolean;
  /** The snapshot `base` was read at. */
  fsId: string;
  /** Which read of the file this is: a new one replaces the editor's text. */
  opened: number;
  /** Snapshots older than `fsId` it was read or saved at: a head still at one of them hasn't caught up yet. */
  older?: string[];
  saving?: boolean;
  /** The last save was refused: the file changed in the machine since `base`. */
  conflict?: string;
};

export const draftKey = (machine: string, path: string) => `${machine}:${path}`;

export const isDirty = (d: FileDraft | undefined) => !!d && d.text !== d.base;

type Drafts = {
  drafts: Record<string, FileDraft>;
  setDraft(key: string, draft: FileDraft | undefined): void;
  edit(key: string, text: string): void;
};

export const useFileDrafts = create<Drafts>()((set) => ({
  drafts: {},
  setDraft: (key, draft) =>
    set((s) => {
      const drafts = { ...s.drafts };
      if (draft) drafts[key] = draft;
      else delete drafts[key];
      return { drafts };
    }),
  edit: (key, text) => set((s) => (s.drafts[key] ? { drafts: { ...s.drafts, [key]: { ...s.drafts[key], text } } } : s)),
}));

const patch = (key: string, p: Partial<FileDraft>) => {
  const d = useFileDrafts.getState().drafts[key];
  if (d) useFileDrafts.getState().setDraft(key, { ...d, ...p });
};

/** The problem type of a save refused because the file changed since the draft's `sha256`. */
export const FILE_CHANGED = "urn:anastro:problem:file-changed";

/**
 * Save the draft to the running machine (T3 Code's FileSaveCoordinator, on
 * mod+S rather than a debounce): as replacing what it started from, or
 * whatever the file holds with `overwrite`. The save is the machine's new
 * head; `onSaved` hears of it. Typing on while it saves stays unsaved.
 */
export async function saveDraft(machine: string, path: string, opts: { overwrite?: boolean; onSaved?: (fsId?: string) => void } = {}) {
  const key = draftKey(machine, path);
  const d = useFileDrafts.getState().drafts[key];
  if (!d || d.saving) return;
  const text = d.text;
  patch(key, { saving: true, conflict: undefined });
  try {
    const saved = await saveMachineFile(machine, path, encodeDraft(text, d.bom), opts.overwrite ? undefined : d.sha256);
    const now = useFileDrafts.getState().drafts[key];
    patch(key, { saving: false, base: text, sha256: saved.sha256, fsId: saved.fs_id ?? d.fsId, older: [...(now?.older ?? []), d.fsId] });
    if (saved.checkpoint_error) notify(`Saved ${path}; it's in the machine's next checkpoint (${saved.checkpoint_error})`);
    opts.onSaved?.(saved.fs_id ?? undefined);
  } catch (e) {
    if (e instanceof ApiError && e.type === FILE_CHANGED) patch(key, { saving: false, conflict: e.message });
    else {
      patch(key, { saving: false });
      notify(`Couldn't save ${path}: ${errorMessage(e)}`);
    }
  }
}

const BOM = [0xef, 0xbb, 0xbf];

export function base64Bytes(base64: string): Uint8Array {
  return Uint8Array.from(atob(base64), (c) => c.charCodeAt(0));
}

export async function sha256Hex(bytes: Uint8Array): Promise<string> {
  const digest = await crypto.subtle.digest("SHA-256", bytes as Uint8Array<ArrayBuffer>);
  return Array.from(new Uint8Array(digest), (b) => b.toString(16).padStart(2, "0")).join("");
}

let opens = 0;

/** A file's bytes (base64) and text as the draft that edits it. */
export async function draftOf(content: string, text: string, fsId: string): Promise<FileDraft> {
  const bytes = base64Bytes(content);
  return { text, base: text, sha256: await sha256Hex(bytes), bom: BOM.every((b, i) => bytes[i] === b), fsId, opened: ++opens };
}

/** What a save writes: the text as UTF-8, base64. */
export function encodeDraft(text: string, bom: boolean): string {
  const bytes = new TextEncoder().encode(text);
  const all = bom ? Uint8Array.from([...BOM, ...bytes]) : bytes;
  let raw = "";
  for (let i = 0; i < all.length; i += 0x8000) raw += String.fromCharCode(...all.subarray(i, i + 0x8000));
  return btoa(raw);
}

// Leaving the page with unsaved edits asks first.
if (typeof window !== "undefined")
  window.addEventListener("beforeunload", (e) => {
    if (Object.values(useFileDrafts.getState().drafts).some(isDirty)) e.preventDefault();
  });
