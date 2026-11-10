import "@testing-library/jest-dom/vitest";
import { cleanup } from "@testing-library/react";
import { afterEach, vi } from "vitest";
import { useUi } from "./lib/store";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  localStorage.clear();
  useUi.setState({ org: undefined, thread: undefined, threads: {}, inspector: { tab: "machine" }, diff: undefined, files: {}, drafts: {} });
});
