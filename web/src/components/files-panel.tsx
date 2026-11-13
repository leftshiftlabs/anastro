// T3 Code's file browser and read-only preview (MIT; see THIRD_PARTY_NOTICES.md):
// components/files/FileBrowserPanel.tsx, FilePreviewPanel.tsx, FileBreadcrumbs.tsx,
// FileExplorerPane.tsx and fileSurfaceChrome.tsx, over a machine's snapshot (§13.11).
import type { ContextMenuItem, ContextMenuOpenContext } from "@pierre/trees";
import { FileTree, useFileTree, useFileTreeSearch, useFileTreeSelector } from "@pierre/trees/react";
import { type QueryClient, useIsFetching, useQuery, useQueryClient } from "@tanstack/react-query";
import {
  ArrowLeftIcon,
  ChevronRightIcon,
  ChevronsDownUp,
  ChevronsUpDown,
  Code2,
  CopyIcon,
  Eye,
  FolderIcon,
  FolderTree,
  PencilIcon,
  SaveIcon,
  Table2,
  WrapTextIcon,
  XIcon,
} from "lucide-react";
import { type KeyboardEvent as ReactKeyboardEvent, type ReactNode, Suspense, lazy, useCallback, useEffect, useRef, useState } from "react";
import { errorMessage } from "@/api/client";
import { checkpointMachine, useMachineAction } from "@/api/machines";
import { machineFileSearchQuery, machineFilesQuery, threadQuery } from "@/api/queries";
import type { FsDirEntry, Machine } from "@/api/types";
import { base64Bytes, draftKey, draftOf, type FileDraft, isDirty, saveDraft, sha256Hex, useFileDrafts } from "@/lib/file-drafts";
import { mod as isMod, MOD } from "@/lib/shortcuts";
import { addMention, fileMention, MENTION_TYPE } from "@/lib/chat-context";
import { filePreviewDelimiter, parseDelimitedPreview } from "@/lib/delimited";
import { base64Blob, MEDIA_LIMIT, type Media, mediaOf } from "@/lib/media";
import { areAllDirectoriesExpanded, buildFileTreePathUpdates, loadedTreePaths, setAllDirectoriesExpanded, withMatches } from "@/lib/file-tree";
import { useUi } from "@/lib/store";
import { useCompact } from "@/lib/compact";
import { cn } from "@/lib/utils";
import { Markdown } from "./chat/markdown";
import { notify } from "./notices";
import { FileEntryIcon, PIERRE_TREE_ICONS, PIERRE_TREE_UNSAFE_CSS, pierreTreeStyle, ReadOnlySourcePreview } from "./pierre";
import { Button } from "./ui/button";
import { Input } from "./ui/input";
import { Menu, MenuGroup, MenuItem, MenuPopup, MenuRadioGroup, MenuRadioItem, MenuSeparator, MenuTrigger } from "./ui/menu";
import { RefreshIcon } from "./ui/refresh-icon";
import { ScrollArea } from "./ui/scroll-area";
import { Spinner } from "./ui/spinner";
import { showCopiedNotice } from "./ui/toast";
import { Toggle } from "./ui/toggle";
import { Tooltip, TooltipPopup, TooltipTrigger } from "./ui/tooltip";

const SUBHEADER =
  "flex h-10 min-h-10 shrink-0 items-center gap-2 border-b border-border/60 bg-background px-3 in-data-[preview-panel-mode=inline]:mb-3 in-data-[preview-panel-mode=inline]:h-7 in-data-[preview-panel-mode=inline]:min-h-7 in-data-[preview-panel-mode=inline]:border-b-transparent";

const pointAnchor = ({ x, y }: { x: number; y: number }) => ({
  getBoundingClientRect: () => ({ x, y, left: x, top: y, right: x, bottom: y, width: 0, height: 0, toJSON: () => ({}) }),
});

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

const label = (path: string, root: string) => path.slice(path.lastIndexOf("/") + 1) || root;
const parentOf = (path: string) => (path ? path.slice(0, Math.max(0, path.lastIndexOf("/"))) : null);

