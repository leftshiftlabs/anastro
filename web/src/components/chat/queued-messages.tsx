// T3 Code's queue on top of the composer (MIT; see THIRD_PARTY_NOTICES.md):
// QueuedRunsControl, for the messages waiting for the current work (§14.6).
import { CornerUpRightIcon, FileIcon, GripVerticalIcon, ListOrderedIcon, PencilIcon } from "lucide-react";
import { type Ref, useId, useImperativeHandle, useRef, useState } from "react";
import type { QueuedMessage } from "@/api/types";
import { cn } from "@/lib/utils";
import { Button } from "../ui/button";
import { Menu, MenuItem, MenuPopup } from "../ui/menu";
import { ScrollArea } from "../ui/scroll-area";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";
import { ComposerBanner } from "./composer-banner";

const DRAG_TYPE = "application/x-anastro-queued-message";

export type QueuedMessagesHandle = {
  /** ⌘⇧Enter: steer with the first queued message. False when there's none. */
  steerNext(repeat: boolean): boolean;
  /** ⌥↑: edit the last one in the composer. False when there's none, or one is being edited. */
  editLatest(repeat: boolean): boolean;
};

/** Where a message dragged from `from` and dropped before `insert` (in the list as it was) ends up. */
export function dropPosition(from: number, insert: number): number | null {
  if (insert === from || insert === from + 1) return null;
  return insert > from ? insert - 1 : insert;
}

type Props = {
  ref?: Ref<QueuedMessagesHandle>;
  queued: QueuedMessage[];
  /** The one being edited in the composer. */
  editing: number | null;
  /** The thread works, so a queued message can steer it. */
  canSteer: boolean;
  steerShortcut?: string;
  editShortcut?: string;
  onEdit(q: QueuedMessage): void;
  onCancelEdit(): void;
  onSteer(q: QueuedMessage): Promise<unknown>;
  onRemove(q: QueuedMessage): Promise<unknown>;
  onMove(q: QueuedMessage, position: number): Promise<unknown>;
};

/**
 * The queue: collapsible, each message with Edit (in the composer, whose send
 * button then updates it), Steer (send it now) and Remove, and a grip to drag
 * it to another place, or to move it with ↑ and ↓.
 */
