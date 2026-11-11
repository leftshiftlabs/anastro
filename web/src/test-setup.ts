import "@testing-library/jest-dom/vitest";
import { cleanup, configure } from "@testing-library/react";
import { afterEach, vi } from "vitest";
import { useDrafts } from "./lib/drafts";
import { useUi } from "./lib/store";

// The first test in a file waits on its lazy chunks (Pierre, the highlighter),
// which under a full parallel run can take longer than the default second.
configure({ asyncUtilTimeout: 5000 });

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  localStorage.clear();
  useUi.setState({ org: undefined, thread: undefined, threads: {}, inspector: { tab: null }, tabs: [], closed: [], diff: undefined, drafts: {}, favoriteModels: [], notifications: false, followUp: "steer", drawers: {} });
  useDrafts.setState({ files: {}, stash: [] });
});
