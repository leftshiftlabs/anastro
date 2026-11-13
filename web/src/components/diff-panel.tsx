// T3 Code's DiffPanel (MIT; see THIRD_PARTY_NOTICES.md): components/DiffPanel.tsx,
// DiffPanelShell.tsx, DiffFilePathCopyButton.tsx, chat/DiffStatLabel.tsx and
// diffs/useCodeViewFileReveal.ts, on a machine's snapshots (§13.11) instead of git.
import type { CodeViewDiffItem, CodeViewItem, CodeViewScrollTarget, FileDiffMetadata, SelectedLineRange } from "@pierre/diffs";
import { useQueries, useQuery, useQueryClient } from "@tanstack/react-query";
import {
  Check,
  ChevronDown,
  ChevronDownIcon,
  ChevronRight,
  ChevronsDownUp,
  ChevronsUpDown,
  Columns2Icon,
  Copy,
  FolderTreeIcon,
  InfoIcon,
  FlaskConicalOffIcon,
  PilcrowIcon,
  RotateCwIcon,
  Rows3Icon,
  TextWrapIcon,
} from "lucide-react";
import { memo, type ReactNode, useEffect, useMemo, useRef, useState } from "react";
import { entriesQuery, machineDiffQuery, machineHistoryQuery } from "@/api/queries";
import type { FsDiff, Machine } from "@/api/types";
import { buildFileDiffIdentityKey, fnv1a32, getDiffLineStat, getRenderablePatch, resolveFileDiffPath, DIFF_THEMES } from "@/lib/diff-rendering";
import { codeContext } from "@/lib/chat-context";
import { diffSelection } from "@/lib/diff-comments";
import { type DiffScope, diffScopes, machineCalls, selectScope } from "@/lib/diff-scopes";
import { diffFileTreeEntries } from "@/lib/file-tree";
import { ago, fullStamp, stamp } from "@/lib/format";
import { gitPatch, pendingChanges, pendingFileDiff } from "@/lib/fs-patch";
import { isTestFile, updateSettings, useSettings } from "@/lib/settings";
import { useUi } from "@/lib/store";
import { cn } from "@/lib/utils";
import { GitCommit } from "./git-commit";
import { DiffFileTree } from "./diff-file-tree";
import { type LineCommentGroup, selectionSide, useLineComments } from "./line-comments";
import { PREFERRED_HIGHLIGHTER, StyledDiffCodeView } from "./pierre";
import { Button } from "./ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
  DropdownMenuTrigger,
} from "./ui/menu";
import { RefreshIcon } from "./ui/refresh-icon";
import { Skeleton } from "./ui/skeleton";
import { Toggle } from "./ui/toggle";
import { ToggleGroup, Toggle as ToggleGroupItem } from "./ui/toggle-group";
import { Tooltip, TooltipPopup, TooltipTrigger } from "./ui/tooltip";

export function formatCompactDiffCount(value: number): string {
  if (value < 1000) return String(value);
  if (value < 999_500) {
    const k = value / 1000;
    return `${k < 10 ? k.toFixed(1).replace(/\.0$/, "") : Math.round(k)}k`;
  }
  const m = value / 1_000_000;
  return `${m < 10 ? m.toFixed(1).replace(/\.0$/, "") : Math.round(m)}m`;
}

/** `+12 −4`, the lines a diff adds and removes. */
export const DiffStatLabel = memo(function DiffStatLabel(props: {
  additions: number;
  deletions: number;
  className?: string;
  layout?: "aligned" | "inline";
}) {
  const { additions, deletions, className, layout = "aligned" } = props;
  return (
    <span
      role="group"
      aria-label={`${additions} additions, ${deletions} deletions`}
      className={cn(
        layout === "inline"
          ? "inline-flex items-center gap-1 tabular-nums align-middle"
          : "inline-grid grid-cols-[4ch_4ch] gap-2 text-right tabular-nums align-middle",
        className,
      )}
    >
      <span aria-hidden="true" className="font-mono text-diff-addition-foreground">
        +{formatCompactDiffCount(additions)}
      </span>
      <span aria-hidden="true" className="font-mono text-diff-deletion-foreground">
        -{formatCompactDiffCount(deletions)}
      </span>
    </span>
  );
});

function DiffPanelHeader({ children }: { children: ReactNode }) {
  return (
    <div
      className="flex h-10 min-h-10 shrink-0 items-center justify-between gap-2 border-b border-border/60 bg-background px-4 in-data-[preview-panel-mode=inline]:mb-3 in-data-[preview-panel-mode=inline]:h-7 in-data-[preview-panel-mode=inline]:min-h-7 in-data-[preview-panel-mode=inline]:border-b-transparent"
      data-surface-subheader
    >
      {children}
    </div>
  );
}

