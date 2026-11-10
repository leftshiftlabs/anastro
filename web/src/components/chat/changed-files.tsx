// T3 Code's chat/ChangedFilesTree.tsx (MIT; see THIRD_PARTY_NOTICES.md), on a
// turn's change on a machine (§13.11) instead of its checkpoint.
import { useQuery } from "@tanstack/react-query";
import { ChevronRightIcon, ChevronsDownUpIcon, ChevronsUpDownIcon, FileDiffIcon, FileIcon, FolderClosedIcon, FolderIcon } from "lucide-react";
import { useState } from "react";
import { machineDiffQuery } from "@/api/queries";
import type { TurnChange } from "@/lib/diff-scopes";
import {
  buildTurnDiffTree,
  changedFiles,
  hasNonZeroStat,
  summarizeTurnDiffStats,
  type TurnDiffFile,
  type TurnDiffTreeNode,
} from "@/lib/turn-diff-tree";
import { cn } from "@/lib/utils";
import { DiffStatLabel } from "../diff-panel";
import { Button } from "../ui/button";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";

/** What a finished turn changed on a machine, under its answer; nothing while it loads or if nothing did. */
export function ChangedFiles({
  change,
  showMachine,
  onOpen,
}: {
  change: TurnChange;
  /** Name the machine: the turn changed more than one. */
  showMachine?: boolean;
  /** Open the turn's diff, at a file. */
  onOpen(path?: string): void;
}) {
  // The same query as the Diff tab's for this turn, so opening it is instant.
  const diff = useQuery(machineDiffQuery(change.machine, change.from, change.to));
  const files = diff.data ? changedFiles(diff.data) : [];
  if (files.length === 0) return null;
  return <ChangedFilesCard files={files} machine={showMachine ? change.name : undefined} onOpen={onOpen} />;
}

function ChangedFilesCard({ files, machine, onOpen }: { files: TurnDiffFile[]; machine?: string; onOpen(path?: string): void }) {
  const [allExpanded, setAllExpanded] = useState(false);
  const stat = summarizeTurnDiffStats(files);
  const hasDirectories = files.some((f) => f.path.includes("/"));
  const toggleLabel = allExpanded ? "Collapse all folders" : "Expand all folders";
  return (
    <div className="@container/changed-files mt-4 rounded-lg bg-secondary dark:bg-input/20">
      <div className="sticky top-2 z-10 flex items-center justify-between gap-2 rounded-t-lg bg-secondary px-3 py-2 dark:bg-background dark:bg-linear-to-b dark:from-input/20 dark:to-input/20">
        <div className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1 text-xs font-medium text-foreground">
          <span>
            {files.length} changed file{files.length === 1 ? "" : "s"}
            {machine && <span className="font-mono font-normal text-muted-foreground"> on {machine}</span>}
          </span>
          {hasNonZeroStat(stat) && (
            <DiffStatLabel additions={stat.additions} deletions={stat.deletions} layout="inline" className="text-xs leading-4" />
          )}
        </div>
        <div className="flex shrink-0 items-center gap-1">
          {hasDirectories && (
            <Tooltip>
              <TooltipTrigger
                render={
                  <Button size="icon-xs" variant="ghost-muted" aria-label={toggleLabel} onClick={() => setAllExpanded(!allExpanded)} />
                }
              >
                {allExpanded ? <ChevronsDownUpIcon className="size-3" /> : <ChevronsUpDownIcon className="size-3" />}
              </TooltipTrigger>
              <TooltipPopup side="top">{toggleLabel}</TooltipPopup>
            </Tooltip>
          )}
          <Tooltip>
            <TooltipTrigger render={<Button size="xs" variant="ghost-muted" aria-label="Open diff" onClick={() => onOpen(files[0]?.path)} />}>
              <FileDiffIcon className="size-3" />
              <span className="hidden @[24rem]/changed-files:inline">Open diff</span>
            </TooltipTrigger>
            <TooltipPopup side="top">Open the full diff</TooltipPopup>
          </Tooltip>
        </div>
      </div>
      <ChangedFilesTree key={String(allExpanded)} files={files} allExpanded={allExpanded} onOpen={onOpen} />
    </div>
  );
}

const rowClassName =
  "group flex w-full items-center gap-2 rounded-md py-1.5 pr-2 text-left transition-colors hover:bg-accent/60 focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-1 focus-visible:ring-offset-background focus-visible:outline-none focus-visible:ring-inset";

function ChangedFilesTree({ files, allExpanded, onOpen }: { files: TurnDiffFile[]; allExpanded: boolean; onOpen(path: string): void }) {
  // Folders you've opened or closed yourself; "Expand all" starts them over (by remounting).
  const [overrides, setOverrides] = useState<Record<string, boolean>>({});
  const nodes = buildTurnDiffTree(files);
  const hasDirectoryNodes = nodes.some((n) => n.kind === "directory");

  const render = (node: TurnDiffTreeNode, depth: number) => {
    const paddingLeft = `${8 + depth * 14}px`;
    if (node.kind === "directory") {
      const expanded = overrides[node.path] ?? allExpanded;
      const Folder = expanded ? FolderIcon : FolderClosedIcon;
      return (
        <div key={`dir:${node.path}`}>
          <button
            type="button"
            aria-expanded={expanded}
            className={rowClassName}
            style={{ paddingLeft }}
            onClick={() => setOverrides({ ...overrides, [node.path]: !expanded })}
          >
            <ChevronRightIcon
              aria-hidden
              className={cn(
                "size-3.5 shrink-0 text-muted-foreground/70 transition-transform group-hover:text-foreground/80",
                expanded && "rotate-90",
              )}
            />
            <Folder className="size-3.5 shrink-0 text-muted-foreground/75" />
            <span className="truncate font-mono text-2xs text-muted-foreground/90 group-hover:text-foreground/90">{node.name}</span>
            {hasNonZeroStat(node.stat) && (
              <span className="ml-auto shrink-0 font-mono text-3xs tabular-nums">
                <DiffStatLabel additions={node.stat.additions} deletions={node.stat.deletions} />
              </span>
            )}
          </button>
          {expanded && <div>{node.children.map((child) => render(child, depth + 1))}</div>}
        </div>
      );
    }
    return (
      <button key={`file:${node.path}`} type="button" className={rowClassName} style={{ paddingLeft }} onClick={() => onOpen(node.path)}>
        {(hasDirectoryNodes || depth > 0) && <span aria-hidden className="size-3.5 shrink-0" />}
        <FileIcon className="size-3.5 shrink-0 text-muted-foreground/70" />
        <span className="min-w-0 truncate font-mono text-xs text-foreground/85 group-hover:text-foreground">{node.name}</span>
        {node.stat && (
          <span className="ml-auto shrink-0 font-mono text-3xs tabular-nums">
            <DiffStatLabel additions={node.stat.additions} deletions={node.stat.deletions} />
          </span>
        )}
      </button>
    );
  };

  return <div className="p-2">{nodes.map((n) => render(n, 0))}</div>;
}
