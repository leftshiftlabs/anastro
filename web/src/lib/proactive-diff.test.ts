import { expect, test } from "vitest";
import type { FsDiff } from "@/api/types";
import { bigEnough } from "./proactive-diff";

const diff = (files: number, lines: number): FsDiff => ({
  from: "s0",
  to: "s1",
  changes: Array.from({ length: files }, (_, i) => ({ path: `f${i}`, change: "modified", kind: "file", content: true })),
  diff: `--- a/f0\n+++ b/f0\n@@ -1 +1 @@\n${"+x\n".repeat(lines)}`,
});

test("worth opening for 3 files, or 50 changed lines", () => {
  expect(bigEnough(diff(3, 1))).toBe(true);
  expect(bigEnough(diff(1, 50))).toBe(true);
  expect(bigEnough(diff(2, 49))).toBe(false);
});
