import { create } from "zustand";
import { createJSONStorage, persist } from "zustand/middleware";
import type { SendKey } from "./composer";
import { type TimestampFormat, setClock } from "./format";
import type { ToolCallVisibility } from "./turns";

export type InspectorTab = "diff" | "files" | "term" | "browser" | "machine";

/**
 * A tab you opened in the panel (T3 Code's right panel surfaces): one of
 * each kind, its id the kind, about the machine shown; a file on a machine;
 * or a side chat of the thread (§14.14).
 */
export type PanelTab =
  | { id: InspectorTab; kind: InspectorTab }
  | { id: `file:${string}`; kind: "file"; machine: string; path: string }
  | { id: `side:${string}`; kind: "side"; thread: string }
  | { id: "prs"; kind: "prs" }
  | { id: "notes"; kind: "notes" }
  | { id: `pr:${string}`; kind: "pr"; repo: string; number: number };

export const fileTab = (machine: string, path: string): PanelTab => ({ id: `file:${machine}:${path}`, kind: "file", machine, path });
export const sideChatTab = (thread: string): PanelTab => ({ id: `side:${thread}`, kind: "side", thread });

/** A pull request's tab (T3 Code's Pull request tab), one per pull request. */
export const pullRequestTab = (repo: string, number: number): PanelTab => ({ id: `pr:${repo}#${number}`, kind: "pr", repo, number });

const MAX_CLOSED = 20;

type GlobalUiPreferences = Pick<
  Ui,
  | "theme"
  | "diffPrefs"
  | "filePrefs"
  | "terminalFontSize"
  | "notifications"
  | "followUp"
  | "sendKey"
  | "timestampFormat"
  | "chatWidth"
  | "toolCalls"
  | "wordWrap"
  | "math"
  | "sidebar"
  | "shelves"
  | "autoSettleDays"
> & { panel: Pick<Ui["panel"], "open"> };

const GLOBAL_UI_KEYS = new Set<keyof GlobalUiPreferences>([
  "theme",
  "panel",
  "diffPrefs",
  "filePrefs",
  "terminalFontSize",
  "notifications",
  "followUp",
  "sendKey",
  "timestampFormat",
  "chatWidth",
  "toolCalls",
  "wordWrap",
  "math",
  "sidebar",
  "shelves",
  "autoSettleDays",
]);

function globalUiPreferences(s: Ui): GlobalUiPreferences {
  return {
    theme: s.theme,
    panel: { open: s.panel.open },
    diffPrefs: s.diffPrefs,
    filePrefs: s.filePrefs,
    terminalFontSize: s.terminalFontSize,
    notifications: s.notifications,
    followUp: s.followUp,
    sendKey: s.sendKey,
    timestampFormat: s.timestampFormat,
    chatWidth: s.chatWidth,
    toolCalls: s.toolCalls,
    wordWrap: s.wordWrap,
    math: s.math,
    sidebar: s.sidebar,
    shelves: s.shelves,
    autoSettleDays: s.autoSettleDays,
  };
}

/** Strip records written before account-derived UI state was scoped. */
function sanitizeGlobalUiRecord(raw: string): { value: string; changed: boolean } | undefined {
  try {
    const record = JSON.parse(raw) as { state?: unknown; version?: unknown };
    if (!record.state || typeof record.state !== "object" || Array.isArray(record.state)) return undefined;
    const state = Object.fromEntries(Object.entries(record.state).filter(([key]) => GLOBAL_UI_KEYS.has(key as keyof GlobalUiPreferences)));
    const value = JSON.stringify({ state, version: typeof record.version === "number" ? record.version : 0 });
    return { value, changed: value !== raw };
  } catch {
    return undefined;
  }
}

const uiStorage = createJSONStorage(() => ({
  getItem: (key) => {
    try {
      const raw = localStorage.getItem(key);
      if (raw === null) return null;
      const clean = sanitizeGlobalUiRecord(raw);
      if (!clean) {
        try {
          localStorage.removeItem(key);
        } catch {
          // Never hydrate a record that could not be inspected or removed.
        }
        return null;
      }
      if (clean.changed) {
        try {
          localStorage.setItem(key, clean.value);
        } catch {
          // Stale account data remains inaccessible when migration cannot commit.
          return null;
        }
      }
      return clean.value;
    } catch {
      return null;
    }
  },
  setItem: (key, value) => {
    try {
      localStorage.setItem(key, value);
    } catch {
      // UI preferences remain usable in memory when storage is unavailable.
    }
  },
  removeItem: (key) => {
    try {
      localStorage.removeItem(key);
    } catch {
      // UI preferences remain usable in memory when storage is unavailable.
    }
  },
}));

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

