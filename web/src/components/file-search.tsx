// Go to file (mod+P) and search in files (mod+Shift+F) on the thread's
// machine, as T3 Code's ProjectFilePicker and ProjectContentSearchDialog
// (MIT; see THIRD_PARTY_NOTICES.md): its workspace at its latest snapshot,
// searched on a worker host; a pick opens in the panel's file tab.
import { queryOptions, useQuery } from "@tanstack/react-query";
import { useParams } from "@tanstack/react-router";
import { ArrowDownIcon, ArrowUpIcon, FileIcon } from "lucide-react";
import { lazy, type ReactNode, Suspense, useEffect, useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { machineFileSearchQuery, machinesQuery } from "@/api/queries";
import type { FsMatch, Machine } from "@/api/types";
import { matches } from "@/lib/keybindings";
import { registerSensitiveStateCleanup } from "@/lib/account-generation";
import { useUi } from "@/lib/store";
import { cn } from "@/lib/utils";
import { Command, CommandCollection, CommandDialog, CommandDialogPopup, CommandFooter, CommandGroup, CommandGroupLabel, CommandInput, CommandItem, CommandList, CommandPanel } from "./ui/command";
import { Kbd, KbdGroup } from "./ui/kbd";
import { Spinner } from "./ui/spinner";
import { Toggle } from "./ui/toggle";
import { Tooltip, TooltipPopup, TooltipTrigger } from "./ui/tooltip";

const FileEntryIcon = lazy(() => import("./pierre").then((m) => ({ default: m.FileEntryIcon })));

function EntryIcon({ path, className }: { path: string; className?: string }) {
  return (
    <Suspense fallback={<FileIcon className={cn("size-4 text-icon-muted", className)} />}>
      <FileEntryIcon path={path} className={cn("size-4", className)} />
    </Suspense>
  );
}

type View = "files" | "contents";
const openers = new Set<(view: View) => void>();
/** Open Go to file or Search in files, as the palette's actions do. */
export const openFileSearch = (view: View) => openers.forEach((open) => open(view));

/** The machine to search: the thread's one the panel shows, else its first. */
function useSearchMachine(): Machine | undefined {
  const { threadId } = useParams({ strict: false }) as { threadId?: string };
  const shown = useUi((s) => s.inspector.machine);
  const machines = useQuery({ ...machinesQuery({ thread: threadId ?? "" }), enabled: !!threadId }).data ?? [];
  const live = machines.filter((m) => m.state !== "destroyed");
  return threadId ? (live.find((m) => m.id === shown) ?? live[0]) : undefined;
}

function useDebounced<T>(value: T, ms: number): T {
  const [v, setV] = useState(value);
  useEffect(() => {
    const t = setTimeout(() => setV(value), ms);
    return () => clearTimeout(t);
  }, [value, ms]);
  return v;
}

/** The two dialogs, opened by their shortcuts or `openFileSearch`; mounted once, by the shell. */
export function FileSearch() {
  const [view, setView] = useState<View | null>(null);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const next = matches("filePicker.open", e) ? "files" : matches("projectSearch.open", e) ? "contents" : null;
      if (!next || e.defaultPrevented) return;
      if (e.target instanceof Element && e.target.closest("[data-terminal-id]")) return;
      e.preventDefault();
      e.stopPropagation();
      setView((v) => (v === next ? null : next));
    };
    const show = (v: View) => setView(v);
    openers.add(show);
    const stopAccountCleanup = registerSensitiveStateCleanup(() => setView(null));
    window.addEventListener("keydown", onKey, true);
    return () => {
      stopAccountCleanup();
      openers.delete(show);
      window.removeEventListener("keydown", onKey, true);
    };
  }, []);
  return (
    <CommandDialog open={view !== null} onOpenChange={(o) => !o && setView(null)}>
      <CommandDialogPopup
        aria-label={view === "contents" ? "Search in files" : "File picker"}
        className={cn("overflow-hidden", view === "contents" && "h-[min(40rem,80vh)] max-h-none max-w-3xl")}
        data-command-palette
      >
        {view === "files" && <FilePicker close={() => setView(null)} />}
        {view === "contents" && <ContentSearch close={() => setView(null)} />}
      </CommandDialogPopup>
    </CommandDialog>
  );
}