/** A folder's entries in a crumb's menu (T3 Code's BreadcrumbMenuContent): folders open in it, files open. */
function FolderMenuContent(props: {
  machine: string;
  fsId: string;
  root: string;
  /** The crumb's folder: the menu goes no higher. */
  top: string;
  dir: string;
  current: string;
  onDirectoryChange: (dir: string) => void;
  onOpenFile: (path: string) => void;
}) {
  const listing = useQuery(machineFilesQuery(props.machine, props.fsId, props.dir));
  const entries = [...(listing.data?.entries ?? [])].sort(
    (a, b) => Number(b.kind === "dir") - Number(a.kind === "dir") || a.name.localeCompare(b.name),
  );
  const parent = parentOf(props.dir);
  const canGoBack = props.dir !== props.top && parent !== null;
  const join = (name: string) => (props.dir ? `${props.dir}/${name}` : name);
  return (
    <MenuPopup
      align="start"
      side="bottom"
      onKeyDown={(e) => {
        if (e.key !== "ArrowLeft" || !canGoBack) return;
        e.preventDefault();
        e.stopPropagation();
        props.onDirectoryChange(parent);
      }}
    >
      {canGoBack && (
        <>
          <MenuItem closeOnClick={false} onClick={() => props.onDirectoryChange(parent)}>
            <ArrowLeftIcon />
            <span className="truncate">Back to {label(parent, props.root)}</span>
          </MenuItem>
          <MenuSeparator />
        </>
      )}
      <MenuGroup key={props.dir}>
        {listing.isPending ? (
          <MenuItem disabled>
            <Spinner />
            Loading folder…
          </MenuItem>
        ) : listing.isError ? (
          <MenuItem closeOnClick={false} onClick={() => void listing.refetch()}>
            <RefreshIcon refreshing={listing.isFetching} />
            <span className="min-w-0 flex-1 truncate">Retry loading folder</span>
          </MenuItem>
        ) : entries.length === 0 ? (
          <MenuItem disabled>This folder is empty.</MenuItem>
        ) : (
          <MenuRadioGroup value={props.current} onValueChange={(p) => props.onOpenFile(String(p))}>
            {entries.map((e) => {
              const path = join(e.name);
              const row = (
                <>
                  {e.kind === "dir" ? <FolderIcon className="size-4 shrink-0 text-muted-foreground" /> : <FileEntryIcon path={path} />}
                  <Tooltip>
                    <TooltipTrigger render={<span className="min-w-0 flex-1 truncate" />}>{e.name}</TooltipTrigger>
                    <TooltipPopup side="right">{path}</TooltipPopup>
                  </Tooltip>
                </>
              );
              return e.kind === "dir" ? (
                <MenuItem key={path} closeOnClick={false} onClick={() => props.onDirectoryChange(path)}>
                  {row}
                  <ChevronRightIcon />
                </MenuItem>
              ) : (
                <MenuRadioItem key={path} value={path} closeOnClick aria-current={path === props.current ? "page" : undefined}>
                  <span className="flex min-w-0 items-center gap-2">{row}</span>
                </MenuRadioItem>
              );
            })}
          </MenuRadioGroup>
        )}
      </MenuGroup>
      {listing.data?.truncated && (
        <>
          <MenuSeparator />
          <MenuItem disabled>Some entries are not shown.</MenuItem>
        </>
      )}
    </MenuPopup>
  );
}

