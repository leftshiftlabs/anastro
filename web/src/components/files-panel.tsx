// T3 Code's file browser and read-only preview (MIT; see THIRD_PARTY_NOTICES.md):
// components/files/FileBrowserPanel.tsx, FilePreviewPanel.tsx, FileBreadcrumbs.tsx,
// FileExplorerPane.tsx and fileSurfaceChrome.tsx, over a machine's snapshot (§13.11).
import { FileTree, useFileTree, useFileTreeSearch, useFileTreeSelector } from "@pierre/trees/react";
import { useIsFetching, useQuery, useQueryClient } from "@tanstack/react-query";
import { ChevronRightIcon, ChevronsDownUp, ChevronsUpDown, FolderTree, WrapTextIcon } from "lucide-react";
import { type ReactNode, useCallback, useEffect, useRef, useState } from "react";
import { errorMessage } from "@/api/client";
import { machineFilesQuery } from "@/api/queries";
import type { FsDirEntry, Machine } from "@/api/types";
import { areAllDirectoriesExpanded, buildFileTreePathUpdates, loadedTreePaths, setAllDirectoriesExpanded } from "@/lib/file-tree";
import { useUi } from "@/lib/store";
import { cn } from "@/lib/utils";
import { PIERRE_TREE_ICONS, PIERRE_TREE_UNSAFE_CSS, pierreTreeStyle, ReadOnlySourcePreview } from "./pierre";
import { Button } from "./ui/button";
import { Input } from "./ui/input";
import { RefreshIcon } from "./ui/refresh-icon";
import { ScrollArea } from "./ui/scroll-area";
import { Spinner } from "./ui/spinner";
import { Toggle } from "./ui/toggle";
import { Tooltip, TooltipPopup, TooltipTrigger } from "./ui/tooltip";

const SUBHEADER =
  "flex h-10 min-h-10 shrink-0 items-center gap-2 border-b border-border/60 bg-background px-3 in-data-[preview-panel-mode=inline]:mb-3 in-data-[preview-panel-mode=inline]:h-7 in-data-[preview-panel-mode=inline]:min-h-7 in-data-[preview-panel-mode=inline]:border-b-transparent";

/** A file's bytes as text, or `null` for a binary one (a NUL in its first 8 KiB, or not UTF-8). */
export function decodeText(base64: string): string | null {
  const raw = atob(base64);
  const bytes = Uint8Array.from(raw, (c) => c.charCodeAt(0));
  if (bytes.subarray(0, 8192).includes(0)) return null;
  try {
    return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } catch {
    // A cut at the size limit can split a character; anything else isn't text.
    try {
      return new TextDecoder("utf-8", { fatal: true }).decode(bytes.subarray(0, Math.max(0, bytes.length - 3)));
    } catch {
      return null;
    }
  }
}

function SurfaceAction(props: { label: string; pressed: boolean; onPress: () => void; children: ReactNode }) {
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <Toggle className="shrink-0" pressed={props.pressed} onPressedChange={props.onPress} aria-label={props.label} variant="ghost" size="sm">
            {props.children}
          </Toggle>
        }
      />
      <TooltipPopup>{props.label}</TooltipPopup>
    </Tooltip>
  );
}

