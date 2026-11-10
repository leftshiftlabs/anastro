import { BookmarkIcon, ChevronDownIcon, FileIcon, FileTextIcon, XIcon } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type { StashEntry } from "@/lib/drafts";
import { ago } from "@/lib/format";
import { cn } from "@/lib/utils";

const SNIPPET_CHARS = 90;

/** A stashed prompt as one line: its text, or what it attaches. */
export function stashSnippet(e: StashEntry): string {
  const text = e.text.trim().replace(/\s+/g, " ");
  if (text) return text.length > SNIPPET_CHARS ? `${text.slice(0, SNIPPET_CHARS)}…` : text;
  if (e.files.length === 0) return "(empty)";
  return `(${e.files.length} file${e.files.length === 1 ? "" : "s"})`;
}

/** The stash's tab on the composer's shoulder, with how many prompts it holds (T3 Code's stash badge). */
export function StashBadge({
  count,
  open,
  pulse,
  onToggle,
}: {
  count: number;
  open: boolean;
  /** Bumped by each stash, to pulse the count for a moment. */
  pulse: { key: number; on: boolean };
  onToggle(): void;
}) {
  if (count === 0) return null;
  return (
    <button
      type="button"
      data-stash-badge
      aria-label={`Stashed prompts: ${count}. Open stash.`}
      aria-expanded={open}
      onPointerDown={(e) => e.preventDefault()}
      onClick={onToggle}
      className={cn(
        "ml-auto flex h-7 items-center gap-1.5 rounded-t-xl border border-b-0 border-border/70 bg-card/80 px-2.5 text-xs backdrop-blur-sm transition-colors",
        open || pulse.on ? "text-foreground" : "text-muted-foreground hover:text-foreground",
      )}
    >
      <BookmarkIcon className="size-3.5" />
      Stash
      <span
        key={pulse.key}
        className={cn(
          "tabular-nums",
          pulse.on
            ? "text-primary transition-[opacity,translate] duration-180 ease-out starting:translate-y-0.5 starting:opacity-0 motion-reduce:transition-none"
            : "text-muted-foreground",
        )}
      >
        {count}
      </span>
    </button>
  );
}

/**
 * The stash, open above the composer (T3 Code's ComposerStashMenu): ↑ and ↓
 * pick a prompt, Enter brings it back, ⌘⌫ deletes it, Esc closes.
 */
export function StashMenu({
  entries,
  shortcut,
  onRestore,
  onDelete,
  onClose,
}: {
  entries: StashEntry[];
  shortcut: string;
  onRestore(e: StashEntry): void;
  onDelete(e: StashEntry): void;
  onClose(): void;
}) {
  const root = useRef<HTMLDivElement>(null);
  const [highlighted, setHighlighted] = useState(entries[0]?.id);
  const current = entries.find((e) => e.id === highlighted) ?? entries[0];

  useEffect(() => {
    const outside = (e: PointerEvent) => {
      if (root.current?.contains(e.target as Node) || (e.target as Element).closest?.("[data-stash-badge]")) return;
      onClose();
    };
    document.addEventListener("pointerdown", outside, true);
    return () => document.removeEventListener("pointerdown", outside, true);
  }, [onClose]);

  useEffect(() => {
    const keys = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        onClose();
      } else if ((e.key === "ArrowDown" || e.key === "ArrowUp") && entries.length > 0) {
        e.preventDefault();
        e.stopPropagation();
        const at = entries.findIndex((x) => x.id === current?.id);
        const next = (at + (e.key === "ArrowDown" ? 1 : -1) + entries.length) % entries.length;
        setHighlighted(entries[next].id);
        root.current?.querySelectorAll("[data-stash-restore]")[next]?.scrollIntoView?.({ block: "nearest" });
      } else if (e.key === "Enter" && current && !(e.target instanceof HTMLElement && e.target.closest("[data-stash-delete]"))) {
        e.preventDefault();
        e.stopPropagation();
        onRestore(current);
      } else if (e.key === "Backspace" && (e.metaKey || e.ctrlKey) && current) {
        e.preventDefault();
        e.stopPropagation();
        onDelete(current);
      }
    };
    window.addEventListener("keydown", keys, true);
    return () => window.removeEventListener("keydown", keys, true);
  }, [entries, current, onClose, onDelete, onRestore]);

  return (
    <div
      ref={root}
      className="absolute inset-x-0 bottom-full z-30 mb-2 overflow-hidden rounded-xl border bg-popover text-popover-foreground shadow-lg"
    >
      <button
        type="button"
        aria-label="Close stash"
        aria-expanded="true"
        onPointerDown={(e) => e.preventDefault()}
        onClick={onClose}
        className="flex h-8 w-full items-center gap-2 px-3 text-xs text-muted-foreground"
      >
        <BookmarkIcon className="size-3.5" />
        Stash
        <span className="ml-auto tabular-nums">{entries.length}</span>
        <ChevronDownIcon className="size-3.5" />
      </button>
      <ul aria-label="Stashed prompts" className="max-h-64 overflow-y-auto p-1">
        {entries.length === 0 ? (
          <li className="px-2 py-1.5 text-xs text-muted-foreground">Nothing stashed yet. Press {shortcut} with a prompt in the composer to stash it.</li>
        ) : (
          entries.map((e) => (
            <li
              key={e.id}
              onMouseMove={() => highlighted !== e.id && setHighlighted(e.id)}
              className={cn("relative flex h-8 items-center gap-2 rounded-md px-2 text-sm", current?.id === e.id && "bg-accent text-accent-foreground")}
            >
              <FileTextIcon className="size-3.5 shrink-0 text-muted-foreground" />
              <button
                type="button"
                data-stash-restore
                aria-label={`Restore stashed prompt: ${stashSnippet(e)}`}
                onPointerDown={(ev) => ev.preventDefault()}
                onClick={() => onRestore(e)}
                className="min-w-0 flex-1 cursor-pointer truncate text-left text-foreground/80 outline-none before:absolute before:inset-0 before:rounded-md"
              >
                {stashSnippet(e)}
              </button>
              {e.files.length > 0 && (
                <span className="flex shrink-0 items-center gap-1 text-xs text-muted-foreground">
                  <FileIcon className="size-3" aria-hidden /> {e.files.length}
                </span>
              )}
              <time dateTime={new Date(e.at).toISOString()} className="shrink-0 text-xs text-muted-foreground tabular-nums max-sm:hidden">
                {ago(e.at)}
              </time>
              <button
                type="button"
                data-stash-delete
                aria-label="Delete stashed prompt"
                onPointerDown={(ev) => ev.preventDefault()}
                onClick={() => onDelete(e)}
                className="relative z-10 flex size-5 shrink-0 items-center justify-center rounded text-muted-foreground hover:text-foreground"
              >
                <XIcon className="size-3" />
              </button>
            </li>
          ))
        )}
      </ul>
    </div>
  );
}