export type DiffPrefs = {
  layout: "stacked" | "split";
  wrap: boolean;
  tree: boolean;
  /** Lines that differ only in whitespace are left out (T3 Code's diffIgnoreWhitespace). */
  ignoreWhitespace?: boolean;
  /** A diff's files start collapsed (T3 Code's diffFilesCollapsed). */
  collapsed?: boolean;
};

/** How a file shows in the Files tab: lines wrapped, the explorer beside it (T3 Code keeps both). */
export type FilePrefs = {
  wrap: boolean;
  explorer: boolean;
  /** Shown rendered rather than as source (T3 Code's defaults: markdown as source, tables and pages rendered). */
  markdown?: boolean;
  table?: boolean;
  html?: boolean;
};

/** What the panel shows on a thread, kept per thread as T3 Code keeps its right panel's. */
export type ThreadPanel = {
  tabs: PanelTab[];
  /** The tab shown; none for the launcher. */
  tab: string | null;
  machine?: string;
  /** The tabs closed, latest first, for reopening. */
  closed?: PanelTab[];
  diff?: DiffTarget;
  width: number;
  maximized?: boolean;
};

export const PANEL_WIDTH = 540;

export const MIN_TERMINAL_FONT_SIZE = 8;
export const MAX_TERMINAL_FONT_SIZE = 20;
export const TERMINAL_FONT_SIZE = 12;

/** The terminal drawer under the chat (T3 Code's): shown, how tall, and the machine you picked for it, if any. */
export type TerminalDrawer = { open: boolean; height: number; machine?: string };

/** T3 Code's DEFAULT_THREAD_TERMINAL_HEIGHT. */
export const DRAWER_HEIGHT = 280;

const NO_DRAWER: TerminalDrawer = { open: false, height: DRAWER_HEIGHT };

/** The drawer of the thread on screen (or outside threads). */
export const drawerOf = (s: Pick<Ui, "drawers" | "thread">): TerminalDrawer => s.drawers[s.thread ?? ""] ?? NO_DRAWER;

/** T3 Code's thread sidebar: 16rem wide by default, 13rem at least, leaving 40rem for the chat. */
export const SIDEBAR_WIDTH = 256;
export const MIN_SIDEBAR = 208;
export const MIN_MAIN = 640;

export type Shelf = "working" | "snoozed" | "settled";