function Footer({ action }: { action: string }) {
  return (
    <CommandFooter className="max-sm:flex-col max-sm:items-start">
      <div className="flex items-center gap-3">
        <KbdGroup>
          <Kbd>
            <ArrowUpIcon />
          </Kbd>
          <Kbd>
            <ArrowDownIcon />
          </Kbd>
          <span>Navigate</span>
        </KbdGroup>
        <KbdGroup>
          <Kbd>Enter</Kbd>
          <span>{action}</span>
        </KbdGroup>
        <KbdGroup>
          <Kbd>Esc</Kbd>
          <span>Close</span>
        </KbdGroup>
      </div>
    </CommandFooter>
  );
}

const noMachine = (m: Machine | undefined) =>
  !m ? "Open a thread with a machine to search its files." : !m.head ? `${m.name} has no snapshot to search yet.` : null;

/** `text` with where `q` occurs, ignoring case, in bold (T3 Code's HighlightedFuzzyText, by substring here). */
function Highlighted({ text, q }: { text: string; q: string }) {
  const at = q ? text.toLowerCase().indexOf(q.toLowerCase()) : -1;
  if (at < 0) return text;
  return (
    <span className="text-muted-foreground">
      {text.slice(0, at)}
      <strong className="font-semibold text-foreground">{text.slice(at, at + q.length)}</strong>
      {text.slice(at + q.length)}
    </span>
  );
}

type FileItem = { value: string; path: string; name: string; dir: string };

function FilePicker({ close }: { close(): void }) {
  const m = useSearchMachine();
  const [query, setQuery] = useState("");
  const q = useDebounced(query.trim(), 150);
  const why = noMachine(m);
  const found = useQuery({ ...machineFileSearchQuery(m?.id ?? "", m?.head ?? "", q), enabled: !why && !!q });
  const items: FileItem[] = (q === query.trim() ? (found.data?.entries ?? []) : [])
    .filter((e) => e.kind === "file")
    .map((e) => {
      const slash = e.name.lastIndexOf("/");
      return { value: `file:${e.name}`, path: e.name, name: e.name.slice(slash + 1), dir: slash < 0 ? "" : e.name.slice(0, slash) };
    });
  const groups = items.length ? [{ value: "files", label: m?.name ?? "Files", items }] : [];
  const open = (path: string) => {
    if (!m) return;
    close();
    useUi.getState().inspectFile(m.id, path);
  };
  const empty =
    why ??
    (found.isError
      ? errorMessage(found.error)
      : !query.trim()
        ? `Search ${m?.name}'s files by name or path.`
        : found.isPending || q !== query.trim()
          ? "Searching workspace files…"
          : "No matching files.");
  return (
    <Command aria-label="File picker" mode="none" items={groups} value={query} onValueChange={(v, d) => d.reason !== "item-press" && setQuery(v)}>
      <CommandInput placeholder="Search files…" disabled={!!why} />
      <CommandPanel className="max-h-[min(34rem,76vh)]">
        {groups.length === 0 ? (
          <div className="py-10 text-center text-sm text-muted-foreground">{empty}</div>
        ) : (
          <CommandList>
            {(group: (typeof groups)[number]) => (
              <CommandGroup items={group.items} key={group.value}>
                <CommandGroupLabel>{group.label}</CommandGroupLabel>
                <CommandCollection>
                  {(item: FileItem) => (
                    <CommandItem key={item.value} value={item} onMouseDown={(e) => e.preventDefault()} onClick={() => open(item.path)}>
                      <EntryIcon path={item.path} />
                      <span className="flex min-w-0 flex-1 flex-col">
                        <span className="truncate text-sm text-foreground">
                          <Highlighted text={item.name} q={q} />
                        </span>
                        {item.dir && (
                          <span className="min-w-0 truncate text-xs text-muted-foreground/70">
                            <Highlighted text={item.dir} q={q} />
                          </span>
                        )}
                      </span>
                    </CommandItem>
                  )}
                </CommandCollection>
              </CommandGroup>
            )}
          </CommandList>
        )}
      </CommandPanel>
      {found.data?.truncated && <p className="px-4 pb-2 text-xs text-muted-foreground">More matches available. Refine your search.</p>}
      <Footer action="Open file" />
    </Command>
  );
}

