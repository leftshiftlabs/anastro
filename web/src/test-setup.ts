import "@testing-library/jest-dom/vitest";
import { cleanup, configure } from "@testing-library/react";
import { afterEach, beforeEach, vi } from "vitest";
import { useDrafts } from "./lib/drafts";
import { clearSensitiveAccountBinding } from "./lib/account-generation";
import { activateAccountStorage, clearSensitiveAccountState } from "./lib/account-storage";
import { useKeybindings } from "./lib/keybindings";
import { DEFAULT_SETTINGS, useSettings } from "./lib/settings";
import { SIDEBAR_WIDTH, useUi } from "./lib/store";
import { useThreadSelection, useThreadUndo } from "./lib/thread-actions";
import { TEST_ACCOUNT_BINDING, TEST_ACCOUNT_ID } from "./test/account-fixture";

// The first test in a file waits on its lazy chunks (Pierre, the highlighter),
// which under a full parallel run can take longer than the default second.
configure({ asyncUtilTimeout: 5000 });

// Route tests manipulate account-owned UI before the router repeats whoami.
// Start them in the same identity returned by the shared signed-in fixture.
beforeEach(() => {
  activateAccountStorage(window.location.origin, TEST_ACCOUNT_ID, TEST_ACCOUNT_BINDING);
  // The first whoami request is unbound. Its response enables binding for the
  // rest of the route load without crossing an account-storage boundary.
  clearSensitiveAccountBinding();
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  clearSensitiveAccountState();
  localStorage.clear();
  useUi.setState({ org: undefined, thread: undefined, threads: {}, inspector: { tab: null }, tabs: [], closed: [], diff: undefined, drafts: {}, favoriteModels: [], notifications: false, followUp: "steer", drawers: {}, sidebar: { open: true, width: SIDEBAR_WIDTH }, shelves: { working: false, snoozed: false, settled: false }, autoSettleDays: 7, wordWrap: false, math: false, sendKey: "enter", timestampFormat: "locale", chatWidth: "comfortable", toolCalls: "showAll" });
  useThreadUndo.setState({ notice: null });
  useThreadSelection.setState({ ids: [], anchor: undefined });
  useDrafts.setState({ files: {}, stash: [] });
  useSettings.setState(DEFAULT_SETTINGS);
  useKeybindings.setState({ custom: {} });
});
