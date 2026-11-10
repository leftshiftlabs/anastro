import { expect, test } from "vitest";
import type { FsChange } from "@/api/types";
import { buildTurnDiffTree, changedFiles, summarizeTurnDiffStats } from "./turn-diff-tree";

const change = (path: string, kind: FsChange["kind"] = "file"): FsChange => ({ path, kind, change: "modified", content: true });

const diff = {
  changes: [change("src", "dir"),change("src/lib/a.ts"), change("src/lib/b.ts"), change("README.md"), change("logo.png")],
  diff: [
    "--- a/src/lib/a.ts",
    "+++ b/src/lib/a.ts",
    "@@ -1,2 +1,3 @@",
    " one",
    "--- two",
    "+2",
    "+3",
    "--- a/src/lib/b.ts",
    "+++ b/src/lib/b.ts",
    "@@ -1 +1,2 @@",
    " x",
    "+y",
    "--- a/README.md",
    "+++ b/README.md",
    "@@ -1 +0,0 @@",
    "-gone",
    "binary or large file logo.png modified",
  ].join("\n"),
};

test("a diff's changed files, with the lines each adds and removes", () => {
  const files = changedFiles(diff);
  expect(files).toEqual([
    { path: "src/lib/a.ts", stat: { additions: 2, deletions: 1 } },
    { path: "src/lib/b.ts", stat: { additions: 1, deletions: 0 } },
    { path: "README.md", stat: { additions: 0, deletions: 1 } },
    { path: "logo.png", stat: null },
  ]);
  expect(summarizeTurnDiffStats(files)).toEqual({ additions: 3, deletions: 2 });
});

test("the tree puts directories first, folds lone ones together and sums them", () => {
  const tree = buildTurnDiffTree(changedFiles(diff));
  expect(tree.map((n) => [n.kind, n.name])).toEqual([
    ["directory", "src/lib"],
    ["file", "logo.png"],
    ["file", "README.md"],
  ]);
  const dir = tree[0];
  if (dir.kind !== "directory") throw new Error("not a directory");
  expect(dir.stat).toEqual({ additions: 3, deletions: 1 });
  expect(dir.children.map((n) => n.path)).toEqual(["src/lib/a.ts", "src/lib/b.ts"]);
});