type Options = { caseSensitive: boolean; wholeWord: boolean; regex: boolean };

const NO_MATCHES: FsMatch[] = [];

const grepQuery = (machine: string, fsId: string, q: string, o: Options) =>
  queryOptions({
    queryKey: ["machine", machine, "grep", fsId, q, o],
    queryFn: () =>
      call(
        api.GET("/v1/machines/{id}/files/grep", {
          params: { path: { id: machine }, query: { fs_id: fsId, q, case_sensitive: o.caseSensitive, whole_word: o.wholeWord, regex: o.regex } },
        }),
      ),
    staleTime: Infinity,
    retry: false,
  });

function OptionButton({ active, disabled, label, onClick, children }: { active: boolean; disabled: boolean; label: string; onClick(): void; children: ReactNode }) {
  return (
    <Tooltip>
      <TooltipTrigger render={<Toggle aria-label={label} disabled={disabled} pressed={active} size="segmented" variant="segmented" onClick={onClick} />}>
        <span className="font-mono">{children}</span>
      </TooltipTrigger>
      <TooltipPopup side="top">{label}</TooltipPopup>
    </Tooltip>
  );
}

/** A matched line, its matches marked. */
function Line({ text, ranges }: { text: string; ranges: { start: number; end: number }[] }) {
  const parts: ReactNode[] = [];
  let at = 0;
  for (const r of ranges) {
    if (r.start < at) continue;
    if (r.start > at) parts.push(text.slice(at, r.start));
    parts.push(
      <mark key={r.start} className="rounded-xs bg-primary/25 text-inherit">
        {text.slice(r.start, r.end)}
      </mark>,
    );
    at = r.end;
  }
  parts.push(text.slice(at));
  return parts;
}

