import { expect, test } from "vitest";
import type { FsChange } from "@/api/types";
import { getDiffLineStat, getRenderablePatch, resolveFileDiffPath } from "./diff-rendering";
import { gitPatch, pendingChanges, pendingFileDiff, unifiedSections } from "./fs-patch";

const file = (c: Partial<FsChange> & Pick<FsChange, "path" | "change">): FsChange => ({
  kind: "file",
  content: true,
  mode_before: c.change === "added" ? null : 0o644,
  mode_after: c.change === "deleted" ? null : 0o644,
  ...c,
});

// What dwfsd sends (crates/dwfsd/src/browse.rs): bare unified sections and a line for anything else.
const diff = [
  "new directory d/",
  "--- a/a.txt",
  "+++ b/a.txt",
  "@@ -1,3 +1,2 @@",
  " one",
  "--- two",
  " three",
  "--- /dev/null",
  "+++ b/d/b.txt",
  "@@ -0,0 +1 @@",
  "+new",
  "\\ No newline at end of file",
  "renamed x.txt -> y.txt",
  "mode run.sh: 644 -> 755",
  "binary or large file img.png added",
  "--- a/gone.txt",
  "+++ /dev/null",
  "@@ -1 +0,0 @@",
  "-gone",
  "",
].join("\n");

const changes: FsChange[] = [
  file({ path: "a.txt", change: "modified" }),
  { path: "d", change: "added", kind: "dir", content: false },
  file({ path: "d/b.txt", change: "added" }),
  file({ path: "gone.txt", change: "deleted" }),
  file({ path: "img.png", change: "added" }),
  file({ path: "run.sh", change: "modified", content: false, mode_after: 0o755 }),
  file({ path: "y.txt", change: "renamed", from: "x.txt", content: false }),
];

test("sections are read by their hunks' line counts", () => {
  const s = unifiedSections(diff);
  expect([...s.keys()]).toEqual(["a.txt", "d/b.txt", "gone.txt"]);
  expect(s.get("a.txt")).toBe("--- a/a.txt\n+++ b/a.txt\n@@ -1,3 +1,2 @@\n one\n--- two\n three");
  expect(s.get("d/b.txt")).toContain("\\ No newline at end of file");
});

test("the git-style patch parses into one file per change, with its kind", () => {
  const patch = getRenderablePatch(gitPatch({ changes, diff }));
  if (patch?.kind !== "files") throw new Error(`not files: ${JSON.stringify(patch)}`);
  expect(patch.files.map((f) => [resolveFileDiffPath(f), f.type])).toEqual([
    ["a.txt", "change"],
    ["d/b.txt", "new"],
    ["gone.txt", "deleted"],
    ["img.png", "new"],
    ["run.sh", "change"],
    ["y.txt", "rename-pure"],
  ]);
  expect(patch.files.find((f) => f.name === "y.txt")?.prevName).toBe("x.txt");
  expect(patch.files.find((f) => f.name === "run.sh")?.mode).toBe("100755");
  expect(getDiffLineStat(patch.files)).toEqual({ additions: 1, deletions: 2 });
});

test("a truncated diff's pending files: those whose contents changed but that it doesn't describe", () => {
  const later = [file({ path: "z.txt", change: "modified" }), file({ path: "zz.txt", change: "renamed", from: "old.txt" })];
  const all = [...changes, ...later];
  expect(pendingChanges({ changes: all, diff, truncated: false })).toEqual([]);
  expect(pendingChanges({ changes: all, diff, truncated: true }).map((c) => c.path)).toEqual(["z.txt", "zz.txt"]);
  expect(pendingFileDiff(later[1])).toMatchObject({ name: "zz.txt", prevName: "old.txt", type: "rename-changed", hunks: [] });
});

test("nothing changed is no patch", () => {
  expect(gitPatch({ changes: [], diff: "" })).toBe("");
  expect(getRenderablePatch("")).toBeNull();
});