function DiffFileHeaderSkeleton({ titleWidth }: { titleWidth: "short" | "medium" | "long" }) {
  return (
    <div className="flex h-8 items-center gap-2 px-2 pr-3">
      <div className="flex size-5 shrink-0 items-center justify-center">
        <Skeleton className="size-2.5" />
      </div>
      <Skeleton className="size-5 shrink-0" />
      <Skeleton
        className={cn(
          "h-3 rounded-full",
          titleWidth === "short" ? "w-2/5 max-w-52" : titleWidth === "medium" ? "w-1/2 max-w-64" : "w-3/5 max-w-72",
        )}
      />
      <div className="ml-auto flex shrink-0 items-center gap-2">
        <Skeleton className="h-3 w-5 rounded-full" />
        <Skeleton className="h-3 w-5 rounded-full" />
      </div>
    </div>
  );
}

function DiffCodeLineSkeleton({ width }: { width: "short" | "medium" | "long" }) {
  return (
    <div className="flex items-center gap-3">
      <Skeleton className="h-2.5 w-5 shrink-0 rounded-full" />
      <Skeleton className={cn("h-2.5 rounded-full", width === "short" ? "w-3/5" : width === "medium" ? "w-2/3" : "w-4/5")} />
    </div>
  );
}

export function DiffPanelLoadingState({ label }: { label: string }) {
  return (
    <div className="min-h-0 flex-1 overflow-hidden bg-background" role="status" aria-live="polite" aria-label={label}>
      <DiffFileHeaderSkeleton titleWidth="medium" />
      <div className="flex h-6 items-center gap-2 px-2 pr-3">
        <div className="h-px flex-1 bg-border/40" />
        <Skeleton className="h-2.5 w-24 rounded-full" />
        <div className="h-px flex-1 bg-border/40" />
      </div>
      <div className="space-y-2 px-3 py-2">
        <DiffCodeLineSkeleton width="medium" />
        <DiffCodeLineSkeleton width="long" />
        <DiffCodeLineSkeleton width="short" />
      </div>
      <DiffFileHeaderSkeleton titleWidth="short" />
      <DiffFileHeaderSkeleton titleWidth="long" />
      <span className="sr-only">{label}</span>
    </div>
  );
}

function Notice({ children }: { children: ReactNode }) {
  return (
    <p className="shrink-0 border-b border-border/70 bg-muted/40 px-3 py-1.5 text-2xs text-muted-foreground">{children}</p>
  );
}

function Centered({ children }: { children: ReactNode }) {
  return (
    <div className="flex flex-1 items-center justify-center px-5 text-center text-xs text-muted-foreground/70">
      {children}
    </div>
  );
}

function DiffFilePathCopyButton({ filePath }: { filePath: string }) {
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const t = setTimeout(() => setCopied(false), 1500);
    return () => clearTimeout(t);
  }, [copied]);
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <Button
            size="icon-micro"
            variant="ghost-muted"
            aria-label="Copy file path"
            onClick={(event) => {
              event.stopPropagation();
              void navigator.clipboard?.writeText(filePath).then(() => setCopied(true));
            }}
          />
        }
      >
        {copied ? <Check className="size-3 text-success" /> : <Copy className="size-3" />}
      </TooltipTrigger>
      <TooltipPopup>
        <p>{copied ? "Copied" : "Copy path"}</p>
      </TooltipPopup>
    </Tooltip>
  );
}

/** A file loaded on its own (T3 Code's DiffFileStatus): failed, to retry; or too large to show in full. */
function DiffFileStatus({ error, truncated, retry }: { error?: boolean; truncated?: boolean; retry: () => void }) {
  if (!error && !truncated) return null;
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <Button
            size="icon-micro"
            variant="ghost-muted"
            aria-label={error ? "Retry loading diff" : "Partial diff preview"}
            onClick={(event) => {
              event.stopPropagation();
              if (error) retry();
            }}
          />
        }
      >
        {error ? <RotateCwIcon className="size-3" /> : <InfoIcon className="size-3" />}
      </TooltipTrigger>
      <TooltipPopup>{error ? "Retry loading diff" : "This file is too large to show in full."}</TooltipPopup>
    </Tooltip>
  );
}