function Breadcrumbs({ root, path, onNavigate }: { root: string; path: string; onNavigate: (dir: string) => void }) {
  const parts = path ? path.split("/") : [];
  const crumbs = [{ label: root, path: "" }, ...parts.map((p, i) => ({ label: p, path: parts.slice(0, i + 1).join("/") }))];
  return (
    <nav aria-label="File path" className="flex h-full">
      <ol className="flex items-center">
        {crumbs.map((c, i) => {
          const current = i === crumbs.length - 1;
          return (
            <li key={c.path || "root"} className="flex min-w-0 shrink-0 items-center">
              <Tooltip>
                <TooltipTrigger
                  render={
                    current ? (
                      <span aria-current="page" className="block max-w-40 truncate rounded-sm px-0.5 font-medium text-foreground" />
                    ) : (
                      <button
                        type="button"
                        onClick={() => onNavigate(c.path)}
                        className="relative block max-w-40 cursor-pointer truncate rounded-sm px-0.5 text-left text-muted-foreground outline-none hover:bg-accent hover:text-foreground focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
                      />
                    )
                  }
                >
                  {c.label}
                </TooltipTrigger>
                <TooltipPopup side="top">{c.path || root}</TooltipPopup>
              </Tooltip>
              {!current && <ChevronRightIcon aria-hidden className="mx-1 size-3.5 shrink-0 text-muted-foreground/60" />}
            </li>
          );
        })}
      </ol>
    </nav>
  );
}

function FileSurfaceNotice({ children }: { children: ReactNode }) {
  return (
    <div role="status" className="shrink-0 border-b border-warning/20 bg-warning-surface px-3 py-1.5 text-2xs text-warning-foreground">
      {children}
    </div>
  );
}

function FileSurfaceFailure({ message, onRetry }: { message: string; onRetry?: () => void }) {
  return (
    <div role="alert" className="flex min-h-0 flex-1 flex-col items-center justify-center gap-3 px-6 text-center text-xs leading-relaxed">
      <p className="text-destructive">{message}</p>
      {onRetry && (
        <button
          type="button"
          onClick={onRetry}
          className="rounded-md border border-input px-2.5 py-1 text-xs text-foreground hover:bg-accent focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
        >
          Try again
        </button>
      )}
    </div>
  );
}

function FilePreview({ machine, fsId, path, wrap }: { machine: string; fsId: string; path: string; wrap: boolean }) {
  const file = useQuery(machineFilesQuery(machine, fsId, path));
  if (file.isPending)
    return (
      <div className="flex min-h-0 flex-1 items-center justify-center text-muted-foreground">
        <Spinner size="lg" />
      </div>
    );
  if (file.isError) return <FileSurfaceFailure message={file.error.message} onRetry={() => void file.refetch()} />;
  const f = file.data;
  if (f.kind === "dir") return null;
  const text = f.content ? decodeText(f.content) : "";
  return (
    <>
      {f.truncated && (
        <FileSurfaceNotice>Preview limited to the first 1 MB of a {f.size.toLocaleString()} byte file.</FileSurfaceNotice>
      )}
      {f.kind === "symlink" ? (
        <div className="p-4 text-xs text-muted-foreground">
          Symbolic link to <code className="font-mono text-foreground">{text}</code>
        </div>
      ) : text === null ? (
        <div className="flex min-h-0 flex-1 items-center justify-center px-6 text-center text-xs text-muted-foreground">
          Binary file, {f.size.toLocaleString()} bytes.
        </div>
      ) : (
        <ReadOnlySourcePreview name={path} text={text} cacheKey={`${fsId}:${path}`} wordWrap={wrap} />
      )}
    </>
  );
}

/** A snapshot's directories, listed as they're opened, and listed again at a new snapshot. */
function useDirectoryListings(machine: string, fsId: string) {
  const qc = useQueryClient();
  const [listings, setListings] = useState<ReadonlyMap<string, readonly FsDirEntry[]>>(new Map());
  const [loading, setLoading] = useState<ReadonlySet<string>>(new Set());
  const [error, setError] = useState<string>();
  const loaded = useRef(new Set<string>([""]));
  const load = useCallback(
    async (dir: string, at: string) => {
      loaded.current.add(dir);
      setLoading((s) => new Set(s).add(dir));
      try {
        const e = await qc.fetchQuery(machineFilesQuery(machine, at, dir));
        setError(undefined);
        setListings((m) => new Map(m).set(dir, e.entries ?? []));
      } catch (err) {
        // Gone at this snapshot: forget it.
        loaded.current.delete(dir);
        if (dir === "") setError(errorMessage(err));
        setListings((m) => {
          const next = new Map(m);
          next.delete(dir);
          return next;
        });
      } finally {
        setLoading((s) => {
          const next = new Set(s);
          next.delete(dir);
          return next;
        });
      }
    },
    [machine, qc],
  );
  useEffect(() => {
    for (const dir of loaded.current) void load(dir, fsId);
  }, [fsId, load]);
  return { listings, loading, error, load: (dir: string) => (loaded.current.has(dir) ? undefined : load(dir, fsId)), retry: () => load("", fsId) };
}

