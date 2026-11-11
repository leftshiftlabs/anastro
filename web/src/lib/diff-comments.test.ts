import type { FileDiffMetadata } from "@pierre/diffs";
import { expect, test } from "vitest";
import { diffSelection } from "./diff-comments";
import { getRenderablePatch } from "./diff-rendering";

const patch = [
  "diff --git a/a.ts b/a.ts",
  "--- a/a.ts",
  "+++ b/a.ts",
  "@@ -10,4 +10,4 @@",
  " keep",
  "-old",
  "+new",
  " more",
  " last",
  "",
].join("\n");

const fileDiff = () => {
  const p = getRenderablePatch(patch, "test");
  if (p?.kind !== "files") throw new Error("no diff");
  return p.files[0] as FileDiffMetadata;
};

test("a selection of a diff's rows comes out as a hunk of its own, by the numbers on each side", () => {
  expect(diffSelection(fileDiff(), { start: 11, side: "deletions", end: 11, endSide: "additions" })).toEqual({
    start: 11,
    end: 11,
    rangeLabel: "11",
    diff: "@@ -11,1 +11,1 @@\n-old\n+new",
  });
  expect(diffSelection(fileDiff(), { start: 10, side: "additions", end: 12, endSide: "additions" })).toEqual({
    start: 10,
    end: 12,
    rangeLabel: "10 to 12",
    diff: "@@ -10,3 +10,3 @@\n keep\n-old\n+new\n more",
  });
  expect(diffSelection(fileDiff(), { start: 11, side: "additions", end: 11, endSide: "additions" })?.rangeLabel).toBe("+11");
  expect(diffSelection(fileDiff(), { start: 11, side: "deletions", end: 11, endSide: "deletions" })?.diff).toBe("@@ -11,1 +0,0 @@\n-old");
  expect(diffSelection(fileDiff(), { start: 99, end: 99 })).toBeNull();
});
