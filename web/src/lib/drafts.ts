import { create } from "zustand";
import { persist } from "zustand/middleware";

/** A file in a draft, as a message sends it: `data` is base64. */
export type DraftFile = { name: string; media_type: string; data: string };

/**
 * What a reload keeps of the files, in characters: localStorage holds about
 * 5 MB for the whole app, so past this a draft keeps its files only until
 * the tab closes.
 */
export const PERSISTED_FILE_CHARS = 2_000_000;

type Drafts = {
  /** Each draft's files, by the composer's draft key (§15.1); its text is in the UI store. */
  files: Record<string, DraftFile[]>;
  setFiles(key: string, files: DraftFile[] | ((have: DraftFile[]) => DraftFile[])): void;
};

const NONE: DraftFile[] = [];

/** The files a draft keeps, kept apart from the UI store so its writes stay small. */
export const useDrafts = create<Drafts>()(
  persist(
    (set) => ({
      files: {},
      setFiles: (key, files) =>
        set((s) => {
          const next = typeof files === "function" ? files(s.files[key] ?? NONE) : files;
          const all = { ...s.files };
          if (next.length) all[key] = next;
          else delete all[key];
          return { files: all };
        }),
    }),
    {
      name: "anastro.drafts",
      partialize: (s) => ({ files: withinBudget(s.files) }),
    },
  ),
);

export const draftFiles = (key: string) => (s: Drafts) => s.files[key] ?? NONE;

function withinBudget(files: Record<string, DraftFile[]>): Record<string, DraftFile[]> {
  let left = PERSISTED_FILE_CHARS;
  const out: Record<string, DraftFile[]> = {};
  for (const [key, list] of Object.entries(files)) {
    const kept = list.filter((f) => {
      if (f.data.length > left) return false;
      left -= f.data.length;
      return true;
    });
    if (kept.length) out[key] = kept;
  }
  return out;
}