/** The chevron after a folder crumb lists that folder (T3 Code's FolderContentsMenu). */
function FolderContentsMenu(props: {
  machine: string;
  fsId: string;
  root: string;
  crumb: { label: string; path: string };
  current: string;
  onOpenFile: (path: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const [dir, setDir] = useState(props.crumb.path);
  // Opening another file closes the menu and returns it to the crumb's folder.
  const [shownFor, setShownFor] = useState({ crumb: props.crumb.path, current: props.current });
  if (shownFor.crumb !== props.crumb.path || shownFor.current !== props.current) {
    setShownFor({ crumb: props.crumb.path, current: props.current });
    setOpen(false);
    setDir(props.crumb.path);
  }
  const onOpenChange = (next: boolean) => {
    setOpen(next);
    if (next) setDir(props.crumb.path);
  };
  return (
    <Menu open={open} onOpenChange={onOpenChange}>
      <MenuTrigger
        render={
          <button
            type="button"
            aria-label={`Browse ${props.crumb.label}`}
            className="relative mx-0.5 flex h-5 w-4 shrink-0 cursor-pointer items-center justify-center rounded-sm text-muted-foreground/60 outline-none hover:bg-accent hover:text-foreground focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring data-popup-open:bg-accent data-popup-open:text-foreground"
          />
        }
      >
        <ChevronRightIcon className="size-3.5" />
      </MenuTrigger>
      {open && (
        <FolderMenuContent
          machine={props.machine}
          fsId={props.fsId}
          root={props.root}
          top={props.crumb.path}
          dir={dir}
          current={props.current}
          onDirectoryChange={setDir}
          onOpenFile={(p) => {
            onOpenChange(false);
            props.onOpenFile(p);
          }}
        />
      )}
    </Menu>
  );
}

/** Each folder crumb shows that folder, and the chevron after it lists the folder (T3 Code's FileBreadcrumbs). */
function Breadcrumbs({
  machine,
  fsId,
  root,
  path,
  onNavigate,
  onOpenFile,
}: {
  machine: string;
  fsId: string;
  root: string;
  path: string;
  onNavigate: (dir: string) => void;
  onOpenFile: (path: string) => void;
}) {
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
              {!current && (
                <FolderContentsMenu machine={machine} fsId={fsId} root={root} crumb={c} current={path} onOpenFile={onOpenFile} />
              )}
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

/** What a file can be shown as besides its source (T3 Code's renderedMode). */
export function renderedMode(path: string): "markdown" | "table" | "html" | null {
  if (/\.(?:md|mdx)$/i.test(path)) return "markdown";
  if (filePreviewDelimiter(path)) return "table";
  if (/\.html?$/i.test(path)) return "html";
  return null;
}

function renderedToggleLabel(mode: "markdown" | "html" | "table", rendered: boolean): string {
  if (mode === "markdown") return rendered ? "Show markdown source" : "Show rendered markdown";
  if (mode === "table") return rendered ? "Show source" : "Show table";
  return rendered ? "Show HTML source" : "Show rendered page";
}

/** A CSV or TSV as a table (T3 Code's DelimitedTablePreview). */
function DelimitedTablePreview({ name, text, delimiter }: { name: string; text: string; delimiter: "," | "\t" }) {
  const table = parseDelimitedPreview(text, delimiter);
  const [header, ...body] = table.rows;
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      {table.truncated && <FileSurfaceNotice>Table limited to the first 100 rows and 30 columns. Switch to source for the rest.</FileSurfaceNotice>}
      <div className="min-h-0 flex-1 overflow-auto">
        <table className="min-w-full border-separate border-spacing-0 text-xs" aria-label={name}>
          {header && (
            <thead className="sticky top-0 z-10">
              <tr>
                {header.map((cell, i) => (
                  <th
                    key={i}
                    scope="col"
                    className="max-w-80 border-b border-border bg-muted/60 px-3 py-1.5 text-left align-bottom font-medium whitespace-pre-wrap break-words backdrop-blur"
                  >
                    {cell}
                  </th>
                ))}
              </tr>
            </thead>
          )}
          <tbody>
            {body.map((row, r) => (
              <tr key={r} className="even:bg-muted/30">
                {row.map((cell, i) => (
                  <td key={i} className="max-w-80 border-b border-border/60 px-3 py-1.5 align-top whitespace-pre-wrap break-words tabular-nums">
                    {cell}
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}

/** An image, audio, video or PDF from its bytes (T3 Code's workspace media previews). */
function MediaPreview({ media, content, name }: { media: Media; content: string; name: string }) {
  const [url, setUrl] = useState<string>();
  useEffect(() => {
    const u = URL.createObjectURL(base64Blob(content, media.mime));
    setUrl(u);
    return () => URL.revokeObjectURL(u);
  }, [content, media.mime]);
  const [failed, setFailed] = useState(false);
  if (!url) return null;
  if (failed)
    return (
      <div className="flex min-h-0 flex-1 items-center justify-center px-6 text-center text-xs leading-relaxed text-destructive">
        Unable to show this {media.kind === "pdf" ? "PDF" : media.kind}.
      </div>
    );
  if (media.kind === "pdf") return <iframe title={name} src={url} className="min-h-0 w-full flex-1 border-0" />;
  return (
    <div className="flex min-h-0 flex-1 items-center justify-center overflow-auto p-4">
      {media.kind === "image" ? (
        <img className="max-h-full max-w-full object-contain" src={url} alt={name} onError={() => setFailed(true)} />
      ) : media.kind === "audio" ? (
        <audio controls preload="metadata" src={url} aria-label={name} className="w-full max-w-xl" onError={() => setFailed(true)} />
      ) : (
        <video controls preload="metadata" src={url} aria-label={name} className="max-h-full max-w-full" onError={() => setFailed(true)} />
      )}
    </div>
  );
}

function FilePreview({
  machine,
  fsId,
  path,
  wrap,
  rendered,
  line,
  request,
}: {
  machine: string;
  fsId: string;
  path: string;
  wrap: boolean;
  rendered: boolean;
  line?: number;
  request?: number;
}) {
  const media = mediaOf(path);
  const thread = useUi((s) => s.thread);
  const file = useQuery(machineFilesQuery(machine, fsId, path, media ? MEDIA_LIMIT : undefined));
  if (file.isPending)
    return (
      <div className="flex min-h-0 flex-1 items-center justify-center text-muted-foreground">
        <Spinner size="lg" />
      </div>
    );
  if (file.isError) return <FileSurfaceFailure message={file.error.message} onRetry={() => void file.refetch()} />;
  const f = file.data;
  if (f.kind === "dir") return null;
  if (media && f.kind === "file")
    return f.truncated ? (
      <div className="flex min-h-0 flex-1 items-center justify-center px-6 text-center text-xs text-muted-foreground">
        Too large to preview: {f.size.toLocaleString()} bytes, past the 16 MB a file can be read here.
      </div>
    ) : (
      <MediaPreview media={media} content={f.content ?? ""} name={path} />
    );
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
      ) : rendered && renderedMode(path) === "markdown" ? (
        <ScrollArea className="min-h-0 flex-1">
          <div className="mx-auto max-w-4xl px-6 py-5">
            <Markdown text={text} />
          </div>
        </ScrollArea>
      ) : rendered && renderedMode(path) === "table" ? (
        <DelimitedTablePreview name={path} text={text} delimiter={filePreviewDelimiter(path)!} />
      ) : rendered && renderedMode(path) === "html" ? (
        // No scripts, no origin: the page as markup and styles only; what it links to doesn't load.
        <iframe title={path} sandbox="" srcDoc={text} className="min-h-0 w-full flex-1 border-0 bg-white" />
      ) : (
        <ReadOnlySourcePreview
          name={path}
          text={text}
          cacheKey={`${fsId}:${path}`}
          wordWrap={wrap}
          line={line}
          request={request}
          draftKey={thread}
        />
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
  const compact = useCompact();
  const theme = useUi((s) => s.theme);
  const { listings, loading, error, load, retry } = useDirectoryListings(machine.id, fsId);
  const kindsRef = useRef(new Map<string, string>());
  const openRef = useRef(onOpenFile);
  openRef.current = onOpenFile;
  const loadingRef = useRef(loading);
  const syncing = useRef(false);
  const thread = useUi((s) => s.thread);
  const [menu, setMenu] = useState<{ path: string; x: number; y: number; close(): void } | null>(null);
  const [menuOpen, setMenuOpen] = useState(false);
  // The tree hands its menu the row, not where you clicked; a contextmenu is composed, so the document sees it first.
  const pointer = useRef<{ x: number; y: number; at: number } | null>(null);
  useEffect(() => {
    const capture = (e: MouseEvent) => (pointer.current = { x: e.clientX, y: e.clientY, at: performance.now() });
    document.addEventListener("contextmenu", capture, true);
    return () => document.removeEventListener("contextmenu", capture, true);
  }, []);
  const openMenu = useRef((item: ContextMenuItem, context: ContextMenuOpenContext) => {
    const p = pointer.current;
    const at = p && performance.now() - p.at < 1000 ? p : { x: context.anchorRect.left, y: context.anchorRect.bottom };
    setMenu({ path: item.path.replace(/\/$/, ""), x: at.x, y: at.y, close: () => context.close() });
    setMenuOpen(true);
  });
  // A row dragged to the chat is a mention there, and opens nothing (T3 Code's fileTreeDragMention).
  const selection = useRef<readonly string[]>([]);
  const dragged = useRef<readonly string[]>([]);

  const { model } = useFileTree({
    composition: { contextMenu: { triggerMode: "both", buttonVisibility: compact ? "always" : "when-needed", onOpen: (item, context) => openMenu.current(item, context) } },
    dragAndDrop: { canDrop: () => false },
    density: compact ? "relaxed" : "compact",
    itemHeight: compact ? 44 : undefined,
    fileTreeSearchMode: "hide-non-matches",
    flattenEmptyDirectories: true,
    initialExpansion: "closed",
    icons: PIERRE_TREE_ICONS,
    onSelectionChange: (selected) => {
      selection.current = selected;
      if (syncing.current || dragged.current.length > 0) return;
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
  // The whole snapshot searched on its host, not just the folders listed (T3 Code's path search).
  const query = search.value.trim();
  const [asked, setAsked] = useState("");
  useEffect(() => {
    const t = setTimeout(() => setAsked(query), 150);
    return () => clearTimeout(t);
  }, [query]);
  const found = useQuery({ ...machineFileSearchQuery(machine.id, fsId, asked), enabled: !!asked });
  const searching = !!query && (asked !== query || found.isPending);
  const paths = withMatches(loadedTreePaths(listings), query && asked === query ? (found.data?.entries ?? []) : []);
  const kinds = new Map(paths.map((p) => [p.replace(/\/$/, ""), p.endsWith("/") ? "dir" : "file"]));
  kindsRef.current = kinds;
  // The host's matches count before the tree holds them.
  const hasNoMatches = query.length > 0 && !searching && search.matchingPaths.length === 0 && !found.data?.entries?.length;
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

  // In the capture phase, before the tree selects the row dragged.
  const panel = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const el = panel.current;
    if (!el) return;
    const start = (e: DragEvent) => {
      if (!e.dataTransfer) return;
      const row = e.composedPath().find((n): n is Element => n instanceof Element && n.hasAttribute("data-item-path"));
      const path = row?.getAttribute("data-item-path");
      if (!path) return;
      dragged.current = selection.current.includes(path) ? selection.current : [path];
      e.dataTransfer.setData(MENTION_TYPE, dragged.current.map(fileMention).join(" "));
    };
    const end = () => {
      for (const p of dragged.current) model.getItem(p)?.deselect();
      dragged.current = [];
    };
    el.addEventListener("dragstart", start, true);
    el.addEventListener("dragend", end);
    return () => {
      el.removeEventListener("dragstart", start, true);
      el.removeEventListener("dragend", end);
    };
  }, [model]);

  const closeMenu = () => {
    setMenuOpen(false);
    menu?.close();
  };
  const copyMention = (path: string) => {
    closeMenu();
    void navigator.clipboard?.writeText(fileMention(path)).then(
      () => showCopiedNotice("Mention copied", path),
      () => notify("Couldn't copy the mention."),
    );
  };

  return (
    <div ref={panel} className="flex min-h-0 min-w-0 flex-1 flex-col bg-background">
      <Menu open={menuOpen && !!menu} onOpenChange={(open) => (open ? setMenuOpen(true) : closeMenu())}>
        <MenuPopup anchor={menu ? pointAnchor(menu) : undefined} align="start" side="bottom" sideOffset={2}>
          {menu && (
            <>
              <MenuItem onClick={() => copyMention(menu.path)}>Copy mention</MenuItem>
              <MenuItem
                disabled={!thread}
                onClick={() => {
                  closeMenu();
                  if (thread) addMention(thread, fileMention(menu.path));
                }}
              >
                Add to chat
              </MenuItem>
            </>
          )}
        </MenuPopup>
      </Menu>
      <div
        className="flex h-10 min-h-10 max-md:h-11 max-md:min-h-11 shrink-0 items-center gap-1 border-b border-border/60 bg-background px-2 in-data-[preview-panel-mode=inline]:mb-1 in-data-[preview-panel-mode=inline]:h-9 in-data-[preview-panel-mode=inline]:min-h-9 in-data-[preview-panel-mode=inline]:border-b-transparent"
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
      {found.isError && query && (
        <button type="button" onClick={() => void found.refetch()} className="p-4 text-left text-xs leading-relaxed text-destructive">
          {found.error.message} Click to retry.
        </button>
      )}
      {query && found.data?.truncated && !searching && (
        <div className="px-3 py-1 text-xs text-muted-foreground">More matches available. Refine your search.</div>
      )}
      {((!listings.has("") && !error) || searching) && (
        <div role="status" className="px-3 py-1 text-xs text-muted-foreground">
          Loading files…
        </div>
      )}
      {hasNoMatches ? (
        <div role="status" className="px-3 py-4 text-xs text-muted-foreground">
          No matching files.
        </div>
      ) : (
        <FileTree model={model} aria-label={`${machine.name} files`} className="min-h-0 min-w-0 flex-1 overflow-hidden" style={pierreTreeStyle(theme)} />
      )}
    </div>
  );
}

const SourceEditor = lazy(() => import("./source-editor"));

/** Whether the machine takes a save now: it runs, and isn't going down. */
const writable = (m: Machine) => m.state === "running" && m.desired_state === "running";

function SurfaceButton(props: { label: string; disabled?: boolean; onPress: () => void; children: ReactNode }) {
  return (
    <Tooltip>
      <TooltipTrigger
        render={<Button type="button" variant="ghost" size="icon-xs" aria-label={props.label} disabled={props.disabled} onClick={props.onPress} />}
      >
        {props.children}
      </TooltipTrigger>
      <TooltipPopup>{props.label}</TooltipPopup>
    </Tooltip>
  );
}

/**
 * A draft of the file at a snapshot, if it's text read whole; replacing one
 * that was at `older` snapshots, which a head not caught up yet may still show.
 */
async function startDraft(qc: QueryClient, machine: string, fsId: string, path: string, older: string[] = []) {
  const f = await qc.fetchQuery(machineFilesQuery(machine, fsId, path));
  const text = f.kind === "file" && !f.truncated ? (f.content ? decodeText(f.content) : "") : null;
  const draft = text === null ? undefined : await draftOf(f.content ?? "", text, f.fs_id);
  useFileDrafts.getState().setDraft(draftKey(machine, path), draft && { ...draft, older: older.filter((s) => s !== f.fs_id) });
}

/** After a save, the machine's head is the save: at once, so the edit isn't taken for a change made in the machine. */
const saved = (qc: QueryClient, machine: string) => (fsId?: string) => {
  if (fsId) qc.setQueryData<Machine>(["machine", machine], (old) => old && { ...old, head: fsId });
  void qc.invalidateQueries({ queryKey: ["machine", machine], exact: true });
};

/** Copy contents, and edit, save and stop editing (T3 Code's FilePreviewPanel actions), for a text file read whole. */
function FileActions({ machine: m, fsId, path }: { machine: Machine; fsId: string; path: string }) {
  const qc = useQueryClient();
  const media = !!mediaOf(path);
  const file = useQuery({ ...machineFilesQuery(m.id, fsId, path), enabled: !media });
  const draft = useFileDrafts((s) => s.drafts[draftKey(m.id, path)]);
  if (media) return null;
  const f = file.data;
  const text = f?.kind === "file" ? (f.content ? decodeText(f.content) : "") : null;
  const copy = () =>
    void navigator.clipboard?.writeText(draft?.text ?? text ?? "").then(
      () => showCopiedNotice("Contents copied", path),
      () => notify("Couldn't copy the contents."),
    );
  const dirty = isDirty(draft);
  return (
    <>
      {(draft || text !== null) && (
        <SurfaceButton label="Copy contents" onPress={copy}>
          <CopyIcon className="size-3.5" />
        </SurfaceButton>
      )}
      {draft ? (
        <>
          <SurfaceButton
            label={draft.saving ? "Saving…" : `Save (${MOD}S)`}
            disabled={!dirty || !!draft.saving || !writable(m)}
            onPress={() => void saveDraft(m.id, path, { onSaved: saved(qc, m.id) })}
          >
            {draft.saving ? <Spinner /> : <SaveIcon className="size-3.5" />}
          </SurfaceButton>
          <SurfaceButton label={dirty ? "Discard changes" : "Stop editing"} onPress={() => useFileDrafts.getState().setDraft(draftKey(m.id, path), undefined)}>
            <XIcon className="size-3.5" />
          </SurfaceButton>
        </>
      ) : (
        f?.kind === "file" &&
        !f.truncated &&
        text !== null && (
          <SurfaceButton label="Edit file" onPress={() => void startDraft(qc, m.id, fsId, path).catch((e) => notify(`Couldn't edit ${path}: ${errorMessage(e)}`))}>
            <PencilIcon className="size-3.5" />
          </SurfaceButton>
        )
      )}
    </>
  );
}

/**
 * A file being edited (T3 Code's EditableFileSurface): saved to the running
 * machine's workspace, not a snapshot, with what stands in the way said
 * above it (T3 Code's read-only notice): the machine isn't running, the file
 * changed in it since the edit began, or the agent is working there.
 */
function FileEditing({ machine: m, path, draft, wrap }: { machine: Machine; path: string; draft: FileDraft; wrap: boolean }) {
  const qc = useQueryClient();
  const act = useMachineAction();
  const key = draftKey(m.id, path);
  const dirty = isDirty(draft);
  const thread = useQuery({ ...threadQuery(m.thread ?? ""), enabled: !!m.thread });
  const working = thread.data?.thread.status === "running" || thread.data?.thread.status === "starting";
  // A newer head than the edit began at: has the file changed in it?
  const moved = !!m.head && m.head !== draft.fsId && !draft.older?.includes(m.head);
  const atHead = useQuery({ ...machineFilesQuery(m.id, m.head ?? "", path), enabled: moved });
  const [theirs, setTheirs] = useState<{ fsId: string; sha256: string }>();
  useEffect(() => {
    const f = atHead.data;
    if (!f || f.kind !== "file") return;
    let live = true;
    void sha256Hex(base64Bytes(f.content ?? "")).then((sha256) => live && setTheirs({ fsId: f.fs_id, sha256 }));
    return () => {
      live = false;
    };
  }, [atHead.data]);
  const changed = moved && !!theirs && theirs.fsId === m.head && theirs.sha256 !== draft.sha256;
  // Nothing typed yet: what's there now replaces it, as T3 Code's external changes do.
  const older = [...(draft.older ?? []), draft.fsId, ...(m.head ? [m.head] : [])];
  useEffect(() => {
    if (changed && !dirty && !draft.saving && m.head) void startDraft(qc, m.id, m.head, path, [...(draft.older ?? []), draft.fsId]);
  }, [changed, dirty, draft.saving, draft.older, draft.fsId, m.head, m.id, path, qc]);
  const reload = async () => {
    try {
      // What commands and terminals changed since the last checkpoint is in the next.
      const head = writable(m) ? (await checkpointMachine(m.id)).fs_id : (m.head ?? draft.fsId);
      saved(qc, m.id)(head);
      await startDraft(qc, m.id, head, path, older);
    } catch (e) {
      notify(`Couldn't reload ${path}: ${errorMessage(e)}`);
    }
  };
  const notice = (children: ReactNode, actions?: ReactNode) => (
    <FileSurfaceNotice>
      <span className="flex flex-wrap items-center gap-x-2 gap-y-1">
        <span>{children}</span>
        {actions}
      </span>
    </FileSurfaceNotice>
  );
  const small = (label: string, onClick: () => void) => (
    <Button type="button" size="micro" variant="outline" onClick={onClick}>
      {label}
    </Button>
  );
  return (
    <>
      {!writable(m) &&
        notice(
          `${m.name} is ${m.state}: resume it to save. Your edits are kept until then.`,
          m.desired_state !== "running" && m.state !== "destroyed" && small("Resume", () => act.mutate({ kind: "resume", machine: m })),
        )}
      {draft.conflict
        ? notice(`${path} changed in ${m.name} since you began editing: overwrite it with yours, or reload to take what's there.`, (
            <>
              {small("Overwrite", () => void saveDraft(m.id, path, { overwrite: true, onSaved: saved(qc, m.id) }))}
              {small("Reload", () => void reload())}
            </>
          ))
        : changed && dirty && notice(`${path} changed in ${m.name} since you began editing; saving asks before overwriting it.`, small("Reload", () => void reload()))}
      {working && notice(`The agent is working on ${m.name} and may change this file too.`)}
      <Suspense
        fallback={
          <div className="flex min-h-0 flex-1 items-center justify-center text-muted-foreground">
            <Spinner size="lg" />
          </div>
        }
      >
        <SourceEditor key={draft.opened} name={path} text={draft.text} wordWrap={wrap} onChange={(t) => useFileDrafts.getState().edit(key, t)} />
      </Suspense>
    </>
  );
}

/**
 * The Files tab, or a file's (`tab`, at `path`): the machine's head snapshot,
 * browsed and read (§13.11). A file picked opens in its own tab, where it can
 * be edited and saved to the running machine.
 */
export function FilesPanel({ machine: m, path, tab }: { machine: Machine; path?: string; tab?: string }) {
  const open = (p: string | undefined) => {
    const ui = useUi.getState();
    if (p) ui.inspectFile(m.id, p);
    else if (tab) ui.showRoot(tab);
  };
  const filePrefs = useUi((s) => s.filePrefs);
  const { wrap, explorer } = filePrefs;
  const fileLine = useUi((s) => (tab && s.fileLine?.tab === tab ? s.fileLine : undefined));
  // A line asked for shows in the source, until you switch to rendered (T3 Code's revealHandled).
  const [shownRendered, setShownRendered] = useState<number>();
  const revealing = !!fileLine && fileLine.request !== shownRendered;
  const draft = useFileDrafts((s) => (path ? s.drafts[draftKey(m.id, path)] : undefined));
  const qc = useQueryClient();
  const mode = path && !draft ? renderedMode(path) : null;
  const rendered =
    !draft &&
    !revealing &&
    (mode === "markdown" ? !!filePrefs.markdown : mode === "table" ? filePrefs.table !== false : mode === "html" && filePrefs.html !== false);
  const setWrap = (v: boolean) => useUi.getState().setFilePrefs({ wrap: v });
  const setExplorer = (v: boolean) => useUi.getState().setFilePrefs({ explorer: v });
  // A folder crumb picked shows that folder in the explorer, until another file opens.
  const [crumb, setCrumb] = useState<{ file?: string; dir: string }>();
  if (!m.workspace)
    return <Centered>{m.name} keeps its files on its host; only machines with a workspace can be browsed.</Centered>;
  if (!m.head) return <Centered>No snapshots yet.</Centered>;
  const showExplorer = explorer || !path;
  const selected = crumb && crumb.file === path ? crumb.dir : path;
  const navigate = (dir: string) => {
    if (!dir) return open(undefined);
    setCrumb({ file: path, dir });
    setExplorer(true);
  };
  // mod+S saves what's edited here (T3 Code saves as you type; here it's asked for).
  const onKeyDownCapture = (e: ReactKeyboardEvent) => {
    if (!draft || !path || !isMod(e) || e.shiftKey || e.altKey || e.key.toLowerCase() !== "s") return;
    e.preventDefault();
    e.stopPropagation();
    if (isDirty(draft) && writable(m)) void saveDraft(m.id, path, { onSaved: saved(qc, m.id) });
  };
  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden bg-background" data-file-editor={draft ? "" : undefined} onKeyDownCapture={onKeyDownCapture}>
      <div className={SUBHEADER} data-surface-subheader>
        <ScrollArea radius="none" hideScrollbars scrollFade className="min-w-0 flex-1">
          <div className="flex h-full w-max min-w-full items-center text-xs">
            <Breadcrumbs machine={m.id} fsId={m.head} root={m.name} path={path ?? ""} onNavigate={navigate} onOpenFile={open} />
          </div>
        </ScrollArea>
        {mode && (
          <SurfaceAction label={renderedToggleLabel(mode, rendered)} pressed={rendered} onPress={() => {
              setShownRendered(fileLine?.request);
              useUi.getState().setFilePrefs({ [mode]: !rendered });
            }}
          >
            {rendered ? <Code2 className="size-3.5" /> : mode === "table" ? <Table2 className="size-3.5" /> : <Eye className="size-3.5" />}
          </SurfaceAction>
        )}
        {path && <FileActions machine={m} fsId={m.head} path={path} />}
        {path && !rendered && (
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
            {draft ? (
              <FileEditing machine={m} path={path} draft={draft} wrap={wrap} />
            ) : (
              <FilePreview
                key={`${m.head}:${path}`}
                machine={m.id}
                fsId={m.head}
                path={path}
                wrap={wrap}
                rendered={rendered}
                line={fileLine?.line}
                request={fileLine?.request}
              />
            )}
          </div>
        )}
        {showExplorer && (
          <aside
            aria-label="File explorer"
            className={cn("relative flex min-h-0 min-w-0 shrink-0 bg-background", path ? "w-64 border-l border-border/60" : "flex-1")}
          >
            <FileBrowser machine={m} fsId={m.head} selectedPath={selected} onOpenFile={open} />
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

