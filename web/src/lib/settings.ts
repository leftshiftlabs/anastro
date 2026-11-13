// Settings kept in this browser that T3 Code keeps in its client settings
// (MIT; see THIRD_PARTY_NOTICES.md, packages/contracts/src/settings.ts):
// appearance, notifications, defaults for new threads, the Diff panel's and
// what the thread details card shows.
import { create } from "zustand";
import { persist } from "zustand/middleware";
import { desktop } from "./desktop";

export type AppearanceMode = "system" | "light" | "dark";
export type NotificationMode = "off" | "notifications" | "sound" | "notifications-and-sound";
export type EffortDisplay = "label" | "bars";

export const MIN_CONTRAST = 50;
export const MAX_CONTRAST = 200;

/** The thread details card's items, T3 Code's ids and labels; ids are stored, so never rename one. */
export const THREAD_DETAILS_ITEMS = [
  { id: "changes", label: "Changes", defaultVisible: true },
  { id: "lineage", label: "Lineage", defaultVisible: true },
  { id: "sideChats", label: "Side chats", defaultVisible: true },
  { id: "usage", label: "Usage", defaultVisible: false },
  { id: "context", label: "Context window", defaultVisible: false },
] as const;

export type ThreadDetailsItemId = (typeof THREAD_DETAILS_ITEMS)[number]["id"];

export type Settings = {
  appearance: AppearanceMode;
  /** 50 to 200, 100 as the theme draws it (T3 Code's appearanceContrast). */
  contrast: number;
  /** Font families, as CSS lists; empty for the default (T3 Code's fontFamilySans, …Composer, …Code, …Terminal). */
  fontSans: string;
  fontPrompt: string;
  fontCode: string;
  fontTerminal: string;
  effortDisplay: EffortDisplay;
  /** When a thread finishes or needs you in the background (T3 Code's notificationMode). */
  notificationMode: NotificationMode;
  /** A toast in the app as well (T3 Code's inAppNotificationsEnabled). */
  inAppNotifications: boolean;
  /** The tab's title counts the threads waiting on you. */
  titleBadge: boolean;
  /** What a new thread starts with, unless you pick otherwise (T3 Code's defaultModelSelection and defaultRuntimeMode); null for the server's. */
  defaultModel: string | null;
  defaultAccess: "supervised" | "full" | null;
  /** The Diff panel leaves out test files (T3 Code's hide test files). */
  hideTestFiles: boolean;
  /** Open the Diff panel when a turn changes files (T3 Code's proactivePanelsEnabled, off by default). */
  proactiveDiff: boolean;
  /** Your choices of what the thread details card shows, where they differ from the default. */
  threadDetailsItems: Partial<Record<ThreadDetailsItemId, boolean>>;
  /** You've seen the first-run welcome. */
  welcomed: boolean;
};

export const DEFAULT_SETTINGS: Settings = {
  appearance: "system",
  contrast: 100,
  fontSans: "",
  fontPrompt: "",
  fontCode: "",
  fontTerminal: "",
  effortDisplay: "label",
  // A browser asks permission first; the desktop app needn't.
  notificationMode: desktop ? "notifications" : "off",
  inAppNotifications: false,
  titleBadge: true,
  defaultModel: null,
  defaultAccess: null,
  hideTestFiles: false,
  proactiveDiff: false,
  threadDetailsItems: {},
  welcomed: false,
};

/** The light or dark you chose before the appearance setting, which picks the system's otherwise. */
function chosenBefore(): AppearanceMode {
  try {
    const theme = JSON.parse(localStorage.getItem("anastro.ui") ?? "{}")?.state?.theme;
    return theme === "light" || theme === "dark" ? theme : "system";
  } catch {
    return "system";
  }
}

export const useSettings = create<Settings & { update(patch: Partial<Settings>): void }>()(
  persist(
    (set) => ({
      ...DEFAULT_SETTINGS,
      appearance: typeof localStorage === "undefined" ? "system" : chosenBefore(),
      update: (patch) => set(patch),
    }),
    {
      name: "anastro.settings",
      partialize: ({ update: _, ...s }) => s,
    },
  ),
);

export const updateSettings = (patch: Partial<Settings>) => useSettings.getState().update(patch);

/** Which items the card shows. */
export function detailsVisibility(choices: Settings["threadDetailsItems"]): Record<ThreadDetailsItemId, boolean> {
  return Object.fromEntries(THREAD_DETAILS_ITEMS.map((i) => [i.id, choices[i.id] ?? i.defaultVisible])) as Record<ThreadDetailsItemId, boolean>;
}

/** Keep only choices that differ from the default, so a later default reaches everyone else (T3 Code's setThreadDetailsItem). */
export function setDetailsItem(choices: Settings["threadDetailsItems"], id: ThreadDetailsItemId, visible: boolean): Settings["threadDetailsItems"] {
  const { [id]: _, ...rest } = choices;
  const item = THREAD_DETAILS_ITEMS.find((i) => i.id === id)!;
  return visible === item.defaultVisible ? rest : { ...rest, [id]: visible };
}

const MOCK_NAME = /(\.snap$|\.(mocks?|fixtures?|stubs?|fakes?)\.[^.]+$|^(mocks?|fixtures?|stubs?|fakes?)([-_.A-Z]|$))/;
const MOCK_DIRS = new Set(["__fixtures__", "__mocks__", "__snapshots__", "fakes", "fixture", "fixtures", "mock", "mocks", "stubs", "testdata"]);
const TEST_NAME = /(\.(test|spec|e2e|eval)\.[^.]+$|_(test|spec)\.[^.]+$|^test_.+\.py$|^conftest\.py$|^(vitest|jest)\.setup\.[^.]+$)/i;
// Case-sensitive: `FooTest.java` is a test class, `Latest.java` is not.
const CLASS_TEST_NAME = /(Tests?|Spec)\.(java|kt|kts|scala|groovy|cs|php|swift|m)$/;
const TEST_DIRS = new Set(["__tests__", "__test__", "cypress", "e2e", "evals", "spec", "specs", "test", "tests"]);

/** Whether a changed file is a test or test support, by its path (T3 Code's isTestChangedFile). */
export function isTestFile(path: string): boolean {
  const segments = path.replaceAll("\\", "/").split("/");
  const name = segments.pop() ?? "";
  const dirs = segments.map((s) => s.toLowerCase());
  const inDir = (set: Set<string>) => dirs.some((d) => set.has(d));
  return MOCK_NAME.test(name) || inDir(MOCK_DIRS) || TEST_NAME.test(name) || CLASS_TEST_NAME.test(name) || inDir(TEST_DIRS);
}
