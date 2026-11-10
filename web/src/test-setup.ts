import "@testing-library/jest-dom/vitest";
import { cleanup } from "@testing-library/react";
import { afterEach, vi } from "vitest";
import { useDrafts } from "./lib/drafts";
import { useUi } from "./lib/store";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  localStorage.clear();
  useUi.setState({ org: undefined, thread: undefined, threads: {}, inspector: { tab: null }, tabs: [], closed: [], diff: undefined, drafts: {}, favoriteModels: [], notifications: false });
  useDrafts.setState({ files: {}, stash: [] });
});
