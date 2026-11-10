import { create } from "zustand";
import { persist } from "zustand/middleware";

export type InspectorTab = "diff" | "files" | "term" | "machine";

/**
 * What the Diff tab compares on a machine: two of its snapshots (`to`
 * defaults to its head), and a file to scroll to. Set by the scope picker, or
 * by the chat through `inspectDiff` to open a call's or turn's diff.
 */
export type DiffTarget = {
  machine: string;
  from: string;
  to?: string;
  path?: string;
  /** Bumped by every `inspectDiff`, so asking for the same file again scrolls to it again. */
  request?: number;
};

export type DiffPrefs = { layout: "stacked" | "split"; wrap: boolean; tree: boolean };

/** Local UI state only (§15.1): which org you're in, the inspector, composer drafts. */
type Ui = {
  org?: string;
  theme: "dark" | "light";
  inspector: { tab: InspectorTab; machine?: string };
  /** The right panel: shown, and how wide (T3 Code's: 540px, 360px at least). */
  panel: { open: boolean; width: number };
  /** The Diff tab's scope; unset (or another machine's) means the machine's latest turn or snapshot. */
  diff?: DiffTarget;
  diffPrefs: DiffPrefs;
  /** The file open in the Files tab, per machine. */
  files: Record<string, string | undefined>;
  drafts: Record<string, string>;
  setOrg(org: string): void;
  setTheme(theme: "dark" | "light"): void;
  inspect(tab: InspectorTab, machine?: string): void;
  /** Open the Diff tab on a machine at `{from, to}` (and scroll to `path`), or at its latest turn without one. */
  inspectDiff(machine: string, range?: { from: string; to?: string | null; path?: string }): void;
  /** Open the Files tab on a machine at a file. */
  inspectFile(machine: string, path: string): void;
  setDiffPrefs(prefs: Partial<DiffPrefs>): void;
  setDraft(key: string, text: string): void;
  setPanel(panel: Partial<Ui["panel"]>): void;
  togglePanel(): void;
};

let requests = 0;

export const useUi = create<Ui>()(
  persist(
    (set) => ({
      theme: "dark",
      inspector: { tab: "machine" },
      panel: { open: true, width: 540 },
      diffPrefs: { layout: "stacked", wrap: false, tree: false },
      files: {},
      drafts: {},
      setOrg: (org) => set({ org }),
      setTheme: (theme) => set({ theme }),
      inspect: (tab, machine) =>
        set((s) => ({ inspector: { tab, machine: machine ?? s.inspector.machine }, panel: { ...s.panel, open: true } })),
      inspectDiff: (machine, range) =>
        set((s) => ({
          inspector: { tab: "diff", machine },
          panel: { ...s.panel, open: true },
          diff: range
            ? { machine, from: range.from, to: range.to ?? undefined, path: range.path, request: ++requests }
            : undefined,
        })),
      inspectFile: (machine, path) =>
        set((s) => ({
          inspector: { tab: "files", machine },
          panel: { ...s.panel, open: true },
          files: { ...s.files, [machine]: path },
        })),
      setDiffPrefs: (prefs) => set((s) => ({ diffPrefs: { ...s.diffPrefs, ...prefs } })),
      setPanel: (panel) => set((s) => ({ panel: { ...s.panel, ...panel } })),
      togglePanel: () => set((s) => ({ panel: { ...s.panel, open: !s.panel.open } })),
      setDraft: (key, text) =>
        set((s) => {
          const drafts = { ...s.drafts };
          if (text) drafts[key] = text;
          else delete drafts[key];
          return { drafts };
        }),
    }),
    {
      name: "anastro.ui",
      partialize: (s) => ({ org: s.org, theme: s.theme, panel: s.panel, diffPrefs: s.diffPrefs, drafts: s.drafts }),
    },
  ),
);
