// T3 Code's ThreadFindBar (MIT; see THIRD_PARTY_NOTICES.md).
import { ChevronDownIcon, ChevronUpIcon, XIcon } from "lucide-react";
import { type KeyboardEvent, useEffect, useRef } from "react";
import { formatFindCount } from "@/lib/find";
import { cn } from "@/lib/utils";
import { Button } from "../ui/button";

type Props = {
  query: string;
  count: number;
  index: number;
  /** Bumped by each ⌘F, so an open bar takes the focus again and selects its query. */
  focus: number;
  onQuery(query: string): void;
  onNext(): void;
  onPrevious(): void;
  onClose(): void;
};

/** Find in the thread, over the top right of the chat: the match count, previous and next, Escape to close. */
export function ThreadFindBar({ query, count, index, focus, onQuery, onNext, onPrevious, onClose }: Props) {
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => {
    input.current?.focus();
    input.current?.select();
  }, [focus]);

  const searching = query.trim().length > 0;
  const none = searching && count === 0;
  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.nativeEvent.isComposing || e.keyCode === 229) return;
    if (e.key === "Enter") {
      e.preventDefault();
      if (e.shiftKey) onPrevious();
      else onNext();
    } else if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      onClose();
    }
  };
  return (
    <div data-thread-find-bar className="absolute top-3 right-3 z-40 w-[min(17.5rem,calc(100%-1.5rem))] transition-opacity duration-150 ease-out starting:opacity-0">
      <div
        role="search"
        aria-label="Find in thread"
        className="flex h-9 w-full items-center gap-0.5 rounded-lg border bg-popover pe-1 text-sm shadow-lg/5 has-focus-visible:border-ring"
      >
        <input
          ref={input}
          type="search"
          value={query}
          aria-label="Find in thread"
          placeholder="Find in thread"
          maxLength={200}
          spellCheck={false}
          autoComplete="off"
          onChange={(e) => onQuery(e.target.value)}
          onKeyDown={onKeyDown}
          className="h-full min-w-0 max-md:text-base flex-1 bg-transparent ps-3 outline-none placeholder:text-placeholder [&::-webkit-search-cancel-button]:appearance-none"
        />
        <span aria-live="polite" className={cn("min-w-10 text-center text-xs tabular-nums", none ? "text-destructive-foreground" : "text-muted-foreground")}>
          {searching ? formatFindCount(index, count) : ""}
        </span>
        <Button size="icon-xs" variant="ghost" aria-label="Previous match" disabled={count === 0} onClick={onPrevious}>
          <ChevronUpIcon />
        </Button>
        <Button size="icon-xs" variant="ghost" aria-label="Next match" disabled={count === 0} onClick={onNext}>
          <ChevronDownIcon />
        </Button>
        <Button size="icon-xs" variant="ghost" aria-label="Close find" onClick={onClose}>
          <XIcon />
        </Button>
      </div>
    </div>
  );
}
