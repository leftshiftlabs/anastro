// T3 Code's queue (MIT; see THIRD_PARTY_NOTICES.md): QueuedRunsControl, the
// messages waiting for the current work (§14.6) at the end of the timeline,
// each dashed like a turn not sent yet, with Send now, Edit and Remove.
import { ArrowUpIcon, ChevronDownIcon, Clock3Icon, FileIcon, PencilIcon, XIcon } from "lucide-react";
import { type Ref, useId, useImperativeHandle, useState } from "react";
import type { QueuedMessage } from "@/api/types";
import { cn } from "@/lib/utils";
import { Button, InlineButton } from "../ui/button";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";
import { Stamp } from "./timeline";

export type QueuedMessagesHandle = {
  /** ⌘⇧Enter: send the first queued message now. False when there's none. */
  steerNext(repeat: boolean): boolean;
  /** ⌥↑: edit the last one in the composer. False when there's none, or one is being edited. */
  editLatest(repeat: boolean): boolean;
};

/** A message you queued that the thread doesn't list yet. */
export type SavingQueued = { id: string; message: string; files: string[] };

// A longer queue shows its first messages and a button that shows the rest.
const QUEUE_VISIBLE_ROWS = 3;

type Props = {
  ref?: Ref<QueuedMessagesHandle>;
  queued: QueuedMessage[];
  /** Queued, and not listed yet ("Saving"). */
  saving?: SavingQueued[];
  /** The one being edited in the composer. */
  editing: number | null;
  /** The thread works, so a queued message can go into the current turn. */
  canSteer: boolean;
  steerShortcut?: string;
  editShortcut?: string;
  onEdit(q: QueuedMessage): void;
  onCancelEdit(): void;
  onSteer(q: QueuedMessage): Promise<unknown>;
  onRemove(q: QueuedMessage): Promise<unknown>;
};

type Item = { key: string; q: QueuedMessage | null; index: number | null; message: string; files: string[]; at?: number };