/** Asks for the next files as it nears the view (T3 Code's DiffFileLoadingBoundary). */
function DiffFileLoadingBoundary({ load, count }: { load: () => void; count: number }) {
  const ref = useRef<HTMLDivElement>(null);
  const loadRef = useRef(load);
  loadRef.current = load;
  useEffect(() => {
    if (!ref.current) return;
    const observer = new IntersectionObserver((entries) => {
      if (entries.some((e) => e.isIntersecting)) loadRef.current();
    }, { rootMargin: "600px" });
    observer.observe(ref.current);
    return () => observer.disconnect();
  }, [count]);
  return (
    <div ref={ref} role="status" aria-label="Loading diff…">
      {Array.from({ length: Math.min(count, 4) }, (_, i) => (
        <div key={i} aria-hidden className="border-b border-border/40">
          <DiffFileHeaderSkeleton titleWidth="medium" />
        </div>
      ))}
    </div>
  );
}

function DiffFileCollapseToggle({
  filePath,
  collapsed,
  unavailable,
  onToggle,
}: {
  filePath: string;
  collapsed: boolean;
  unavailable?: boolean;
  onToggle: () => void;
}) {
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <Button
            size="icon-micro"
            variant="ghost"
            className="-ms-0.5"
            aria-label={collapsed ? `Expand ${filePath}` : `Collapse ${filePath}`}
            aria-expanded={!collapsed}
            disabled={unavailable}
            onClick={(event) => {
              event.stopPropagation();
              onToggle();
            }}
          />
        }
      >
        {collapsed ? (
          <ChevronRight className="size-4 text-muted-foreground/80" />
        ) : (
          <ChevronDown className="size-4 text-muted-foreground/80" />
        )}
      </TooltipTrigger>
      <TooltipPopup side="top">{collapsed ? "Expand diff" : "Collapse diff"}</TooltipPopup>
    </Tooltip>
  );
}

type Reveal = {
  attach(next: { getInstance(): object | undefined; getItem(id: string): object | undefined; scrollTo(t: CodeViewScrollTarget): void } | null): void;
  request(id: string): void;
  flush(): void;
};

/** Scrolls the code view to a file once it holds it (T3 Code's useCodeViewFileReveal). */
function createReveal(): Reveal {
  let viewer: Parameters<Reveal["attach"]>[0] = null;
  let pending: string | null = null;
  const flush = () => {
    if (pending === null || viewer === null) return;
    if (!viewer.getInstance() || viewer.getItem(pending) === undefined) return;
    viewer.scrollTo({ type: "item", id: pending, align: "start" });
    pending = null;
  };
  return {
    attach(next) {
      if (viewer !== null && next !== viewer) pending = null;
      viewer = next;
      flush();
    },
    request(id) {
      pending = id;
      flush();
    },
    flush,
  };
}

