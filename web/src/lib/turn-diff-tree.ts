// Ported from T3 Code's lib/turnDiffTree.ts (MIT; see THIRD_PARTY_NOTICES.md),
// with the files and their line counts read from a machine's diff (§13.11).
import type { FsDiff } from "@/api/types";
import { unifiedSections } from "./fs-patch";

export interface TurnDiffStat {
  additions: number;
  deletions: number;
}

/** A changed file; no stat when the diff has no hunks for it (binary, too large, past the cap). */
export interface TurnDiffFile {
  path: string;
  stat: TurnDiffStat | null;
}

export interface TurnDiffTreeDirectoryNode {
  kind: "directory";
  name: string;
  path: string;
  stat: TurnDiffStat;
  children: TurnDiffTreeNode[];
}

export interface TurnDiffTreeFileNode {
  kind: "file";
  name: string;
  path: string;
  stat: TurnDiffStat | null;
}

export type TurnDiffTreeNode = TurnDiffTreeDirectoryNode | TurnDiffTreeFileNode;

/** The files a diff changes, directories left out (their files are listed), with the lines each adds and removes. */
export function changedFiles(d: Pick<FsDiff, "changes" | "diff">): TurnDiffFile[] {
  const sections = unifiedSections(d.diff ?? "");
  return d.changes
    .filter((c) => c.kind !== "dir")
    .map((c) => {
      const section = sections.get(c.path);
      if (!section) return { path: c.path, stat: null };
      const stat = { additions: 0, deletions: 0 };
      // The first two lines are the `---`/`+++` header.
      for (const line of section.split("\n").slice(2)) {
        if (line.startsWith("+")) stat.additions += 1;
        else if (line.startsWith("-")) stat.deletions += 1;
      }
      return { path: c.path, stat };
    });
}

export function hasNonZeroStat(stat: TurnDiffStat): boolean {
  return stat.additions > 0 || stat.deletions > 0;
}

export function summarizeTurnDiffStats(files: ReadonlyArray<TurnDiffFile>): TurnDiffStat {
  return files.reduce(
    (acc, file) =>
      file.stat ? { additions: acc.additions + file.stat.additions, deletions: acc.deletions + file.stat.deletions } : acc,
    { additions: 0, deletions: 0 },
  );
}

interface MutableDirectoryNode {
  name: string;
  path: string;
  stat: TurnDiffStat;
  directories: Map<string, MutableDirectoryNode>;
  files: TurnDiffTreeFileNode[];
}

const compareByName = (a: { name: string }, b: { name: string }) =>
  a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: "base" });

/** A directory with one directory in it reads as one: `src/lib`. */
function compactDirectoryNode(node: TurnDiffTreeDirectoryNode): TurnDiffTreeDirectoryNode {
  let compacted: TurnDiffTreeDirectoryNode = {
    ...node,
    children: node.children.map((child) => (child.kind === "directory" ? compactDirectoryNode(child) : child)),
  };
  while (compacted.children.length === 1 && compacted.children[0].kind === "directory") {
    const only = compacted.children[0];
    compacted = { kind: "directory", name: `${compacted.name}/${only.name}`, path: only.path, stat: only.stat, children: only.children };
  }
  return compacted;
}

function toTreeNodes(directory: MutableDirectoryNode): TurnDiffTreeNode[] {
  const subdirectories = [...directory.directories.values()]
    .sort(compareByName)
    .map((d): TurnDiffTreeDirectoryNode => ({
      kind: "directory",
      name: d.name,
      path: d.path,
      stat: { ...d.stat },
      children: toTreeNodes(d),
    }))
    .map(compactDirectoryNode);
  return [...subdirectories, ...[...directory.files].sort(compareByName)];
}

/** Directories first, then files, by name; each directory with the sum of its files' lines. */
export function buildTurnDiffTree(files: ReadonlyArray<TurnDiffFile>): TurnDiffTreeNode[] {
  const root: MutableDirectoryNode = { name: "", path: "", stat: { additions: 0, deletions: 0 }, directories: new Map(), files: [] };
  for (const file of files) {
    const segments = file.path.split("/").filter(Boolean);
    const name = segments.at(-1);
    if (!name) continue;
    const ancestors = [root];
    let current = root;
    for (const segment of segments.slice(0, -1)) {
      let next = current.directories.get(segment);
      if (!next) {
        next = {
          name: segment,
          path: current.path ? `${current.path}/${segment}` : segment,
          stat: { additions: 0, deletions: 0 },
          directories: new Map(),
          files: [],
        };
        current.directories.set(segment, next);
      }
      current = next;
      ancestors.push(current);
    }
    current.files.push({ kind: "file", name, path: segments.join("/"), stat: file.stat });
    if (file.stat) {
      for (const a of ancestors) {
        a.stat.additions += file.stat.additions;
        a.stat.deletions += file.stat.deletions;
      }
    }
  }
  return toTreeNodes(root);
}