/** Local UI state only (§15.1): which org you're in, the inspector, composer drafts. */
type Ui = {
  org?: string;
  /** The project you were last in: the sidebar keeps it open on pages outside any project. */
  lastProject?: string;
  theme: "dark" | "light";
  /** The thread on screen; the panel fields below are its, and are kept in `threads`. */
  thread?: string;
  /** Each thread's panel, by thread id; `""` is the panel outside threads. */
  threads: Record<string, ThreadPanel>;
  inspector: { tab: string | null; machine?: string };
  tabs: PanelTab[];
  closed: PanelTab[];
  /** The right panel: shown, how wide (T3 Code's: 540px, 360px at least), and whether it's over the chat. */
  panel: { open: boolean; width: number; maximized?: boolean };
  /** The Diff tab's scope; unset (or another machine's) means the machine's latest turn or snapshot. */
  diff?: DiffTarget;
  diffPrefs: DiffPrefs;
  filePrefs: FilePrefs;
  /** The terminal's font size in px (T3 Code's, 8 to 20, 12 by default). */
  terminalFontSize: number;
  /** Each thread's terminal drawer, by thread id, as T3 Code keeps its per thread; `""` is the drawer outside threads. */
  drawers: Record<string, TerminalDrawer>;
  drafts: Record<string, string>;
  /** The model picker's favorites, as `account/model` (T3 Code's favorite models). */
  favoriteModels: string[];
  /** The sidebar's project folders you opened or closed, by project ID; one not here is open (T3 Code's projectExpandedById). */
  folders: Record<string, boolean>;
  /** Desktop notifications when a thread finishes or needs you, while the tab is in the background; off until you turn them on. */
  notifications: boolean;
  /** What Enter does while the thread works; ⌘Enter does the other (T3 Code's follow-up behavior, §14.6). */
  followUp: "steer" | "queue";
  /** What sends from the composer (T3 Code's send shortcut). */
  sendKey: SendKey;
  /** How chat times read: as your locale has them, or on a 12 or 24 hour clock (T3 Code's timestampFormat). */
  timestampFormat: TimestampFormat;
  /** How wide the chat runs (T3 Code's chatWidth). */
  chatWidth: "comfortable" | "wide" | "full";
  /** Which of the agent's tool calls the chat shows (T3 Code's toolCallVisibility). */
  toolCalls: ToolCallVisibility;
  /** Code blocks wrap their lines to start with (T3 Code's wordWrap). */
  wordWrap: boolean;
  /** `$…$` and `$$…$$` in answers typeset as math (T3 Code's mathRenderingEnabled); off, they stay as written. */
  math: boolean;
  /** Counts your choices in the panel, so an automatic one can yield to a later one of yours (T3 Code's revisions). */
  actions: number;
  /** The navigation sidebar: shown (T3 Code's mod+B), and how wide. */
  sidebar: { open: boolean; width: number };
  /** Which of the sidebar's shelves are open (T3 Code keeps them closed at first). */
  shelves: Record<Shelf, boolean>;
  /** Idle threads settle after this many days (T3 Code's auto-settle); null for never. */
  autoSettleDays: number | null;
  setSidebar(sidebar: Partial<Ui["sidebar"]>): void;
  toggleSidebar(): void;
  setShelf(shelf: Shelf, open: boolean): void;
  setAutoSettleDays(days: number | null): void;
  setOrg(org: string): void;
  setLastProject(project: string): void;
  setFolder(project: string, open: boolean): void;
  setTheme(theme: "dark" | "light"): void;
  /** Show a thread's panel (none: the panel outside threads) as it was left. */
  showThread(thread?: string): void;
  /** Open a tab (or keep the one shown) on a machine (or the one shown). */
  inspect(tab?: InspectorTab, machine?: string): void;
  activateTab(id: string): void;
  closeTab(id: string): void;
  closeOtherTabs(id: string): void;
  closeTabsToRight(id: string): void;
  closeAllTabs(): void;
  moveTab(id: string, to: number): void;
  /** Open the tab closed last that isn't open (T3 Code's reopen closed view). */
  reopenClosedTab(): void;
  /** Show a machine on the tab the panel is on, not as a choice of yours. */
  /** The machine the panel shows outside a thread; none forgets it. */
  showMachine(machine: string | undefined): void;
  /**
   * Open the Diff tab at a machine's latest turn, not as a choice of yours,
   * unless you've made one since `actions` was read. Whether it did.
   */
  proposeDiff(machine: string, actions: number): boolean;
  /** Show a tab, or hide the panel when it shows that tab already (T3 Code's mod+D and mod+J). */
  toggleTab(tab: InspectorTab): void;
  /** Open the Browser tab on a machine, not as a choice of yours: the agent opened a page in it (§15.3). */
  showBrowser(machine: string): void;
  /** Open the Diff tab on a machine at `{from, to}` (and scroll to `path`), or at its latest turn without one. */
  inspectDiff(machine: string, range?: { from: string; to?: string | null; path?: string }): void;
  /** Open a file on a machine in its own tab, in place of the Files tab, at `line` if given (T3 Code's openFile). */
  inspectFile(machine: string, path: string, line?: number): void;
  /** The line a file's tab was last asked to show; `request` bumps with each ask, so the same line shows again. */
  fileLine?: { tab: string; line: number; request: number };
  /** Open the thread's Linked pull requests tab. */
  inspectPullRequests(): void;
  /** Show the project's shared notes (§15.3), or hide the panel when it shows them. */
  toggleNotes(): void;
  /** Open a pull request in its tab. */
  inspectPullRequest(repo: string, number: number): void;
  /** Turn a file's tab into the Files tab, at its machine's root. */
  showRoot(id: string): void;
  /** Open a side chat of the thread shown in its own tab (T3 Code's openSideChat). */
  openSideChat(thread: string): void;
  setDiff(diff?: DiffTarget): void;
  setDiffPrefs(prefs: Partial<DiffPrefs>): void;
  setFilePrefs(prefs: Partial<FilePrefs>): void;
  setTerminalFontSize(size: number): void;
  setDrawer(drawer: Partial<TerminalDrawer>): void;
  /** Show or hide the terminal drawer (T3 Code's mod+J). */
  toggleDrawer(): void;
  /** Show the terminal drawer, on `machine` if given; outside threads, that's the machine shown. */
  openDrawer(machine?: string): void;
  setDraft(key: string, text: string): void;
  toggleFavoriteModel(key: string): void;
  setNotifications(on: boolean): void;
  setFollowUp(followUp: "steer" | "queue"): void;
  setSendKey(sendKey: SendKey): void;
  setTimestampFormat(format: TimestampFormat): void;
  setChatWidth(width: Ui["chatWidth"]): void;
  setToolCalls(visibility: ToolCallVisibility): void;
  setWordWrap(wordWrap: boolean): void;
  setMath(math: boolean): void;
  setPanel(panel: Partial<Ui["panel"]>): void;
  /** Maximize the panel over the chat, or restore its width (T3 Code's RightPanelMaximizeControl). */
  setMaximized(maximized: boolean): void;
  togglePanel(): void;
};