function ScopeMenu({ scope, scopes, onSelect }: { scope?: DiffScope; scopes: ReturnType<typeof diffScopes>; onSelect: (s: DiffScope) => void }) {
  const all = [scopes.latest, scopes.all, ...scopes.turns, ...scopes.calls, ...scopes.snapshots].filter(
    (s): s is DiffScope => !!s,
  );
  const pick = (key: unknown) => {
    const s = all.find((x) => x.key === key);
    if (s) onSelect(s);
  };
  const label = scope?.label ?? "No changes";
  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        render={<Button size="xs" variant="secondary" />}
        className="max-w-full min-w-0"
        aria-label={`Diff scope: ${label}`}
        disabled={all.length === 0}
      >
        <span className="truncate">{label}</span>
        <ChevronDownIcon className="size-3.5 shrink-0 opacity-70" />
      </DropdownMenuTrigger>
      <DropdownMenuContent align="start">
        <DropdownMenuRadioGroup value={scope?.key ?? ""} onValueChange={pick}>
          {scopes.all && (
            <DropdownMenuRadioItem value="all" closeOnClick>
              <span>All changes</span>
            </DropdownMenuRadioItem>
          )}
          {scopes.latest && (
            <DropdownMenuRadioItem value="latest" closeOnClick>
              <span>{scopes.latest.label}</span>
            </DropdownMenuRadioItem>
          )}
        </DropdownMenuRadioGroup>
        {scopes.turns.length > 0 && (
          <DropdownMenuSub>
            <DropdownMenuSubTrigger>Turn</DropdownMenuSubTrigger>
            <DropdownMenuSubContent className="max-h-80">
              <DropdownMenuRadioGroup value={scope?.key ?? ""} onValueChange={pick}>
                {scopes.turns.map((t) => (
                  <DropdownMenuRadioItem key={t.key} value={t.key} closeOnClick>
                    <span className="flex items-center gap-2">
                      <span>{t.label}</span>
                      <span className="ml-auto text-xs tabular-nums text-muted-foreground">{t.detail}</span>
                      {t.done !== undefined && (
                        <span className="text-xs tabular-nums text-muted-foreground" title={fullStamp(t.done)}>
                          {stamp(t.done)}
                        </span>
                      )}
                    </span>
                  </DropdownMenuRadioItem>
                ))}
              </DropdownMenuRadioGroup>
            </DropdownMenuSubContent>
          </DropdownMenuSub>
        )}
        {scopes.calls.length > 0 && (
          <DropdownMenuSub>
            <DropdownMenuSubTrigger>Calls</DropdownMenuSubTrigger>
            <DropdownMenuSubContent className="max-h-80 max-w-96">
              <DropdownMenuRadioGroup value={scope?.key ?? ""} onValueChange={pick}>
                {scopes.calls.map((c) => (
                  <DropdownMenuRadioItem key={c.key} value={c.key} closeOnClick>
                    <span className="flex min-w-0 items-center gap-3">
                      <span className="min-w-0 flex-1 truncate font-mono text-xs">{c.label}</span>
                      <span className="shrink-0 text-xs tabular-nums text-muted-foreground">{c.detail}</span>
                    </span>
                  </DropdownMenuRadioItem>
                ))}
              </DropdownMenuRadioGroup>
            </DropdownMenuSubContent>
          </DropdownMenuSub>
        )}
        {scopes.snapshots.length > 0 && (
          <DropdownMenuSub>
            <DropdownMenuSubTrigger>Snapshots</DropdownMenuSubTrigger>
            <DropdownMenuSubContent className="max-h-80 max-w-96">
              <DropdownMenuRadioGroup value={scope?.key ?? ""} onValueChange={pick}>
                {scopes.snapshots.map((s) => (
                  <DropdownMenuRadioItem key={s.key} value={s.key} closeOnClick>
                    <span className="flex min-w-0 items-center gap-3">
                      <span className="min-w-0 flex-1 truncate font-mono text-xs">{s.label}</span>
                      {s.detail && <span className="shrink-0 text-xs text-muted-foreground">{s.detail}</span>}
                      <span className="shrink-0 text-xs tabular-nums text-muted-foreground">{s.at ? ago(s.at) : ""}</span>
                    </span>
                  </DropdownMenuRadioItem>
                ))}
              </DropdownMenuRadioGroup>
            </DropdownMenuSubContent>
          </DropdownMenuSub>
        )}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

type PendingFile = {
  path: string;
  key: string;
  fileDiff: FileDiffMetadata;
  loaded: boolean;
  /** Loaded, or failed. */
  settled: boolean;
  /** No hunks to show yet, so it can't be opened. */
  unavailable: boolean;
  error: boolean;
  truncated: boolean;
  retry: () => void;
};

const PENDING_BATCH = 4;
const parsedFiles = new WeakMap<FsDiff, FileDiffMetadata | null>();

function parsedFile(d: FsDiff, path: string): FileDiffMetadata | null {
  let f = parsedFiles.get(d);
  if (f === undefined) {
    const p = getRenderablePatch(gitPatch(d), `diff:${d.from}:${d.to}:${path}`);
    f = (p?.kind === "files" ? p.files.find((x) => resolveFileDiffPath(x) === path) : undefined) ?? null;
    parsedFiles.set(d, f);
  }
  return f;
}

/**
 * A truncated diff's files past its cap, each asked for alone (`path`) the
 * first few at once, then as the view nears them or one is revealed (T3
 * Code's useReviewFilePatches).
 */
function usePendingFiles(machine: string, d: FsDiff | undefined, ignoreWhitespace: boolean | undefined) {
  const changes = useMemo(() => (d ? pendingChanges(d) : []), [d]);
  const scope = d ? `${d.from}..${d.to}:${ignoreWhitespace ? "w" : ""}` : "";
  const [requested, setRequested] = useState<{ scope: string; paths: ReadonlySet<string> }>({ scope: "", paths: new Set() });
  const asked = requested.scope === scope ? requested.paths : new Set(changes.slice(0, PENDING_BATCH).map((c) => c.path));
  const results = useQueries({
    queries: changes.map((c) => ({
      ...machineDiffQuery(machine, d?.from ?? "", d?.to, null, { ignoreWhitespace, path: c.path }),
      enabled: asked.has(c.path),
    })),
  });
  const request = (paths: string[]) => {
    const add = paths.filter((p) => !asked.has(p));
    if (add.length) setRequested({ scope, paths: new Set([...asked, ...add]) });
  };
  const files = changes.map((c, i): PendingFile => {
    const r = results[i];
    const placeholder = pendingFileDiff(c);
    const file = r.data ? parsedFile(r.data, c.path) : null;
    return {
      path: c.path,
      key: buildFileDiffIdentityKey(placeholder),
      fileDiff: file ?? placeholder,
      loaded: !!file,
      settled: r.isSuccess || r.isError,
      unavailable: !file,
      error: r.isError || (r.isSuccess && !file),
      truncated: !!r.data?.truncated,
      retry: () => void r.refetch(),
    };
  });
  const loadNext = () => request(changes.filter((c) => !asked.has(c.path)).slice(0, PENDING_BATCH).map((c) => c.path));
  return { changes, files, request, loadNext };
}

/**
 * The Diff tab (§15.3 turn diff): a machine's change between two snapshots,
 * picked from the attached thread's turns and calls or the machine's history.
 */
export function DiffPanel({ machine: m }: { machine: Machine }) {
  const theme = useUi((s) => s.theme);
  const prefs = useUi((s) => s.diffPrefs);
  const setPrefs = useUi((s) => s.setDiffPrefs);
  const target = useUi((s) => s.diff);
  const thread = useUi((s) => s.thread);
  const [selectedLines, setSelectedLines] = useState<{ id: string; range: SelectedLineRange } | null>(null);
  const comments = useLineComments(thread, () => setSelectedLines(null));
  const entries = useQuery({ ...entriesQuery(m.thread ?? ""), enabled: !!m.thread });
  const history = useQuery({ ...machineHistoryQuery(m.id, m.head), enabled: !!m.workspace });
  const scopes = useMemo(
    () => diffScopes(entries.data ? machineCalls(entries.data.entries, m) : [], history.data ?? []),
    [entries.data, history.data, m],
  );
  const scope = selectScope(scopes, m.id, target);
  const diff = useQuery({
    ...machineDiffQuery(m.id, scope?.from ?? "", scope?.to, m.head, { ignoreWhitespace: prefs.ignoreWhitespace }),
    enabled: !!scope,
  });
  const later = usePendingFiles(m.id, diff.data, prefs.ignoreWhitespace);
  const patch = useMemo(() => {
    if (!diff.data) return null;
    const past = new Set(later.changes.map((c) => c.path));
    const changes = diff.data.changes.filter((c) => !past.has(c.path));
    return getRenderablePatch(gitPatch({ changes, diff: diff.data.diff }), `diff:${m.id}:${diff.data.from}:${diff.data.to}`);
  }, [diff.data, later.changes, m.id]);
  const qc = useQueryClient();
  const refreshing = entries.isFetching || history.isFetching || diff.isFetching;
  // Turns and snapshots taken since, and the head's diff again (T3 Code's refresh, also on focus).
  const refresh = () => {
    void qc.invalidateQueries({ queryKey: ["machine", m.id], exact: true });
    if (m.thread) void entries.refetch();
    if (m.workspace) void history.refetch();
    if (scope) void diff.refetch();
  };
  const refreshRef = useRef(refresh);
  refreshRef.current = refresh;
  useEffect(() => {
    const onFocus = () => refreshRef.current();
    window.addEventListener("focus", onFocus);
    return () => window.removeEventListener("focus", onFocus);
  }, []);
  const scopeKey = scope ? `${scope.from}..${scope.to ?? "head"}` : "";

  const [collapsed, setCollapsed] = useState<{ scope: string; keys: ReadonlySet<string> }>({ scope: "", keys: new Set() });
  const allFiles: { fileDiff: FileDiffMetadata; key: string; path: string; later?: PendingFile }[] = [
    ...(patch?.kind === "files" ? patch.files : []).map((f) => ({ fileDiff: f, key: buildFileDiffIdentityKey(f), path: resolveFileDiffPath(f) })),
    ...later.files.map((f) => ({ fileDiff: f.fileDiff, key: f.key, path: f.path, later: f })),
  ];
  // T3 Code's hide test files: tests and their fixtures left out, unless you ask for one.
  const hideTests = useSettings((s) => s.hideTestFiles);
  const testFiles = allFiles.filter((f) => isTestFile(f.path)).length;
  const entriesByKey = hideTests ? allFiles.filter((f) => !isTestFile(f.path) || f.path === target?.path) : allFiles;
  const files = entriesByKey.map((f) => f.fileDiff);
  const collapsedKeys =
    collapsed.scope === scopeKey ? collapsed.keys : new Set<string>(prefs.collapsed ? entriesByKey.map((f) => f.key) : []);
  const setCollapsedKeys = (update: (keys: ReadonlySet<string>) => ReadonlySet<string>) =>
    setCollapsed({ scope: scopeKey, keys: update(collapsedKeys) });
  const allCollapsed = entriesByKey.length > 0 && entriesByKey.every((f) => collapsedKeys.has(f.key) || f.later?.unavailable);
  const toggle = (key: string) =>
    setCollapsedKeys((keys) => {
      const next = new Set(keys);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });

  const [reveal] = useState(createReveal);
  const revealFile = (path: string) => {
    const file = entriesByKey.find((f) => f.path === path);
    if (!file) return false;
    if (file.later && !file.later.settled) later.request([path]);
    setCollapsedKeys((keys) => {
      const next = new Set(keys);
      next.delete(file.key);
      return next;
    });
    reveal.request(file.key);
    return true;
  };
  // A file the chat asked for: tried as the diff loads, then not again until it asks again.
  const revealed = useRef<string | null>(null);
  useEffect(() => {
    if (!target?.path || target.machine !== m.id) return;
    const key = `${scopeKey}:${target.path}:${target.request ?? 0}`;
    if (revealed.current === key) return;
    if (revealFile(target.path)) revealed.current = key;
  });

  const choose = (s: DiffScope) =>
    useUi.getState().setDiff(s.key === "latest" ? undefined : { machine: m.id, from: s.from, to: s.to });

  // A file past the cap shows once it's loaded or failed; those still to come wait under the last.
  const items: CodeViewDiffItem<LineCommentGroup>[] = entriesByKey
    .filter((f) => !f.later || f.later.settled)
    .map(({ fileDiff, key, later: l }) => {
      const isCollapsed = collapsedKeys.has(key) || !!l?.unavailable;
      const at = `${scopeKey}:${key}`;
      return {
        id: key,
        type: "diff",
        fileDiff,
        collapsed: isCollapsed,
        annotations: comments.annotations(at),
        version: fnv1a32(`${key}:${isCollapsed ? 1 : 0}:${l?.loaded ? 1 : 0}:${comments.signature(at)}`),
      };
    });
  const unsettled = later.files.filter((f) => !f.settled).length;
  const stat = getDiffLineStat(files);
  const byKey = new Map(entriesByKey.map((f) => [f.key, f]));

  // A comment on lines picked in the gutter goes into the thread's draft (T3 Code's AnnotatableCodeView).
  const beginComment = (range: SelectedLineRange | null, context: { item: CodeViewItem<LineCommentGroup> }) => {
    const item = context.item;
    const f = item.type === "diff" ? byKey.get(item.id) : undefined;
    const lines = f && range ? diffSelection(f.fileDiff, range) : null;
    if (!f || !range || !lines) return;
    comments.begin({
      item: `${scopeKey}:${f.key}`,
      side: selectionSide(range),
      line: range.end,
      rangeLabel: lines.rangeLabel,
      context: codeContext(f.path, lines.start, lines.end, lines.diff, "diff"),
    });
  };

  const header = (
    <DiffPanelHeader>
      <div className="flex min-w-0 flex-1 items-center gap-3">
        <ScopeMenu scope={scope} scopes={scopes} onSelect={choose} />
      </div>
      <div className="flex shrink-0 items-center gap-1">
        <GitCommit machine={m.id} />
        {files.length > 0 && (
          <DiffStatLabel additions={stat.additions} deletions={stat.deletions} className="mr-1 text-2xs" layout="inline" />
        )}
        {m.workspace && (
          <Tooltip>
            <TooltipTrigger
              render={
                <Button
                  type="button"
                  size="icon-sm"
                  variant="ghost"
                  aria-label={refreshing ? "Refreshing diff" : "Refresh diff"}
                  onClick={refresh}
                />
              }
            >
              <RefreshIcon size="sm" refreshing={refreshing} />
            </TooltipTrigger>
            <TooltipPopup side="top">{refreshing ? "Refreshing diff…" : "Refresh diff"}</TooltipPopup>
          </Tooltip>
        )}
        {files.length > 0 && (
          <Tooltip>
            <TooltipTrigger
              render={
                <Button
                  type="button"
                  size="icon-sm"
                  variant="ghost"
                  aria-label={allCollapsed ? "Expand all files" : "Collapse all files"}
                  onClick={() => setCollapsedKeys(() => (allCollapsed ? new Set() : new Set(entriesByKey.map((f) => f.key))))}
                />
              }
            >
              {allCollapsed ? <ChevronsUpDown className="size-3.5" /> : <ChevronsDownUp className="size-3.5" />}
            </TooltipTrigger>
            <TooltipPopup side="top">{allCollapsed ? "Expand all files" : "Collapse all files"}</TooltipPopup>
          </Tooltip>
        )}
        <ToggleGroup
          aria-label="Diff layout"
          className="shrink-0"
          variant="segmented"
          value={[prefs.layout]}
          onValueChange={(value) => {
            const next = value[0];
            if (next === "stacked" || next === "split") setPrefs({ layout: next });
          }}
        >
          <ToggleGroupItem aria-label="Stacked diff view" value="stacked">
            <Rows3Icon className="size-3.5" />
          </ToggleGroupItem>
          <ToggleGroupItem aria-label="Split diff view" value="split">
            <Columns2Icon className="size-3.5" />
          </ToggleGroupItem>
        </ToggleGroup>
        <Tooltip>
          <TooltipTrigger
            render={
              <Toggle
                aria-label={prefs.wrap ? "Disable diff line wrapping" : "Enable diff line wrapping"}
                variant="ghost"
                size="sm"
                pressed={prefs.wrap}
                onPressedChange={(pressed) => setPrefs({ wrap: Boolean(pressed) })}
              />
            }
          >
            <TextWrapIcon className="size-3.5" />
          </TooltipTrigger>
          <TooltipPopup side="top">{prefs.wrap ? "Disable line wrapping" : "Enable line wrapping"}</TooltipPopup>
        </Tooltip>
        <Tooltip>
          <TooltipTrigger
            render={
              <Toggle
                aria-label={prefs.ignoreWhitespace ? "Show whitespace changes" : "Hide whitespace changes"}
                variant="ghost"
                size="sm"
                pressed={!!prefs.ignoreWhitespace}
                onPressedChange={(pressed) => setPrefs({ ignoreWhitespace: Boolean(pressed) })}
              />
            }
          >
            <PilcrowIcon className="size-3.5" />
          </TooltipTrigger>
          <TooltipPopup side="top">{prefs.ignoreWhitespace ? "Show whitespace changes" : "Hide whitespace changes"}</TooltipPopup>
        </Tooltip>
        {testFiles > 0 && (
          <Tooltip>
            <TooltipTrigger
              render={
                <Toggle
                  aria-label="Hide test files"
                  variant="ghost"
                  size="sm"
                  pressed={hideTests}
                  onPressedChange={(pressed) => updateSettings({ hideTestFiles: Boolean(pressed) })}
                />
              }
            >
              <FlaskConicalOffIcon className="size-3.5" />
            </TooltipTrigger>
            <TooltipPopup side="top">
              {hideTests ? `Show ${testFiles} hidden test ${testFiles === 1 ? "file" : "files"}` : "Hide test files"}
            </TooltipPopup>
          </Tooltip>
        )}
        {files.length > 0 && (
          <Tooltip>
            <TooltipTrigger
              render={
                <Toggle
                  aria-label={prefs.tree ? "Hide file tree" : "Show file tree"}
                  variant="ghost"
                  size="sm"
                  pressed={prefs.tree}
                  onPressedChange={(pressed) => setPrefs({ tree: Boolean(pressed) })}
                />
              }
            >
              <FolderTreeIcon className="size-3.5" />
            </TooltipTrigger>
            <TooltipPopup side="top">{prefs.tree ? "Hide file tree" : "Show file tree"}</TooltipPopup>
          </Tooltip>
        )}
      </div>
    </DiffPanelHeader>
  );

  let body: ReactNode;
  if (!m.workspace) body = <Centered>{m.name} keeps its files on its host, so it has no snapshots to compare.</Centered>;
  else if (history.isPending || (m.thread && entries.isPending)) body = <DiffPanelLoadingState label="Loading snapshots..." />;
  else if (!scope) body = <Centered>No snapshots yet.</Centered>;
  else if (diff.isPending) body = <DiffPanelLoadingState label="Loading changes..." />;
  else if (diff.isError)
    body = (
      <div className="flex flex-1 flex-col items-center justify-center gap-3 px-6 text-center text-xs" role="alert">
        <p className="text-destructive">{diff.error.message}</p>
        <Button size="xs" variant="outline" onClick={() => void diff.refetch()}>
          Try again
        </Button>
      </div>
    );
  else if (!patch && later.files.length === 0) body = <Centered>No net changes in this selection.</Centered>;
  else if (patch?.kind === "raw")
    body = (
      <div className="min-h-0 flex-1 overflow-auto p-2">
        <div className="space-y-2">
          <p className="text-2xs text-muted-foreground/75">{patch.reason}</p>
          <pre
            className={cn(
              "rounded-md border border-border/70 bg-background/70 p-3 font-mono text-2xs leading-relaxed text-muted-foreground/90",
              prefs.wrap ? "overflow-auto whitespace-pre-wrap wrap-break-word" : "overflow-auto",
            )}
          >
            {patch.text}
          </pre>
        </div>
      </div>
    );
  else
    body = (
      <div className="flex min-h-0 flex-1 overflow-hidden">
        <div
          className="min-h-0 min-w-0 flex-1"
          onClickCapture={(event) => {
            const path = event.nativeEvent.composedPath?.() ?? [];
            // Header buttons own their clicks; bubbling a chevron click would toggle twice.
            if (path.some((n) => n instanceof HTMLButtonElement || n instanceof HTMLAnchorElement)) return;
            const title = path.find((n): n is HTMLElement => n instanceof HTMLElement && n.hasAttribute("data-title"));
            const file = entriesByKey.find((f) => f.path === title?.textContent);
            if (file && file.fileDiff.type !== "deleted") {
              useUi.getState().inspectFile(m.id, file.path);
              return;
            }
            const headerEl = path.find((n): n is HTMLElement => n instanceof HTMLElement && n.hasAttribute("data-diffs-header"));
            const name = headerEl?.querySelector("[data-title]")?.textContent;
            const headerFile = entriesByKey.find((f) => f.path === name);
            if (headerFile && !headerFile.later?.unavailable) toggle(headerFile.key);
          }}
        >
          <StyledDiffCodeView
            key={scopeKey}
            viewerRef={reveal.attach}
            className="h-full min-h-0 overflow-auto"
            items={items}
            renderCodeViewFooter={() => (unsettled > 0 ? <DiffFileLoadingBoundary load={later.loadNext} count={unsettled} /> : null)}
            renderHeaderPrefix={(item) => {
              const f = byKey.get(item.id);
              return f ? (
                <DiffFileCollapseToggle
                  filePath={f.path}
                  collapsed={item.collapsed === true}
                  unavailable={f.later?.unavailable}
                  onToggle={() => toggle(f.key)}
                />
              ) : null;
            }}
            renderHeaderFilenameSuffix={(item) => {
              const f = byKey.get(item.id);
              return f ? (
                <span data-diff-copy-path className="inline-flex">
                  <DiffFilePathCopyButton filePath={f.path} />
                  {f.later && <DiffFileStatus error={f.later.error} truncated={f.later.truncated} retry={f.later.retry} />}
                </span>
              ) : null;
            }}
            selectedLines={selectedLines}
            onSelectedLinesChange={setSelectedLines}
            renderAnnotation={(...[annotation]) => comments.render(annotation.metadata)}
            options={{
              diffStyle: prefs.layout === "split" ? "split" : "unified",
              lineDiffType: "none",
              overflow: prefs.wrap ? "wrap" : "scroll",
              theme: DIFF_THEMES,
              preferredHighlighter: PREFERRED_HIGHLIGHTER,
              themeType: theme,
              stickyHeaders: true,
              onPostRender: reveal.flush,
              enableGutterUtility: comments.enabled && !comments.writing,
              enableLineSelection: comments.enabled && !comments.writing,
              onGutterUtilityClick: beginComment,
            }}
          />
        </div>
        {prefs.tree && (
          <aside aria-label="Changed files" className="relative flex min-h-0 w-64 min-w-0 shrink-0 border-l border-border/60 bg-background">
            <DiffFileTree
              ariaLabel={`${scope?.label ?? "Diff"} files`}
              entries={diffFileTreeEntries(files)}
              selectedPath={target?.machine === m.id ? (target.path ?? null) : null}
              revealRequestId={target?.request}
              onSelectFile={revealFile}
            />
          </aside>
        )}
      </div>
    );

  return (
    <div className="flex h-full min-h-0 min-w-0 flex-col bg-background">
      {header}
      {diff.data?.truncated && later.files.length === 0 && <Notice>This preview exceeds the size limit. Changes shown are incomplete.</Notice>}
      {body}
    </div>
  );
}