function FileBrowser({
  machine,
  fsId,
  selectedPath,
  onOpenFile,
}: {
  machine: Machine;
  fsId: string;
  selectedPath?: string;
  onOpenFile: (path: string) => void;
}) {
  const theme = useUi((s) => s.theme);
  const { listings, loading, error, load, retry } = useDirectoryListings(machine.id, fsId);
  const paths = loadedTreePaths(listings);
  const kinds = new Map(paths.map((p) => [p.replace(/\/$/, ""), p.endsWith("/") ? "dir" : "file"]));
  const kindsRef = useRef(kinds);
  kindsRef.current = kinds;
  const openRef = useRef(onOpenFile);
  openRef.current = onOpenFile;
  const loadingRef = useRef(loading);
  const syncing = useRef(false);

  const { model } = useFileTree({
    dragAndDrop: { canDrop: () => false },
    density: "compact",
    fileTreeSearchMode: "hide-non-matches",
    flattenEmptyDirectories: true,
    initialExpansion: "closed",
    icons: PIERRE_TREE_ICONS,
    onSelectionChange: (selected) => {
      if (syncing.current) return;
      const path = selected.at(-1)?.replace(/\/$/, "");
      if (path && kindsRef.current.get(path) === "file") openRef.current(path);
    },
    paths: [],
    renderRowDecoration: ({ item, row }) =>
      row.kind === "directory" && row.isExpanded && loadingRef.current.has(item.path.replace(/\/$/, ""))
        ? { icon: "tree-icon-loading", title: "Loading…" }
        : null,
    search: false,
    unsafeCSS: PIERRE_TREE_UNSAFE_CSS,
  });
  const search = useFileTreeSearch(model);
  const hasNoMatches = search.value.trim().length > 0 && search.matchingPaths.length === 0;
  const directoryPaths = paths.filter((p) => p.endsWith("/"));
  const allExpanded = useFileTreeSelector(model, (t) => areAllDirectoriesExpanded(t, directoryPaths));
  // Expanding all keeps expanding the folders it lists, as T3 Code's does.
  const [expandAll, setExpandAll] = useState(false);
  const toggleAll = () => {
    const expanded = !(expandAll || allExpanded);
    setExpandAll(expanded);
    setAllDirectoriesExpanded(model, directoryPaths, expanded);
  };
  const qc = useQueryClient();
  const refreshing = useIsFetching({ queryKey: ["machine", machine.id], exact: true }) > 0;
  // What's listed is the head snapshot's, which never changes: a new head lists again.
  const refresh = () => void qc.invalidateQueries({ queryKey: ["machine", machine.id], exact: true });

  // Repaint the loading decorations.
  useEffect(() => {
    if (loadingRef.current === loading) return;
    loadingRef.current = loading;
    model.setComposition(model.getComposition());
  }, [loading, model]);

  // Apply listing changes as a batch, so what's open stays open.
  const previous = useRef<readonly string[] | null>(null);
  const pathsKey = paths.join("\0");
  useEffect(() => {
    const next = pathsKey ? pathsKey.split("\0") : [];
    if (previous.current === null) model.resetPaths(next);
    else {
      const updates = buildFileTreePathUpdates(previous.current, next);
      if (updates.length > 0) model.batch(updates);
    }
    previous.current = next;
  }, [pathsKey, model]);

  // List a directory when it's opened; one closed ends expanding all.
  const loadRef = useRef(load);
  loadRef.current = load;
  const expanded = useRef(new Set<string>());
  useEffect(() => {
    const dirs = pathsKey ? pathsKey.split("\0").filter((p) => p.endsWith("/")) : [];
    const check = () => {
      if (model.isSearchOpen()) return;
      for (const d of dirs) {
        const item = model.getItem(d);
        if (item?.isDirectory() && "isExpanded" in item && item.isExpanded()) {
          expanded.current.add(d);
          void loadRef.current(d.replace(/\/$/, ""));
        } else if (item?.isDirectory() && expanded.current.delete(d)) setExpandAll(false);
      }
    };
    check();
    return model.subscribe(check);
  }, [pathsKey, model]);
  useEffect(() => {
    if (expandAll && !search.value.trim()) setAllDirectoriesExpanded(model, pathsKey.split("\0").filter((p) => p.endsWith("/")), true);
  }, [expandAll, pathsKey, model, search.value]);

  // Show a file opened from elsewhere (the chat, the diff, a breadcrumb): list and open its folders, select it.
  useEffect(() => {
    if (!selectedPath) return;
    const parts = selectedPath.split("/");
    for (let i = 1; i < parts.length; i++) void loadRef.current(parts.slice(0, i).join("/"));
  }, [selectedPath]);
  useEffect(() => {
    if (!selectedPath) return;
    const kind = kinds.get(selectedPath);
    if (!kind) return;
    const treePath = kind === "dir" ? `${selectedPath}/` : selectedPath;
    const item = model.getItem(treePath);
    if (!item) return;
    if (model.getSelectedPaths().includes(treePath)) return;
    syncing.current = true;
    for (const p of model.getSelectedPaths()) model.getItem(p)?.deselect();
    const parts = selectedPath.split("/");
    for (let i = 1; i < parts.length; i++) {
      const dir = model.getItem(`${parts.slice(0, i).join("/")}/`);
      if (dir && "expand" in dir) dir.expand();
    }
    if ("expand" in item) item.expand();
    item.select();
    model.scrollToPath(treePath, { offset: "center" });
    queueMicrotask(() => {
      syncing.current = false;
    });
  });

  return (
    <div className="flex min-h-0 flex-1 flex-col bg-background">
      <div
        className="flex h-10 min-h-10 shrink-0 items-center gap-1 border-b border-border/60 bg-background px-2 in-data-[preview-panel-mode=inline]:mb-1 in-data-[preview-panel-mode=inline]:h-9 in-data-[preview-panel-mode=inline]:min-h-9 in-data-[preview-panel-mode=inline]:border-b-transparent"
        data-surface-subheader
      >
        <Tooltip>
          <TooltipTrigger
            render={<Button type="button" variant="ghost" size="icon-xs" aria-label="Refresh workspace files" onClick={refresh} />}
          >
            <RefreshIcon refreshing={refreshing} />
          </TooltipTrigger>
          <TooltipPopup>{refreshing ? "Refreshing…" : "Refresh files"}</TooltipPopup>
        </Tooltip>
        <Input
          type="search"
          size="compact"
          unstyled
          nativeInput
          className="h-7 min-w-0 flex-1 rounded-md hover:bg-accent/50 has-focus-visible:bg-accent/50"
          value={search.value}
          aria-label={`Search ${machine.name} files`}
          placeholder="Search files"
          spellCheck={false}
          onChange={(e) => {
            const v = (e.target as HTMLInputElement).value;
            if (v.trim()) search.setValue(v);
            else search.close();
          }}
          onKeyDown={(e) => {
            if (e.key !== "Escape") return;
            search.close();
            e.currentTarget.blur();
          }}
        />
        {directoryPaths.length > 0 && (
          <Tooltip>
            <TooltipTrigger
              render={
                <Button
                  type="button"
                  size="icon-xs"
                  variant="ghost"
                  aria-label={expandAll || allExpanded ? "Collapse all folders" : "Expand all folders"}
                  onClick={toggleAll}
                />
              }
            >
              {allExpanded ? <ChevronsDownUp className="size-3.5" /> : <ChevronsUpDown className="size-3.5" />}
            </TooltipTrigger>
            <TooltipPopup>{expandAll || allExpanded ? "Collapse all folders" : "Expand all folders"}</TooltipPopup>
          </Tooltip>
        )}
      </div>
      {error && (
        <button type="button" onClick={() => void retry()} className="p-4 text-left text-xs leading-relaxed text-destructive">
          {error} Click to retry.
        </button>
      )}
      {!listings.has("") && !error && (
        <div role="status" className="px-3 py-1 text-xs text-muted-foreground">
          Loading files…
        </div>
      )}
      {hasNoMatches ? (
        <div role="status" className="px-3 py-4 text-xs text-muted-foreground">
          No matching files.
        </div>
      ) : (
        <FileTree model={model} aria-label={`${machine.name} files`} className="min-h-0 flex-1 overflow-hidden" style={pierreTreeStyle(theme)} />
      )}
    </div>
  );
}

