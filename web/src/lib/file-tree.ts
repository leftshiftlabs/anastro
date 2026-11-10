// Ported from T3 Code (MIT; see THIRD_PARTY_NOTICES.md): components/diffs/diffFileTree.logic.ts,
// components/files/fileTreeExpansion.ts and fileTreePathReconciliation.ts.
import type { FileDiffMetadata } from "@pierre/diffs";
import type { FileTreeBatchOperation, FileTreeSortComparator, GitStatus } from "@pierre/trees";
import type { FsDirEntry } from "@/api/types";
import { resolveFileDiffPath } from "./diff-rendering";

export interface DiffFileTreeEntry {
  readonly path: string;
  readonly status: GitStatus;
}

function toGitStatus(file: FileDiffMetadata): GitStatus {
  switch (file.type) {
    case "new":
      return "added";
    case "deleted":
      return "deleted";
    case "rename-pure":
    case "rename-changed":
      return "renamed";
    case "change":
      return "modified";
  }
}

export function diffFileTreeEntries(files: ReadonlyArray<FileDiffMetadata>): ReadonlyArray<DiffFileTreeEntry> {
  const statusByPath = new Map<string, GitStatus>();
  for (const file of files) {
    const path = resolveFileDiffPath(file);
    const status = toGitStatus(file);
    const previous = statusByPath.get(path);
    statusByPath.set(path, previous === undefined || previous === status ? status : "modified");
  }
  return [...statusByPath].map(([path, status]) => ({ path, status }));
}

export function collectDirectoryPaths(paths: ReadonlyArray<string>): ReadonlyArray<string> {
  const directories = new Set<string>();
  for (const path of paths) {
    let directory = "";
    for (const segment of path.split("/").slice(0, -1)) {
      directory += `${segment}/`;
      directories.add(directory);
    }
  }
  return [...directories];
}

/** Each path's place in the list, and each directory's its first file's, so the tree keeps the diff's order. */
export function diffFileTreePositions(paths: ReadonlyArray<string>): ReadonlyMap<string, number> {
  const positions = new Map<string, number>();
  paths.forEach((path, index) => {
    positions.set(path, index);
    let directory = "";
    for (const segment of path.split("/").slice(0, -1)) {
      directory += `${segment}/`;
      if (!positions.has(directory)) positions.set(directory, index);
    }
  });
  return positions;
}

export function compareDiffFileTreeEntries(getPositions: () => ReadonlyMap<string, number>): FileTreeSortComparator {
  return (left, right) => {
    const positions = getPositions();
    return (
      (positions.get(left.path) ?? Number.MAX_SAFE_INTEGER) - (positions.get(right.path) ?? Number.MAX_SAFE_INTEGER) ||
      left.depth - right.depth ||
      left.path.localeCompare(right.path)
    );
  };
}

type DirectoryHandle = { isDirectory(): boolean; isExpanded(): boolean; expand(): void; collapse(): void };

function asDirectoryHandle(item: unknown): DirectoryHandle | null {
  if (typeof item !== "object" || item === null) return null;
  const d = item as Partial<DirectoryHandle>;
  if (typeof d.isDirectory !== "function" || !d.isDirectory()) return null;
  if (typeof d.isExpanded !== "function" || typeof d.expand !== "function" || typeof d.collapse !== "function") return null;
  return d as DirectoryHandle;
}

export interface FileTreeExpansionModel {
  getItem(path: string): unknown;
}

export function areAllDirectoriesExpanded(model: FileTreeExpansionModel, directoryPaths: readonly string[]): boolean {
  return (
    directoryPaths.length > 0 &&
    directoryPaths.every((path) => {
      const item = asDirectoryHandle(model.getItem(path));
      return item !== null && item.isExpanded();
    })
  );
}

export function setAllDirectoriesExpanded(
  model: FileTreeExpansionModel,
  directoryPaths: readonly string[],
  expanded: boolean,
): void {
  for (const path of directoryPaths) {
    const item = asDirectoryHandle(model.getItem(path));
    if (item === null || item.isExpanded() === expanded) continue;
    if (expanded) item.expand();
    else item.collapse();
  }
}

const pathDepth = (path: string) => path.split("/").filter(Boolean).length;

/** Removals (a directory once, recursively) then additions, shallowest first. */
export function buildFileTreePathUpdates(
  previousPaths: readonly string[],
  nextPaths: readonly string[],
): FileTreeBatchOperation[] {
  const previous = new Set(previousPaths);
  const next = new Set(nextPaths);
  const removedDirectoryRoots: string[] = [];
  const updates: FileTreeBatchOperation[] = [];
  const removedPaths = previousPaths.filter((path) => !next.has(path)).sort((l, r) => pathDepth(l) - pathDepth(r));
  for (const path of removedPaths) {
    if (removedDirectoryRoots.some((directory) => path.startsWith(directory))) continue;
    const recursive = path.endsWith("/");
    updates.push({ type: "remove", path, ...(recursive ? { recursive: true } : {}) });
    if (recursive) removedDirectoryRoots.push(path);
  }
  const addedPaths = nextPaths.filter((path) => !previous.has(path)).sort((l, r) => pathDepth(l) - pathDepth(r));
  for (const path of addedPaths) updates.push({ type: "add", path });
  return updates;
}

/** A directory listing's entries as tree paths: `dir/` for directories, under the listed directory. */
export function treePaths(dir: string, entries: readonly FsDirEntry[]): string[] {
  const prefix = dir ? `${dir}/` : "";
  return entries.map((e) => `${prefix}${e.name}${e.kind === "dir" ? "/" : ""}`);
}

/** The tree's paths with a search's matches (named by path) and their folders added, sorted (T3 Code's buildTreeEntries). */
export function withMatches(paths: readonly string[], matches: readonly FsDirEntry[]): string[] {
  if (matches.length === 0) return [...paths];
  const out = new Set(paths);
  for (const m of matches) {
    const parts = m.name.split("/");
    for (let i = 1; i < parts.length; i++) out.add(`${parts.slice(0, i).join("/")}/`);
    out.add(m.kind === "dir" ? `${m.name}/` : m.name);
  }
  return [...out].sort();
}

/** Every loaded directory's entries as one sorted list of tree paths. */
export function loadedTreePaths(listings: ReadonlyMap<string, readonly FsDirEntry[]>): string[] {
  const out: string[] = [];
  for (const [dir, entries] of listings) out.push(...treePaths(dir, entries));
  return out.sort();
}