let requests = 0;

const kindTab = (kind: InspectorTab): PanelTab => ({ id: kind, kind });

/** Show a tab, adding it after the others when it isn't open; a file's shows its machine. */
function open(s: Ui, tab: PanelTab): Partial<Ui> {
  return {
    tabs: s.tabs.some((t) => t.id === tab.id) ? s.tabs : [...s.tabs, tab],
    inspector: { tab: tab.id, machine: tab.kind === "file" ? tab.machine : s.inspector.machine },
    panel: { ...s.panel, open: true },
  };
}

/** Keep `tabs`, showing `tab`; what's closed can be reopened, the one shown first. */
function close(s: Ui, tabs: PanelTab[], tab: string | null, shown: boolean): Partial<Ui> {
  const gone = s.tabs.filter((t) => !tabs.some((k) => k.id === t.id));
  const ordered = [...gone.filter((t) => t.id !== s.inspector.tab), ...gone.filter((t) => t.id === s.inspector.tab)];
  const closed = ordered.reduce((c, t) => [t, ...c.filter((x) => x.id !== t.id)], s.closed).slice(0, MAX_CLOSED);
  return { tabs, closed, inspector: { ...s.inspector, tab }, panel: { ...s.panel, open: shown } };
}

type Shown = Pick<Ui, "inspector" | "tabs" | "closed" | "diff">;

/** Without the Plan tab plan mode had, which a panel kept from then may have. */
const withoutPlan = (tabs: PanelTab[]) => tabs.filter((t) => (t.kind as string) !== "plan");

function restore(p: ThreadPanel | undefined): Shown & Pick<ThreadPanel, "width" | "maximized"> {
  // A panel kept before its tabs were yours had just the one it showed.
  const legacy = p && !p.tabs && p.tab ? [kindTab(p.tab as InspectorTab)] : undefined;
  const tabs = withoutPlan(p?.tabs ?? legacy ?? []);
  return {
    inspector: { tab: p?.tab === "plan" ? (tabs[0]?.id ?? null) : (p?.tab ?? null), machine: p?.machine },
    tabs,
    closed: withoutPlan(p?.closed ?? []),
    diff: p?.diff,
    width: p?.width ?? PANEL_WIDTH,
    maximized: p?.maximized,
  };
}

export type AccountUiState = Pick<Ui, "org" | "lastProject" | "threads" | "drawers" | "favoriteModels" | "folders">;

function object(value: unknown): value is Record<string, unknown> {
  return !!value && typeof value === "object" && !Array.isArray(value);
}

function panelTab(value: unknown): value is PanelTab {
  if (!object(value) || typeof value.id !== "string" || typeof value.kind !== "string") return false;
  if (value.kind === "file") return typeof value.machine === "string" && typeof value.path === "string";
  if (value.kind === "side") return typeof value.thread === "string";
  if (value.kind === "pr") return typeof value.repo === "string" && typeof value.number === "number" && Number.isSafeInteger(value.number);
  return ["diff", "files", "term", "browser", "machine", "prs", "notes"].includes(value.kind);
}