/**
 * The Files tab, or a file's (`tab`, at `path`): the machine's head snapshot,
 * browsed and read, never written (§13.11). A file picked opens in its own tab.
 */
export function FilesPanel({ machine: m, path, tab }: { machine: Machine; path?: string; tab?: string }) {
  const open = (p: string | undefined) => {
    const ui = useUi.getState();
    if (p) ui.inspectFile(m.id, p);
    else if (tab) ui.showRoot(tab);
  };
  const [wrap, setWrap] = useState(false);
  const [explorer, setExplorer] = useState(true);
  if (!m.workspace)
    return <Centered>{m.name} keeps its files on its host; only machines with a workspace can be browsed.</Centered>;
  if (!m.head) return <Centered>No snapshots yet.</Centered>;
  const showExplorer = explorer || !path;
  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden bg-background">
      <div className={SUBHEADER} data-surface-subheader>
        <ScrollArea radius="none" hideScrollbars scrollFade className="min-w-0 flex-1">
          <div className="flex h-full w-max min-w-full items-center text-xs">
            <Breadcrumbs root={m.name} path={path ?? ""} onNavigate={() => open(undefined)} />
          </div>
        </ScrollArea>
        {path && (
          <SurfaceAction label={wrap ? "Disable word wrap" : "Enable word wrap"} pressed={wrap} onPress={() => setWrap(!wrap)}>
            <WrapTextIcon className="size-3.5" />
          </SurfaceAction>
        )}
        {path && (
          <SurfaceAction label={explorer ? "Hide file explorer" : "Show file explorer"} pressed={explorer} onPress={() => setExplorer(!explorer)}>
            <FolderTree className="size-3.5" />
          </SurfaceAction>
        )}
      </div>
      <div className="flex min-h-0 flex-1 overflow-hidden">
        {path && (
          <div className="flex min-w-0 flex-1 flex-col overflow-hidden">
            <FilePreview key={`${m.head}:${path}`} machine={m.id} fsId={m.head} path={path} wrap={wrap} />
          </div>
        )}
        {showExplorer && (
          <aside
            aria-label="File explorer"
            className={cn("relative flex min-h-0 min-w-0 shrink-0 bg-background", path ? "w-64 border-l border-border/60" : "flex-1")}
          >
            <FileBrowser machine={m} fsId={m.head} selectedPath={path} onOpenFile={open} />
          </aside>
        )}
      </div>
    </div>
  );
}

function Centered({ children }: { children: ReactNode }) {
  return (
    <div className="flex flex-1 items-center justify-center px-5 text-center text-xs text-muted-foreground/70">{children}</div>
  );
}

