import { create } from "zustand";
import { persist } from "zustand/middleware";

/** A file in a draft, as a message sends it: `data` is base64. */
export type DraftFile = { name: string; media_type: string; data: string };

/** A prompt put aside with ⌘S, to bring back into any composer (T3 Code's prompt stash). */
export type StashEntry = { id: string; at: number; text: string; files: DraftFile[] };

export const MAX_STASH = 20;

/**
 * What a reload keeps of the files, in characters: localStorage holds about
 * 5 MB for the whole app, so past this a draft or a stashed prompt keeps its
 * files only until the tab closes. Drafts come first.
 */
export const PERSISTED_FILE_CHARS = 2_000_000;

type Drafts = {
  /** Each draft's files, by the composer's draft key (§15.1); its text is in the UI store. */
  files: Record<string, DraftFile[]>;
  /** Stashed prompts, newest first. */
  stash: StashEntry[];
  setFiles(key: string, files: DraftFile[] | ((have: DraftFile[]) => DraftFile[])): void;
  /** Stash a prompt; past `MAX_STASH`, the oldest goes. */
  stashPrompt(text: string, files: DraftFile[]): void;
  /** Take a prompt out of the stash. */
  unstash(id: string): StashEntry | undefined;
};

const NONE: DraftFile[] = [];

/** The files a draft keeps and the stash, kept apart from the UI store so its writes stay small. */
export const useDrafts = create<Drafts>()(
  persist(
    (set, get) => ({
      files: {},
      stash: [],
      setFiles: (key, files) =>
        set((s) => {
          const next = typeof files === "function" ? files(s.files[key] ?? NONE) : files;
          const all = { ...s.files };
          if (next.length) all[key] = next;
          else delete all[key];
          return { files: all };
        }),
      stashPrompt: (text, files) =>
        set((s) => ({ stash: [{ id: crypto.randomUUID(), at: Date.now(), text, files }, ...s.stash].slice(0, MAX_STASH) })),
      unstash: (id) => {
        const entry = get().stash.find((e) => e.id === id);
        if (entry) set((s) => ({ stash: s.stash.filter((e) => e.id !== id) }));
        return entry;
      },
    }),
    {
      name: "anastro.drafts",
      partialize: (s) => {
        const budget = { left: PERSISTED_FILE_CHARS };
        const files: Record<string, DraftFile[]> = {};
        for (const [key, list] of Object.entries(s.files)) {
          const kept = within(list, budget);
          if (kept.length) files[key] = kept;
        }
        return { files, stash: s.stash.map((e) => ({ ...e, files: within(e.files, budget) })) };
      },
    },
  ),
);

export const draftFiles = (key: string) => (s: Drafts) => s.files[key] ?? NONE;

function within(list: DraftFile[], budget: { left: number }): DraftFile[] {
  return list.filter((f) => {
    if (f.data.length > budget.left) return false;
    budget.left -= f.data.length;
    return true;
  });
}