function threadPanel(value: unknown): ThreadPanel | undefined {
  if (!object(value) || !Array.isArray(value.tabs) || !value.tabs.every(panelTab) || typeof value.width !== "number" || !Number.isFinite(value.width)) return;
  if (value.tab !== null && typeof value.tab !== "string") return;
  if (value.closed !== undefined && (!Array.isArray(value.closed) || !value.closed.every(panelTab))) return;
  if (value.machine !== undefined && typeof value.machine !== "string") return;
  const diff = value.diff;
  if (
    diff !== undefined &&
    (!object(diff) ||
      typeof diff.machine !== "string" ||
      typeof diff.from !== "string" ||
      (diff.to !== undefined && typeof diff.to !== "string") ||
      (diff.path !== undefined && typeof diff.path !== "string"))
  )
    return;
  return {
    tabs: value.tabs,
    tab: value.tab,
    ...(typeof value.machine === "string" && { machine: value.machine }),
    ...(Array.isArray(value.closed) && { closed: value.closed }),
    ...(diff && { diff: diff as DiffTarget }),
    width: Math.max(360, value.width),
    ...(typeof value.maximized === "boolean" && { maximized: value.maximized }),
  };
}

/** Parse account-scoped UI data from localStorage without trusting its shape. */
export function sanitizeAccountUiState(value: unknown): AccountUiState {
  const source = object(value) ? value : {};
  const threads: Record<string, ThreadPanel> = {};
  if (object(source.threads)) {
    for (const [id, candidate] of Object.entries(source.threads)) {
      const panel = threadPanel(candidate);
      if (panel) threads[id] = panel;
    }
  }
  const drawers: Record<string, TerminalDrawer> = {};
  if (object(source.drawers)) {
    for (const [id, candidate] of Object.entries(source.drawers)) {
      if (!object(candidate) || typeof candidate.open !== "boolean" || typeof candidate.height !== "number" || !Number.isFinite(candidate.height)) continue;
      if (candidate.machine !== undefined && typeof candidate.machine !== "string") continue;
      drawers[id] = {
        open: candidate.open,
        height: candidate.height,
        ...(typeof candidate.machine === "string" && { machine: candidate.machine }),
      };
    }
  }
  return {
    ...(typeof source.org === "string" && { org: source.org }),
    ...(typeof source.lastProject === "string" && { lastProject: source.lastProject }),
    threads,
    drawers,
    favoriteModels: Array.isArray(source.favoriteModels) ? source.favoriteModels.filter((key): key is string => typeof key === "string") : [],
    folders: object(source.folders)
      ? Object.fromEntries(Object.entries(source.folders).filter((e): e is [string, boolean] => typeof e[1] === "boolean"))
      : {},
  };
}

export function accountUiState(s = useUi.getState()): AccountUiState {
  return { org: s.org, lastProject: s.lastProject, threads: s.threads, drawers: s.drawers, favoriteModels: s.favoriteModels, folders: s.folders };
}

/** Replace every account-derived UI field at the account identity boundary. */
export function replaceAccountUiState(value?: unknown) {
  const state = sanitizeAccountUiState(value);
  const { width, maximized, ...shown } = restore(state.threads[""]);
  useUi.setState((current) => ({
    org: state.org,
    lastProject: state.lastProject,
    thread: undefined,
    threads: state.threads,
    ...shown,
    panel: { ...current.panel, width, maximized },
    drawers: state.drawers,
    favoriteModels: state.favoriteModels,
    folders: state.folders,
    fileLine: undefined,
    actions: 0,
  }));
}

/** Commit a data-free global preference record. Account changes must not continue if this throws. */
export function rewriteGlobalUiStorage() {
  if (typeof localStorage === "undefined") return;
  localStorage.setItem("anastro.ui", JSON.stringify({ state: globalUiPreferences(useUi.getState()), version: 0 }));
}