export function QueuedMessages({ ref, queued, saving = [], editing, canSteer, steerShortcut, editShortcut, onEdit, onCancelEdit, onSteer, onRemove }: Props) {
  const [showAll, setShowAll] = useState(false);
  const listId = useId();
  const [busy, setBusy] = useState<number | null>(null);

  const run = async (q: QueuedMessage, op: () => Promise<unknown>) => {
    setBusy(q.id);
    try {
      await op();
    } finally {
      setBusy(null);
    }
  };
  const steer = (q: QueuedMessage) => void run(q, () => onSteer(q));

  useImperativeHandle(ref, () => ({
    steerNext(repeat) {
      const next = queued[0];
      if (!next || !canSteer) return false;
      if (!repeat && busy === null) steer(next);
      return true;
    },
    editLatest(repeat) {
      const latest = queued.at(-1);
      if (!latest || editing !== null || busy !== null) return false;
      if (!repeat) {
        setShowAll(true);
        onEdit(latest);
      }
      return true;
    },
  }));

  const items: Item[] = [
    ...queued.map((q, index) => ({
      key: `q-${q.id}`,
      q,
      index,
      message: q.message,
      files: q.attachments.map((a) => a.name),
      at: Date.parse(q.created_at),
    })),
    ...saving.map((s) => ({ key: `s-${s.id}`, q: null, index: null, message: s.message, files: s.files })),
  ];
  if (items.length === 0) return null;

  const collapsible = items.length > QUEUE_VISIBLE_ROWS;
  const visible = collapsible && !showAll ? items.slice(0, QUEUE_VISIBLE_ROWS - 1) : items;

  return (
    <section
      aria-label={`${items.length} queued message${items.length === 1 ? "" : "s"}`}
      data-thread-queue="true"
      // Anchors the sr-only live region; unanchored, it escapes the timeline scroller and makes the chat column scroll.
      className="relative flex w-full flex-col gap-2 pb-4"
    >
      <span className="sr-only" aria-live="polite">
        {items.length} queued
      </span>
      <ol className="flex flex-col items-end gap-3" id={listId}>
        {visible.map((item, position) => {
          const q = item.q;
          const isEditing = q !== null && q.id === editing;
          const preview = item.message.trim();
          return (
            <li
              key={item.key}
              aria-label={`Queued message ${position + 1} of ${items.length}, not sent`}
              aria-posinset={position + 1}
              aria-setsize={items.length}
              aria-current={isEditing ? "true" : undefined}
              className="group/queued flex w-full flex-col items-end gap-1"
            >
              {/* Dashed and unfilled: a turn that has not been sent yet. */}
              <div
                className={cn(
                  "flex min-w-0 max-w-[80%] flex-col gap-2 rounded-2xl border border-dashed px-3 py-2 text-sm",
                  isEditing ? "border-primary/60 text-foreground" : "border-muted-foreground/40 text-muted-foreground",
                )}
              >
                {item.files.length > 0 && (
                  <span className="flex flex-wrap items-center gap-1">
                    {item.files.map((name, i) => (
                      <span key={i} className="flex max-w-48 items-center gap-1 rounded-md border border-border/70 bg-background px-1.5 py-0.5 text-xs">
                        <FileIcon aria-hidden className="size-3 shrink-0" />
                        <span className="truncate">{name}</span>
                      </span>
                    ))}
                  </span>
                )}
                {/* In full, like a sent turn: a queued message is read before it is sent. */}
                {preview && <p className="whitespace-pre-wrap wrap-anywhere">{preview}</p>}
              </div>
              <div className="flex items-center gap-0.5 pe-1 text-xs text-muted-foreground">
                {item.at !== undefined && !Number.isNaN(item.at) && (
                  <span className="me-1 flex items-center gap-2 px-1 opacity-0 transition-opacity duration-200 pointer-coarse:opacity-100 focus-within:opacity-100 group-hover/queued:opacity-100">
                    <Stamp at={item.at} />
                  </span>
                )}
                {q === null ? (
                  <span className="flex items-center gap-1 px-1">
                    <Clock3Icon aria-hidden className="size-3" />
                    Saving
                  </span>
                ) : isEditing ? (
                  <>
                    <span className="px-1 text-foreground">Editing in the composer</span>
                    <Button size="xs" variant="ghost" aria-label="Cancel editing queued message" onClick={onCancelEdit}>
                      Cancel
                    </Button>
                  </>
                ) : (
                  <>
                    {canSteer && (
                      <Tooltip>
                        <TooltipTrigger render={<span className="flex shrink-0" />}>
                          <Button size="xs" variant="ghost-muted" disabled={busy !== null} onClick={() => steer(q)}>
                            <ArrowUpIcon />
                            Send now
                          </Button>
                        </TooltipTrigger>
                        <TooltipPopup>{`Send into the current turn${item.index === 0 && steerShortcut ? ` (${steerShortcut})` : ""}`}</TooltipPopup>
                      </Tooltip>
                    )}
                    <Tooltip>
                      {/* The span keeps the tooltip on a disabled button. */}
                      <TooltipTrigger render={<span className="flex shrink-0" />}>
                        <Button size="icon-xs" variant="ghost-muted" aria-label="Edit queued message" disabled={busy !== null} onClick={() => onEdit(q)}>
                          <PencilIcon />
                        </Button>
                      </TooltipTrigger>
                      <TooltipPopup>{`Edit in the composer${item.index === queued.length - 1 && editShortcut ? ` (${editShortcut})` : ""}`}</TooltipPopup>
                    </Tooltip>
                    <Tooltip>
                      <TooltipTrigger
                        render={
                          <Button
                            size="icon-xs"
                            variant="ghost-muted"
                            aria-label="Remove queued message"
                            disabled={busy !== null}
                            onClick={() => void run(q, () => onRemove(q))}
                          />
                        }
                      >
                        <XIcon />
                      </TooltipTrigger>
                      <TooltipPopup>Remove from queue</TooltipPopup>
                    </Tooltip>
                  </>
                )}
              </div>
            </li>
          );
        })}
      </ol>
      {collapsible && (
        <div className="self-end pe-1 text-xs">
          <InlineButton
            tone="muted"
            aria-expanded={showAll}
            aria-controls={listId}
            // Keep the composer focused; keyboard activation still works.
            onPointerDown={(e) => e.preventDefault()}
            onClick={() => setShowAll((v) => !v)}
          >
            {showAll ? "Show fewer" : `Show all ${items.length} queued`}
            <ChevronDownIcon aria-hidden className={cn("size-3.5 transition-transform duration-150 motion-reduce:transition-none", showAll && "rotate-180")} />
          </InlineButton>
        </div>
      )}
    </section>
  );
}