export function QueuedMessages({ ref, queued, editing, canSteer, steerShortcut, editShortcut, onEdit, onCancelEdit, onSteer, onRemove, onMove }: Props) {
  const [expanded, setExpanded] = useState(true);
  const listId = useId();
  const [busy, setBusy] = useState<number | null>(null);
  const [drag, setDrag] = useState<{ id: number; insert: number | null } | null>(null);
  const [reorder, setReorder] = useState<{ id: number; anchor: HTMLButtonElement } | null>(null);
  // A drag starts from the grip, not from text selected in the row.
  const armed = useRef<number | null>(null);

  const run = async (q: QueuedMessage, op: () => Promise<unknown>) => {
    setBusy(q.id);
    try {
      await op();
    } finally {
      setBusy(null);
    }
  };
  const move = (q: QueuedMessage, position: number) => void run(q, () => onMove(q, position));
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
        setExpanded(true);
        onEdit(latest);
      }
      return true;
    },
  }));

  if (queued.length === 0) return null;

  const drop = (id: number, insert: number | null) => {
    setDrag(null);
    armed.current = null;
    const from = queued.findIndex((q) => q.id === id);
    if (insert === null || busy !== null || from < 0) return;
    const position = dropPosition(from, insert);
    if (position !== null) move(queued[from], position);
  };

  return (
    <ComposerBanner.Attachment>
      <ComposerBanner.Root role="region" aria-label={`${queued.length} queued message${queued.length === 1 ? "" : "s"}`} aria-live="polite">
        <ComposerBanner.Row
          render={<button type="button" />}
          aria-label={expanded ? "Collapse queued messages" : "Expand queued messages"}
          aria-expanded={expanded}
          aria-controls={listId}
          onPointerDown={(e) => e.preventDefault()}
          onClick={() => setExpanded((v) => !v)}
        >
          <ComposerBanner.Icon>
            <ListOrderedIcon />
          </ComposerBanner.Icon>
          <ComposerBanner.Content className="text-muted-foreground">Queued</ComposerBanner.Content>
          <ComposerBanner.Actions>
            <ComposerBanner.Count>{queued.length}</ComposerBanner.Count>
            <ComposerBanner.ToggleIcon expanded={expanded} />
          </ComposerBanner.Actions>
        </ComposerBanner.Row>
        <ScrollArea radius="none" scrollFade className={cn("h-auto max-h-32", !expanded && "hidden")}>
          <ol id={listId} hidden={!expanded} className="grid gap-px [&_[data-composer-banner-row]]:min-h-5">
            {queued.map((q, index) => {
              const isEditing = q.id === editing;
              const preview = q.message.trim() || q.attachments.map((a) => a.name).join(", ");
              return (
                <ComposerBanner.Row
                  render={<li />}
                  key={q.id}
                  aria-label={`Queued message ${index + 1} of ${queued.length}`}
                  aria-current={isEditing ? "true" : undefined}
                  className={cn("relative rounded-sm", isEditing && "bg-accent text-accent-foreground", drag?.id === q.id && "opacity-50")}
                  draggable={busy === null}
                  onDragStart={(e) => {
                    if (armed.current !== q.id) {
                      e.preventDefault();
                      return;
                    }
                    e.dataTransfer.setData(DRAG_TYPE, String(q.id));
                    e.dataTransfer.effectAllowed = "move";
                    setDrag({ id: q.id, insert: null });
                  }}
                  onDragEnd={() => {
                    armed.current = null;
                    setDrag(null);
                  }}
                  onDragOver={(e) => {
                    if (drag === null) return;
                    e.preventDefault();
                    e.dataTransfer.dropEffect = "move";
                    const rect = e.currentTarget.getBoundingClientRect();
                    const insert = e.clientY < rect.top + rect.height / 2 ? index : index + 1;
                    if (drag.insert !== insert) setDrag({ id: drag.id, insert });
                  }}
                  onDrop={(e) => {
                    if (drag === null) return;
                    e.preventDefault();
                    drop(drag.id, drag.insert);
                  }}
                >
                  {drag?.insert === index && <span aria-hidden className="pointer-events-none absolute inset-x-0 top-0 h-0.5 rounded bg-primary/70" />}
                  {index === queued.length - 1 && drag?.insert === queued.length && (
                    <span aria-hidden className="pointer-events-none absolute inset-x-0 bottom-0 h-0.5 rounded bg-primary/70" />
                  )}
                  <ComposerBanner.Icon aria-hidden={false}>
                    {queued.length > 1 && (
                      <Menu open={reorder?.id === q.id} onOpenChange={(open) => !open && setReorder(null)}>
                        <Button
                        size="icon-xs"
                        variant="ghost-muted"
                        aria-label="Reorder queued message (drag, or press the arrow keys)"
                        className="cursor-grab active:cursor-grabbing disabled:cursor-default"
                        disabled={busy !== null}
                        aria-haspopup="menu"
                        aria-expanded={reorder?.id === q.id}
                        onClick={(e) => setReorder({ id: q.id, anchor: e.currentTarget })}
                        onPointerDown={() => (armed.current = q.id)}
                        onKeyDown={(e) => {
                          if (busy !== null) return;
                          if (e.key === "ArrowUp" && index > 0) {
                            e.preventDefault();
                            move(q, index - 1);
                          }
                          if (e.key === "ArrowDown" && index < queued.length - 1) {
                            e.preventDefault();
                            move(q, index + 1);
                          }
                        }}
                        >
                          <GripVerticalIcon />
                        </Button>
                        <MenuPopup anchor={reorder ? { current: reorder.anchor } : undefined} align="start">
                          <MenuItem disabled={busy !== null || index === 0} onClick={() => move(q, index - 1)}>Move up</MenuItem>
                          <MenuItem disabled={busy !== null || index === queued.length - 1} onClick={() => move(q, index + 1)}>Move down</MenuItem>
                        </MenuPopup>
                      </Menu>
                    )}
                  </ComposerBanner.Icon>
                  <ComposerBanner.Content className="text-foreground/80">
                    {isEditing && <span className="sr-only">Editing queued message: </span>}
                    {q.attachments.length > 0 && (
                      <span className="flex shrink-0 items-center gap-0.5 text-muted-foreground" aria-label={q.attachments.map((a) => a.name).join(", ")}>
                        <FileIcon className="size-3" />
                        {q.attachments.length > 1 && <span className="tabular-nums">{q.attachments.length}</span>}
                      </span>
                    )}
                    <Tooltip>
                      <TooltipTrigger render={<span className="min-w-0 flex-1 truncate" />}>{preview}</TooltipTrigger>
                      <TooltipPopup side="top" className="max-w-96 break-words whitespace-pre-wrap">
                        {q.message.trim() || preview}
                      </TooltipPopup>
                    </Tooltip>
                  </ComposerBanner.Content>
                  <ComposerBanner.Actions>
                    {isEditing ? (
                      <Button size="xs" variant="ghost" aria-label="Cancel editing queued message" onClick={onCancelEdit}>
                        Cancel
                      </Button>
                    ) : (
                      <>
                        <Tooltip>
                          <TooltipTrigger
                            render={
                              <Button size="icon-xs" variant="ghost-muted" aria-label="Edit queued message" disabled={busy !== null} onClick={() => onEdit(q)} />
                            }
                          >
                            <PencilIcon />
                          </TooltipTrigger>
                          <TooltipPopup>{`Edit in the composer${index === queued.length - 1 && editShortcut ? ` (${editShortcut})` : ""}`}</TooltipPopup>
                        </Tooltip>
                        <Tooltip>
                          <TooltipTrigger render={<span className="flex shrink-0" />}>
                            <Button size="xs" variant="ghost-muted" disabled={busy !== null || !canSteer} onClick={() => steer(q)}>
                              <CornerUpRightIcon />
                              Steer
                            </Button>
                          </TooltipTrigger>
                          <TooltipPopup>
                            {canSteer
                              ? `Send as a steer instead${index === 0 && steerShortcut ? ` (${steerShortcut})` : ""}`
                              : "There is no running work to steer"}
                          </TooltipPopup>
                        </Tooltip>
                        <Tooltip>
                          <TooltipTrigger
                            render={
                              <ComposerBanner.Dismiss
                                aria-label="Remove queued message"
                                disabled={busy !== null}
                                onClick={() => void run(q, () => onRemove(q))}
                              />
                            }
                          />
                          <TooltipPopup>Remove from queue</TooltipPopup>
                        </Tooltip>
                      </>
                    )}
                  </ComposerBanner.Actions>
                </ComposerBanner.Row>
              );
            })}
          </ol>
        </ScrollArea>
      </ComposerBanner.Root>
    </ComposerBanner.Attachment>
  );
}