export const useUi = create<Ui>()(
  persist(
    (set, get) => {
      // Every change to the panel is kept for the thread it's on; yours are counted.
      const update = (fn: (s: Ui) => Partial<Ui>, yours = true) =>
        set((s) => {
          const n = { ...s, ...fn(s) };
          const kept: ThreadPanel = { ...n.inspector, tabs: n.tabs, closed: n.closed, diff: n.diff, width: n.panel.width, maximized: n.panel.maximized };
          return {
            inspector: n.inspector,
            tabs: n.tabs,
            closed: n.closed,
            diff: n.diff,
            panel: n.panel,
            threads: { ...s.threads, [s.thread ?? ""]: kept },
            actions: s.actions + (yours ? 1 : 0),
          };
        });
      return {
        theme: "dark",
        threads: {},
        actions: 0,
        inspector: { tab: null },
        tabs: [],
        closed: [],
        panel: { open: true, width: PANEL_WIDTH },
        diffPrefs: { layout: "stacked", wrap: false, tree: false },
        filePrefs: { wrap: false, explorer: true },
        terminalFontSize: TERMINAL_FONT_SIZE,
        drawers: {},
        drafts: {},
        favoriteModels: [],
        folders: {},
        notifications: false,
        setNotifications: (notifications) => set({ notifications }),
        sidebar: { open: true, width: SIDEBAR_WIDTH },
        shelves: { working: false, snoozed: false, settled: false },
        autoSettleDays: 7,
        setSidebar: (sidebar) => set((s) => ({ sidebar: { ...s.sidebar, ...sidebar } })),
        toggleSidebar: () => set((s) => ({ sidebar: { ...s.sidebar, open: !s.sidebar.open } })),
        setShelf: (shelf, open) => set((s) => ({ shelves: { ...s.shelves, [shelf]: open } })),
        setAutoSettleDays: (autoSettleDays) => set({ autoSettleDays }),
        followUp: "steer",
        setFollowUp: (followUp) => set({ followUp }),
        sendKey: "enter",
        setSendKey: (sendKey) => set({ sendKey }),
        timestampFormat: "locale",
        setTimestampFormat: (timestampFormat) => {
          setClock(timestampFormat);
          set({ timestampFormat });
        },
        chatWidth: "comfortable",
        setChatWidth: (chatWidth) => set({ chatWidth }),
        toolCalls: "showAll",
        setToolCalls: (toolCalls) => set({ toolCalls }),
        wordWrap: false,
        setWordWrap: (wordWrap) => set({ wordWrap }),
        math: false,
        setMath: (math) => set({ math }),
        toggleFavoriteModel: (key) =>
          set((s) => ({
            favoriteModels: s.favoriteModels.includes(key) ? s.favoriteModels.filter((k) => k !== key) : [...s.favoriteModels, key],
          })),
        setOrg: (org) => set({ org }),
        setLastProject: (lastProject) => set({ lastProject }),
        setFolder: (project, open) => set((s) => (s.folders[project] === open ? s : { folders: { ...s.folders, [project]: open } })),
        setTheme: (theme) => set({ theme }),
        showThread: (thread) =>
          set((s) => {
            if (s.thread === thread) return {};
            const { width, maximized, ...shown } = restore(s.threads[thread ?? ""]);
            return { thread, ...shown, panel: { ...s.panel, width, maximized } };
          }),
        inspect: (tab, machine) =>
          update((s) => {
            const shown = tab ? open(s, kindTab(tab)) : { panel: { ...s.panel, open: true } };
            return { ...shown, inspector: { tab: shown.inspector?.tab ?? s.inspector.tab, machine: machine ?? s.inspector.machine } };
          }),
        activateTab: (id) =>
          update((s) => {
            const tab = s.tabs.find((t) => t.id === id);
            return tab ? open(s, tab) : {};
          }),
        closeTab: (id) =>
          update((s) => {
            const i = s.tabs.findIndex((t) => t.id === id);
            if (i < 0) return {};
            const tabs = s.tabs.filter((t) => t.id !== id);
            const tab = s.inspector.tab === id ? (tabs[Math.min(i, tabs.length - 1)]?.id ?? null) : s.inspector.tab;
            return close(s, tabs, tab, tabs.length > 0 && s.panel.open);
          }),
        closeOtherTabs: (id) =>
          update((s) => {
            const tab = s.tabs.find((t) => t.id === id);
            return tab && s.tabs.length > 1 ? close(s, [tab], id, true) : {};
          }),
        closeTabsToRight: (id) =>
          update((s) => {
            const i = s.tabs.findIndex((t) => t.id === id);
            if (i < 0 || i === s.tabs.length - 1) return {};
            const tabs = s.tabs.slice(0, i + 1);
            return close(s, tabs, tabs.some((t) => t.id === s.inspector.tab) ? s.inspector.tab : id, s.panel.open);
          }),
        closeAllTabs: () => update((s) => (s.tabs.length ? close(s, [], null, false) : {})),
        // Where a tab sits isn't a choice of what the panel shows.
        moveTab: (id, to) =>
          update((s) => {
            const from = s.tabs.findIndex((t) => t.id === id);
            if (from < 0 || from === to) return {};
            const tabs = [...s.tabs];
            tabs.splice(to, 0, ...tabs.splice(from, 1));
            return { tabs };
          }, false),
        reopenClosedTab: () =>
          update((s) => {
            const closed = s.closed.filter((c) => !(s.panel.open && s.tabs.some((t) => t.id === c.id)));
            const [tab, ...rest] = closed;
            return tab ? { ...open(s, tab), closed: rest } : { closed };
          }),
        showMachine: (machine) => update((s) => ({ inspector: { ...s.inspector, machine } }), false),
        proposeDiff: (machine, actions) => {
          if (get().actions !== actions) return false;
          update((s) => ({ ...open(s, kindTab("diff")), inspector: { tab: "diff", machine }, diff: undefined }), false);
          return true;
        },
        showBrowser: (machine) => update((s) => ({ ...open(s, kindTab("browser")), inspector: { tab: "browser", machine } }), false),
        toggleTab: (tab) =>
          update((s) => (s.panel.open && s.inspector.tab === tab ? { panel: { ...s.panel, open: false } } : open(s, kindTab(tab)))),
        inspectDiff: (machine, range) =>
          update((s) => ({
            ...open(s, kindTab("diff")),
            inspector: { tab: "diff", machine },
            diff: range
              ? { machine, from: range.from, to: range.to ?? undefined, path: range.path, request: ++requests }
              : undefined,
          })),
        inspectFile: (machine, path, line) => {
          update((s) => open({ ...s, tabs: s.tabs.filter((t) => t.kind !== "files") }, fileTab(machine, path)));
          if (line !== undefined) set({ fileLine: { tab: fileTab(machine, path).id, line, request: ++requests } });
        },
        inspectPullRequests: () => update((s) => open(s, { id: "prs", kind: "prs" })),
        toggleNotes: () =>
          update((s) =>
            s.panel.open && s.inspector.tab === "notes" ? { panel: { ...s.panel, open: false } } : open(s, { id: "notes", kind: "notes" }),
          ),
        inspectPullRequest: (repo, number) => update((s) => open(s, pullRequestTab(repo, number))),
        // In its place, unless the Files tab is open already.
        showRoot: (id) =>
          update((s) => {
            const tab = s.tabs.find((t) => t.id === id);
            if (tab?.kind !== "file") return {};
            const files = s.tabs.some((t) => t.kind === "files") ? [] : [kindTab("files")];
            const tabs = s.tabs.flatMap((t) => (t.id === id ? files : [t]));
            return { tabs, inspector: { tab: "files", machine: tab.machine }, panel: { ...s.panel, open: true } };
          }),
        openSideChat: (thread) => update((s) => open(s, sideChatTab(thread))),
        setDiff: (diff) => update(() => ({ diff })),
        setDiffPrefs: (prefs) => set((s) => ({ diffPrefs: { ...s.diffPrefs, ...prefs } })),
        setFilePrefs: (prefs) => set((s) => ({ filePrefs: { ...s.filePrefs, ...prefs } })),
        setTerminalFontSize: (size) => set({ terminalFontSize: Math.min(MAX_TERMINAL_FONT_SIZE, Math.max(MIN_TERMINAL_FONT_SIZE, Math.round(size))) }),
        setDrawer: (drawer) => set((s) => ({ drawers: { ...s.drawers, [s.thread ?? ""]: { ...drawerOf(s), ...drawer } } })),
        toggleDrawer: () => get().setDrawer({ open: !drawerOf(get()).open }),
        openDrawer: (machine) => {
          const ui = get();
          if (machine && !ui.thread) ui.showMachine(machine);
          ui.setDrawer(machine && ui.thread ? { open: true, machine } : { open: true });
        },
        // A width is how you like the panel, not a choice of what it shows.
        // Hiding it restores its width, as T3 Code's toggle does.
        setPanel: (panel) =>
          update((s) => ({ panel: { ...s.panel, ...panel, ...(panel.open === false && { maximized: false }) } }), "open" in panel),
        togglePanel: () => update((s) => ({ panel: { ...s.panel, open: !s.panel.open, ...(s.panel.open && { maximized: false }) } })),
        setMaximized: (maximized) => update((s) => ({ panel: { ...s.panel, maximized } }), false),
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
      storage: uiStorage,
      partialize: globalUiPreferences,
      merge: (persisted, current) => {
        const p = (persisted ?? {}) as Partial<GlobalUiPreferences>;
        setClock(p.timestampFormat ?? current.timestampFormat);
        return { ...current, ...p, panel: { ...current.panel, ...p.panel } };
      },
    },
  ),
);
