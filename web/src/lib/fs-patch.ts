import type { FileDiffMetadata } from "@pierre/diffs";
import type { FsChange, FsDiff } from "@/api/types";

/**
 * Split `Fs.Diff`'s unified diff into its files' sections, by path (the new
 * one; the old one for a deletion). A section's hunks are read by their line
 * counts, so a removed line that starts `-- ` isn't taken for the next file's
 * header; the lines between sections (renames, modes, binary files) are
 * skipped, since `changes` has them.
 */
export function unifiedSections(diff: string): Map<string, string> {
  const lines = diff.split("\n");
  const out = new Map<string, string>();
  let i = 0;
  while (i < lines.length) {
    if (!(lines[i].startsWith("--- ") && lines[i + 1]?.startsWith("+++ "))) {
      i += 1;
      continue;
    }
    const a = lines[i].slice(4);
    const b = lines[i + 1].slice(4);
    const body = [lines[i], lines[i + 1]];
    i += 2;
    for (let m; (m = lines[i]?.match(/^@@ -\d+(?:,(\d+))? \+\d+(?:,(\d+))? @@/)); ) {
      let old = m[1] === undefined ? 1 : Number(m[1]);
      let add = m[2] === undefined ? 1 : Number(m[2]);
      body.push(lines[i++]);
      while ((old > 0 || add > 0) && i < lines.length) {
        const l = lines[i++];
        body.push(l);
        if (l.startsWith("\\")) continue;
        if (l.startsWith("-")) old -= 1;
        else if (l.startsWith("+")) add -= 1;
        else {
          old -= 1;
          add -= 1;
        }
      }
      while (lines[i]?.startsWith("\\")) body.push(lines[i++]);
    }
    const path = b === "/dev/null" ? a.replace(/^a\//, "") : b.replace(/^b\//, "");
    out.set(path, body.join("\n"));
  }
  return out;
}

function gitMode(mode: number | null | undefined, kind: FsChange["kind"]): string | undefined {
  if (mode === null || mode === undefined) return undefined;
  return ((kind === "symlink" ? 0o120000 : 0o100000) | (mode & 0o7777)).toString(8);
}

/**
 * The diff as a git-style patch, one `diff --git` per changed file in
 * `changes` (directories left out: their files are listed), so Pierre's
 * parser gets each file's name, whether it's new, deleted or renamed, its
 * modes, and the hunks from `diff`; a file whose contents changed without a
 * hunk (binary, too large, or past the cap) is a binary change.
 */
export function gitPatch(d: Pick<FsDiff, "changes" | "diff">): string {
  const sections = unifiedSections(d.diff ?? "");
  const out: string[] = [];
  for (const c of d.changes) {
    if (c.kind === "dir") continue;
    const from = c.from ?? c.path;
    const lines = [`diff --git a/${from} b/${c.path}`];
    const before = gitMode(c.mode_before, c.kind);
    const after = gitMode(c.mode_after, c.kind);
    if (c.change === "added") lines.push(`new file mode ${after ?? "100644"}`);
    else if (c.change === "deleted") lines.push(`deleted file mode ${before ?? "100644"}`);
    else if (before && after && before !== after) lines.push(`old mode ${before}`, `new mode ${after}`);
    if (c.change === "renamed") {
      if (!c.content) lines.push("similarity index 100%");
      lines.push(`rename from ${from}`, `rename to ${c.path}`);
    }
    const section = sections.get(c.path);
    if (section) lines.push(section);
    else if (c.content) {
      const a = c.change === "added" ? "/dev/null" : `a/${from}`;
      const b = c.change === "deleted" ? "/dev/null" : `b/${c.path}`;
      lines.push(`Binary files ${a} and ${b} differ`);
    }
    out.push(lines.join("\n"));
  }
  return out.length ? `${out.join("\n")}\n` : "";
}

/**
 * A truncated diff's files whose hunks didn't fit under its cap: text files
 * whose contents changed, with neither a section in `diff` nor dwfsd's line
 * for a binary or large one. Each can be had alone with the diff's `path`.
 */
export function pendingChanges(d: Pick<FsDiff, "changes" | "diff" | "truncated">): FsChange[] {
  if (!d.truncated) return [];
  const text = d.diff ?? "";
  const sections = unifiedSections(text);
  return d.changes.filter(
    (c) => c.kind === "file" && c.content && !sections.has(c.path) && !text.includes(`binary or large file ${c.path} `),
  );
}

/** A file whose hunks are still to come, for the code view and the tree (T3 Code's pending review file). */
export function pendingFileDiff(c: FsChange): FileDiffMetadata {
  return {
    name: c.path,
    ...(c.from ? { prevName: c.from } : {}),
    type: c.change === "added" ? "new" : c.change === "deleted" ? "deleted" : c.change === "renamed" ? "rename-changed" : "change",
    hunks: [],
    additionLines: [],
    deletionLines: [],
    additionCharacterCount: 0,
    deletionCharacterCount: 0,
    splitLineCount: 0,
    unifiedLineCount: 0,
    isPartial: true,
  };
}
