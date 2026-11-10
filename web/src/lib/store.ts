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

/** What the panel shows on a thread, kept per thread as T3 Code keeps its right panel's. */
export type ThreadPanel = {
  tab: InspectorTab;
  machine?: string;
  diff?: DiffTarget;
  files: Record<string, string | undefined>;
  width: number;
};

export const PANEL_WIDTH = 540;

/** Local UI state only (§15.1): which org you're in, the inspector, composer drafts. */
type Ui = {
  org?: string;
  theme: "dark" | "light";
  /** The thread on screen; the panel fields below are its, and are kept in `threads`. */
  thread?: string;
  /** Each thread's panel, by thread id; `""` is the panel outside threads. */
  threads: Record<string, ThreadPanel>;
  inspector: { tab: InspectorTab; machine?: string };
  /** The right panel: shown, and how wide (T3 Code's: 540px, 360px at least). */
  panel: { open: boolean; width: number };
  /** The Diff tab's scope; unset (or another machine's) means the machine's latest turn or snapshot. */
  diff?: DiffTarget;
  diffPrefs: DiffPrefs;
  /** The file open in the Files tab, per machine. */
  files: Record<string, string | undefined>;
  drafts: Record<string, string>;
  /** Counts your choices in the panel, so an automatic one can yield to a later one of yours (T3 Code's revisions). */
  actions: number;
  setOrg(org: string): void;
  setTheme(theme: "dark" | "light"): void;
  /** Show a thread's panel (none: the panel outside threads) as it was left. */
  showThread(thread?: string): void;
  inspect(tab: InspectorTab, machine?: string): void;
  /** Show a machine on the tab the panel is on, not as a choice of yours. */
  showMachine(machine: string): void;
  /**
   * Open the Diff tab at a machine's latest turn, not as a choice of yours,
   * unless you've made one since `actions` was read. Whether it did.
   */
  proposeDiff(machine: string, actions: number): boolean;
  /** Show a tab, or hide the panel when it shows that tab already (T3 Code's mod+D and mod+J). */
  toggleTab(tab: InspectorTab): void;
  /** Open the Diff tab on a machine at `{from, to}` (and scroll to `path`), or at its latest turn without one. */
  inspectDiff(machine: string, range?: { from: string; to?: string | null; path?: string }): void;
  /** Open the Files tab on a machine at a file. */
  inspectFile(machine: string, path: string): void;
  setDiff(diff?: DiffTarget): void;
  /** The file open in the Files tab on a machine; none for its root. */
  setFile(machine: string, path?: string): void;
  setDiffPrefs(prefs: Partial<DiffPrefs>): void;
  setDraft(key: string, text: string): void;
  setPanel(panel: Partial<Ui["panel"]>): void;
  togglePanel(): void;
};

let requests = 0;

type Shown = Pick<Ui, "inspector" | "diff" | "files">;

function restore(p: ThreadPanel | undefined): Shown & { width: number } {
  return {
    inspector: { tab: p?.tab ?? "machine", machine: p?.machine },
    diff: p?.diff,
    files: p?.files ?? {},
    width: p?.width ?? PANEL_WIDTH,
  };
}

export const useUi = create<Ui>()(
  persist(
    (set, get) => {
      // Every change to the panel is kept for the thread it's on; yours are counted.
      const update = (fn: (s: Ui) => Partial<Ui>, yours = true) =>
        set((s) => {
          const n = { ...s, ...fn(s) };
          const kept: ThreadPanel = { ...n.inspector, diff: n.diff, files: n.files, width: n.panel.width };
          return {
            inspector: n.inspector,
            diff: n.diff,
            files: n.files,
            panel: n.panel,
            threads: { ...s.threads, [s.thread ?? ""]: kept },
            actions: s.actions + (yours ? 1 : 0),
          };
        });
      return {
        theme: "dark",
        threads: {},
        actions: 0,
        inspector: { tab: "machine" },
        panel: { open: true, width: PANEL_WIDTH },
        diffPrefs: { layout: "stacked", wrap: false, tree: false },
        files: {},
        drafts: {},
        setOrg: (org) => set({ org }),
        setTheme: (theme) => set({ theme }),
        showThread: (thread) =>
          set((s) => {
            if (s.thread === thread) return {};
            const { width, ...shown } = restore(s.threads[thread ?? ""]);
            return { thread, ...shown, panel: { ...s.panel, width } };
          }),
        inspect: (tab, machine) =>
          update((s) => ({ inspector: { tab, machine: machine ?? s.inspector.machine }, panel: { ...s.panel, open: true } })),
        showMachine: (machine) => update((s) => ({ inspector: { ...s.inspector, machine } }), false),
        proposeDiff: (machine, actions) => {
          if (get().actions !== actions) return false;
          update((s) => ({ inspector: { tab: "diff", machine }, panel: { ...s.panel, open: true }, diff: undefined }), false);
          return true;
        },
        toggleTab: (tab) =>
          update((s) =>
            s.panel.open && s.inspector.tab === tab
              ? { panel: { ...s.panel, open: false } }
              : { inspector: { ...s.inspector, tab }, panel: { ...s.panel, open: true } },
          ),
        inspectDiff: (machine, range) =>
          update((s) => ({
            inspector: { tab: "diff", machine },
            panel: { ...s.panel, open: true },
            diff: range
              ? { machine, from: range.from, to: range.to ?? undefined, path: range.path, request: ++requests }
              : undefined,
          })),
        inspectFile: (machine, path) =>
          update((s) => ({
            inspector: { tab: "files", machine },
            panel: { ...s.panel, open: true },
            files: { ...s.files, [machine]: path },
          })),
        setDiff: (diff) => update(() => ({ diff })),
        setFile: (machine, path) => update((s) => ({ files: { ...s.files, [machine]: path } })),
        setDiffPrefs: (prefs) => set((s) => ({ diffPrefs: { ...s.diffPrefs, ...prefs } })),
        // A width is how you like the panel, not a choice of what it shows.
        setPanel: (panel) => update((s) => ({ panel: { ...s.panel, ...panel } }), "open" in panel),
        togglePanel: () => update((s) => ({ panel: { ...s.panel, open: !s.panel.open } })),
        setDraft: (key, text) =>
          set((s) => {
            const drafts = { ...s.drafts };
            if (text) drafts[key] = text;
            else delete drafts[key];
            return { drafts };
          }),
      };
    },
    {
      name: "anastro.ui",
      partialize: (s) => ({
        org: s.org,
        theme: s.theme,
        panel: { open: s.panel.open },
        // The scope is kept, not the file the chat last scrolled it to.
        threads: Object.fromEntries(
          Object.entries(s.threads).map(([id, p]) => [
            id,
            { ...p, diff: p.diff && { machine: p.diff.machine, from: p.diff.from, to: p.diff.to } },
          ]),
        ),
        diffPrefs: s.diffPrefs,
        drafts: s.drafts,
      }),
      // A reload outside a thread shows the panel as it was left there; a thread's page shows its own.
      merge: (persisted, current) => {
        const p = (persisted ?? {}) as Partial<Ui>;
        const threads = p.threads ?? current.threads;
        const { width, ...shown } = restore(threads[""]);
        return { ...current, ...p, threads, ...shown, panel: { ...current.panel, ...p.panel, width } };
      },
    },
  ),
);