function ContentSearch({ close }: { close(): void }) {
  const m = useSearchMachine();
  const [query, setQuery] = useState("");
  const [o, setO] = useState<Options>({ caseSensitive: false, wholeWord: false, regex: false });
  const [selected, setSelected] = useState(0);
  const q = useDebounced(query, 250);
  const why = noMachine(m);
  const search = useQuery({ ...grepQuery(m?.id ?? "", m?.head ?? "", q, o), enabled: !why && q.length > 0 });
  const matchesFound = (q === query && search.data?.matches) || NO_MATCHES;
  const [shownFor, setShownFor] = useState(matchesFound);
  if (shownFor !== matchesFound) {
    setShownFor(matchesFound);
    setSelected(0);
  }
  const pending = !!query && (q !== query || search.isFetching);
  const groups = new Map<string, { m: (typeof matchesFound)[number]; i: number }[]>();
  matchesFound.forEach((x, i) => groups.set(x.path, [...(groups.get(x.path) ?? []), { m: x, i }]));
  const files = groups.size;
  const open = (path: string, line: number) => {
    if (!m) return;
    close();
    useUi.getState().inspectFile(m.id, path, line);
  };
  const error = search.isError ? errorMessage(search.error) : null;
  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="relative border-b">
        <input
          autoFocus
          aria-label={m ? `Search file contents on ${m.name}` : "Search file contents"}
          disabled={!!why}
          placeholder={m ? `Search in ${m.name}` : "Search project contents…"}
          className="h-12 w-full bg-transparent ps-4 pe-30 text-sm max-md:text-base outline-none placeholder:text-muted-foreground/72"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={(e) => {
            if (e.nativeEvent.isComposing || e.keyCode === 229) return;
            const n = matchesFound.length;
            if (e.key === "ArrowDown" && n) {
              e.preventDefault();
              setSelected((s) => (s + 1) % n);
            } else if (e.key === "ArrowUp" && n) {
              e.preventDefault();
              setSelected((s) => (s - 1 + n) % n);
            } else if (e.key === "Enter") {
              const hit = matchesFound[selected];
              if (hit && !pending) {
                e.preventDefault();
                open(hit.path, hit.line);
              }
            }
          }}
        />
        <div className="absolute inset-e-2.5 top-1/2 flex shrink-0 -translate-y-1/2 items-center gap-0.5 rounded-lg border bg-muted/30 p-0.5">
          <OptionButton active={o.caseSensitive} disabled={!!why} label="Match case" onClick={() => setO((x) => ({ ...x, caseSensitive: !x.caseSensitive }))}>
            Aa
          </OptionButton>
          <OptionButton active={o.wholeWord} disabled={!!why} label="Match whole word" onClick={() => setO((x) => ({ ...x, wholeWord: !x.wholeWord }))}>
            <span className="underline decoration-2 underline-offset-2">ab</span>
          </OptionButton>
          <OptionButton active={o.regex} disabled={!!why} label="Use regular expression" onClick={() => setO((x) => ({ ...x, regex: !x.regex }))}>
            .*
          </OptionButton>
        </div>
      </div>
      {!why && (query || error) && (
        <div className="flex h-9 shrink-0 items-center border-b px-3 text-xs text-muted-foreground" role="status">
          {pending ? (
            <span className="flex items-center gap-2">
              <Spinner className="size-3.5" /> Searching…
            </span>
          ) : error ? (
            <span className="text-destructive-foreground">{error}</span>
          ) : (
            `${matchesFound.length.toLocaleString()}${search.data?.truncated ? "+" : ""} results in ${files.toLocaleString()} files`
          )}
        </div>
      )}
      {matchesFound.length === 0 ? (
        <div className="flex flex-1 items-center justify-center px-6 text-center text-sm text-muted-foreground">
          {why ?? (query && !pending && !error ? "No results found." : "Type to search across the machine's files.")}
        </div>
      ) : (
        <div className="min-h-0 flex-1 overflow-y-auto py-2" role="listbox" aria-label="Results">
          {[...groups].map(([path, rows]) => {
            const slash = path.lastIndexOf("/");
            return (
              <section className="pb-2" key={path} aria-label={path}>
                <div className="sticky top-0 z-10 flex h-8 items-center gap-2 bg-popover/95 px-3 text-xs backdrop-blur-sm">
                  <EntryIcon path={path} className="size-3.5" />
                  <span className="font-medium text-foreground">{path.slice(slash + 1)}</span>
                  {slash > 0 && <span className="min-w-0 truncate text-muted-foreground">{path.slice(0, slash)}</span>}
                  <span className="ml-auto rounded-full bg-muted px-1.5 py-0.5 tabular-nums text-3xs text-muted-foreground">{rows.length}</span>
                </div>
                {rows.map(({ m: hit, i }) => (
                  <button
                    type="button"
                    role="option"
                    aria-selected={i === selected}
                    key={`${hit.line}:${i}`}
                    ref={i === selected ? (el) => el?.scrollIntoView?.({ block: "nearest" }) : undefined}
                    className={cn(
                      "flex h-7 w-full min-w-0 cursor-pointer items-center gap-3 px-3 text-left font-mono text-xs hover:bg-accent/60",
                      i === selected && "bg-accent text-accent-foreground",
                    )}
                    onMouseEnter={() => setSelected(i)}
                    onClick={() => open(hit.path, hit.line)}
                  >
                    <span className="w-10 shrink-0 text-right tabular-nums text-muted-foreground/70">{hit.line}</span>
                    <span className="min-w-0 flex-1 truncate whitespace-pre">
                      <Line text={hit.text} ranges={hit.ranges} />
                    </span>
                  </button>
                ))}
              </section>
            );
          })}
        </div>
      )}
      <Footer action="Open file" />
    </div>
  );
}
