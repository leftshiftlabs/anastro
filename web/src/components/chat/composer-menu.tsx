// T3 Code's composer command menu (MIT; see THIRD_PARTY_NOTICES.md):
// ComposerCommandMenu and useComposerMenuItems, the list over the composer
// that `@` and `/` open, and what goes in it.
import { useQuery } from "@tanstack/react-query";
import { FolderIcon, MessagesSquareIcon, ServerIcon } from "lucide-react";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { machineFileSearchQuery, machineFilesQuery, threadsQuery } from "@/api/queries";
import type { Machine, Thread } from "@/api/types";
import { type Command, type CommandId, matchMachines, matchThreads, rankFiles, searchCommands, type Trigger } from "@/lib/composer-menu";
import { cn } from "@/lib/utils";
import { FileEntryIcon } from "../pierre";
import { ComposerBanner } from "./composer-banner";

export type MenuItem =
  | { id: string; type: "file"; path: string; dir: boolean; label: string; description: string }
  | { id: string; type: "thread"; thread: Thread; label: string; description: string }
  | { id: string; type: "machine"; machine: Pick<Machine, "id" | "name">; label: string; description: string }
  | { id: string; type: "command"; command: CommandId; label: string; description: string; disabled?: boolean };

/** What `@` can mention: the project's threads, the thread's machines, and the files of the machine searched. */
export type MentionSources = {
  project?: string;
  thread?: string;
  machine?: Pick<Machine, "id" | "name" | "head">;
  machines?: readonly Pick<Machine, "id" | "name">[];
};

const basename = (path: string) => path.slice(path.lastIndexOf("/") + 1);
const dirname = (path: string) => path.slice(0, Math.max(0, path.lastIndexOf("/")));

/**
 * The menu's items for the trigger, and whether they're still coming (T3
 * Code's useComposerMenuItems): for `@`, threads by title then files, searched
 * across the machine's head snapshot on its host, or its top folder for a bare `@`.
 */
export function useMenuItems(
  trigger: Trigger | null,
  sources: MentionSources | undefined,
  commands: readonly Command[],
): { items: MenuItem[]; loading: boolean; empty: string } {
  const mention = trigger?.kind === "mention" ? trigger.query.trim() : null;
  // The host's search is by name, so by the last part of a path asked for.
  const name = mention ? basename(mention) : "";
  const [asked, setAsked] = useState(name);
  useEffect(() => {
    const t = setTimeout(() => setAsked(name), 150);
    return () => clearTimeout(t);
  }, [name]);
  const m = sources?.machine;
  const fsId = m?.head ?? "";
  const searching = mention !== null && !!m?.head;
  const found = useQuery({ ...machineFileSearchQuery(m?.id ?? "", fsId, asked), enabled: searching && !!name && !!asked });
  const top = useQuery({ ...machineFilesQuery(m?.id ?? "", fsId, ""), enabled: searching && !name });
  const threads = useQuery({ ...threadsQuery(sources?.project ?? ""), enabled: !!mention && !!sources?.project });

  if (mention === null) {
    const items = trigger ? searchCommands(commands, trigger.query, trigger.start === 0) : [];
    return {
      items: items.map((c) => ({ id: `command:${c.id}`, type: "command", command: c.id, label: `/${c.id}`, description: c.description, disabled: c.disabled })),
      loading: false,
      empty: "No matching command.",
    };
  }
  const files = !searching ? [] : name ? (asked === name ? (found.data?.entries ?? []) : []) : (top.data?.entries ?? []);
  const items: MenuItem[] = [
    ...matchThreads(threads.data ?? [], mention, sources?.thread).map((t) => ({
      id: `thread:${t.id}`,
      type: "thread" as const,
      thread: t,
      label: t.title,
      description: "Thread",
    })),
    ...matchMachines(sources?.machines ?? [], mention).map((m) => ({
      id: `machine:${m.id}`,
      type: "machine" as const,
      machine: m,
      label: m.name,
      description: "Machine",
    })),
    ...rankFiles(name ? files.filter((e) => e.name.toLowerCase().includes(mention.toLowerCase())) : files, name).map((e) => ({
      id: `file:${e.name}`,
      type: "file" as const,
      path: e.name,
      dir: e.kind === "dir",
      label: basename(e.name),
      description: dirname(e.name),
    })),
  ];
  const loading = searching && (name ? asked !== name || found.isPending : top.isPending);
  return { items, loading, empty: !m ? "No machine to search: mention threads by name." : !m.head ? `${m.name} has no snapshot to search yet.` : "No matching files or folders." };
}

const LABEL: Record<Trigger["kind"], string> = { mention: "Files, threads and machines", command: "Commands" };

/** The option's id, for the composer's `aria-activedescendant`. */
export const menuOptionId = (listId: string, itemId: string) => `${listId}-${encodeURIComponent(itemId)}`;

/**
 * The menu, tucked under the composer's top edge like a banner (T3 Code's
 * ComposerCommandMenu): hovering highlights, clicking picks, and the
 * composer keeps the focus.
 */
export function ComposerMenu({
  listId,
  kind,
  items,
  loading,
  empty,
  active,
  onHighlight,
  onSelect,
}: {
  listId: string;
  kind: Trigger["kind"];
  items: MenuItem[];
  loading: boolean;
  empty: string;
  active: string | null;
  onHighlight(id: string): void;
  onSelect(item: MenuItem): void;
}) {
  const list = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (!active) return;
    list.current?.querySelector(`[data-item-id="${CSS.escape(active)}"]`)?.scrollIntoView?.({ block: "nearest" });
  }, [active]);
  return (
    <div className="absolute inset-x-3 bottom-full z-0 -mb-4">
      <ComposerBanner.Root className="px-1.5 pt-1.5">
        {items.length > 0 ? (
          <div ref={list} id={listId} role="listbox" aria-label={LABEL[kind]} className="max-h-72 overflow-y-auto">
            {items.map((item) => (
              <div
                key={item.id}
                id={menuOptionId(listId, item.id)}
                role="option"
                aria-selected={item.id === active}
                aria-disabled={(item.type === "command" && item.disabled) || undefined}
                data-item-id={item.id}
                data-highlighted={item.id === active ? "" : undefined}
                onMouseMove={() => item.id !== active && onHighlight(item.id)}
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => onSelect(item)}
                className={cn(
                  "flex min-h-7 cursor-default items-center gap-2 rounded-lg px-2 py-1 select-none aria-disabled:opacity-64",
                  "data-highlighted:bg-foreground/[0.09] data-highlighted:text-foreground",
                )}
              >
                {item.type === "file" &&
                  (item.dir ? <FolderIcon aria-hidden="true" className="size-4 shrink-0 text-muted-foreground" /> : <FileEntryIcon path={item.path} />)}
                {item.type === "thread" && <MessagesSquareIcon aria-hidden="true" className="size-4 shrink-0 text-muted-foreground" />}
                {item.type === "machine" && <ServerIcon aria-hidden="true" className="size-4 shrink-0 text-muted-foreground" />}
                <span className="flex min-w-0 flex-1 items-center gap-2">
                  <span className="max-w-[45%] min-w-0 shrink-0 truncate text-xs font-medium">{item.label}</span>
                  <span className="min-w-0 flex-1 truncate text-left text-xs text-muted-foreground">{item.description}</span>
                </span>
              </div>
            ))}
          </div>
        ) : (
          <p className="px-3.5 pt-2 pb-2 text-xs text-muted-foreground">
            {loading ? (kind === "mention" ? "Searching workspace files..." : "Loading...") : empty}
          </p>
        )}
      </ComposerBanner.Root>
    </div>
  );
}
