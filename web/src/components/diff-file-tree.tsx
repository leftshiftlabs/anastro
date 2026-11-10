// T3 Code's components/diffs/DiffFileTree.tsx (MIT; see THIRD_PARTY_NOTICES.md), on Pierre's tree.
import { FileTree, useFileTree, useFileTreeSelector } from "@pierre/trees/react";
import { ChevronsDownUp, ChevronsUpDown } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import {
  areAllDirectoriesExpanded,
  collectDirectoryPaths,
  compareDiffFileTreeEntries,
  type DiffFileTreeEntry,
  diffFileTreePositions,
  setAllDirectoriesExpanded,
} from "@/lib/file-tree";
import { useUi } from "@/lib/store";
import { PIERRE_TREE_ICONS, PIERRE_TREE_UNSAFE_CSS, pierreTreeStyle } from "./pierre";
import { Button } from "./ui/button";
import { Tooltip, TooltipPopup, TooltipTrigger } from "./ui/tooltip";

export function DiffFileTree({
  entries,
  onSelectFile,
  ariaLabel,
}: {
  entries: ReadonlyArray<DiffFileTreeEntry>;
  onSelectFile: (path: string) => void;
  ariaLabel: string;
}) {
  const theme = useUi((s) => s.theme);
  const paths = entries.map((e) => e.path);
  const key = paths.join("\0");
  const statuses = entries.map((e) => e.status).join(",");
  const directoryPaths = collectDirectoryPaths(paths);
  const [ordering] = useState(() => {
    let current: ReadonlyMap<string, number> = new Map();
    return {
      sort: compareDiffFileTreeEntries(() => current),
      update: (next: ReadonlyMap<string, number>) => {
        current = next;
      },
    };
  });
  // The tree model keeps the first selection handler it was given.
  const select = useRef(onSelectFile);
  select.current = onSelectFile;
  const known = useRef(new Set<string>());
  known.current = new Set(paths);

  const { model } = useFileTree({
    density: "compact",
    flattenEmptyDirectories: true,
    initialExpansion: "open",
    icons: PIERRE_TREE_ICONS,
    onSelectionChange: (selected) => {
      const path = selected.at(-1);
      if (path && known.current.has(path)) select.current(path);
    },
    paths: [],
    search: false,
    sort: ordering.sort,
    unsafeCSS: PIERRE_TREE_UNSAFE_CSS,
  });
  const allExpanded = useFileTreeSelector(model, (m) => areAllDirectoriesExpanded(m, directoryPaths));

  useEffect(() => {
    const list = key ? key.split("\0") : [];
    ordering.update(diffFileTreePositions(list));
    model.resetPaths(list);
    const status = statuses.split(",");
    model.setGitStatus(list.map((path, i) => ({ path, status: status[i] as DiffFileTreeEntry["status"] })));
  }, [key, statuses, model, ordering]);

  return (
    <div className="flex min-h-0 flex-1 flex-col bg-background">
      <div
        className="flex h-10 min-h-10 shrink-0 items-center gap-1 border-b border-border/60 bg-background px-2 text-xs text-muted-foreground in-data-[preview-panel-mode=inline]:mb-3 in-data-[preview-panel-mode=inline]:h-7 in-data-[preview-panel-mode=inline]:min-h-7 in-data-[preview-panel-mode=inline]:border-b-transparent"
        data-surface-subheader
      >
        <span className="px-1 font-medium text-foreground">Files</span>
        <span className="ml-auto tabular-nums">{entries.length}</span>
        {directoryPaths.length > 0 ? (
          <Tooltip>
            <TooltipTrigger
              render={
                <Button
                  type="button"
                  size="icon-xs"
                  variant="ghost"
                  aria-label={allExpanded ? "Collapse all folders" : "Expand all folders"}
                  onClick={() => setAllDirectoriesExpanded(model, directoryPaths, !allExpanded)}
                />
              }
            >
              {allExpanded ? <ChevronsDownUp className="size-3.5" /> : <ChevronsUpDown className="size-3.5" />}
            </TooltipTrigger>
            <TooltipPopup>{allExpanded ? "Collapse all folders" : "Expand all folders"}</TooltipPopup>
          </Tooltip>
        ) : null}
      </div>
      <FileTree
        model={model}
        aria-label={ariaLabel}
        onClickCapture={(event) => {
          if (event.defaultPrevented || event.button !== 0 || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey)
            return;
          // Pierre emits no change for its sole selected row; read before the click to avoid double reveals.
          const selected = model.getSelectedPaths();
          const path = selected.length === 1 ? selected[0] : undefined;
          if (!path || !known.current.has(path)) return;
          const clicked = event.nativeEvent
            .composedPath()
            .some((node) => node instanceof HTMLElement && node.getAttribute("data-item-path") === path);
          if (clicked) onSelectFile(path);
        }}
        className="min-h-0 flex-1 overflow-hidden"
        style={pierreTreeStyle(theme)}
      />
    </div>
  );
}
