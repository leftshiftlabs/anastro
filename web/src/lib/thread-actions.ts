// What can be done with a thread from its menus (the sidebar row's context
// menu, the thread's header), and the changes to your own state of it (§14.13),
// after T3 Code's (MIT; see THIRD_PARTY_NOTICES.md) threadActionMenu.logic.ts
// and showThreadUndoNotice.ts.
import type { QueryClient } from "@tanstack/react-query";
import { create } from "zustand";
import { api, call } from "@/api/client";
import type { components } from "@/api/cluster";
import { threadsQuery } from "@/api/queries";
import type { Thread, ThreadDetail } from "@/api/types";
import { sensitiveStateLease, sensitiveStateLeaseIsCurrent } from "./account-generation";
import { type SnoozePreset, settled, snoozePresets, snoozed, woke } from "./thread-list";

export type ThreadPatch = components["schemas"]["UpdateThreadState"];

export type ThreadActionId =
  | "find"
  | "pin"
  | "unpin"
  | "settle"
  | "unsettle"
  | "snooze"
  | `snooze:${string}`
  | "wake"
  | "rename"
  | "regenerate-title"
  | "mark-unread"
  | "auto-settle"
  | "auto-settle:on"
  | "auto-settle:off"
  | "copy"
  | "copy-link"
  | "copy-id"
  | "copy-reference"
  | "fork"
  | "add-to-board"
  | "archive"
  | "delete";

export type ThreadActionItem = {
  id: ThreadActionId;
  label: string;
  /** A snooze preset's wake time. */
  detail?: string;
  disabled?: boolean;
  destructive?: boolean;
  separatorBefore?: boolean;
  /** For a choice among the item's siblings. */
  checked?: boolean;
  /** The shortcut that does the same (`⌘⇧P`). */
  shortcut?: string;
  children?: ThreadActionItem[];
};

export type ThreadMenuState = {
  thread: Thread;
  now: Date;
  /** `autoSettleDays`: whether the thread is settled by being idle. */
  days: number | null;
  /** The thread is on screen, so find can open in it. */
  canFind: boolean;
  /** Its project has boards on, so it can be put on one. */
  boards?: boolean;
  shortcuts?: { pin?: string; settle?: string; find?: string; copyReference?: string };
  /** Its title is being made again. */
  regenerating?: boolean;
  /** It can be forked from its latest entry (the header's menu). */
  canFork?: boolean;
};

/** The thread's menu, in T3 Code's order. */
export function threadActionItems({ thread: t, now, days, canFind, boards, shortcuts, regenerating, canFork }: ThreadMenuState): ThreadActionItem[] {
  const at = now.getTime();
  const archived = t.status === "archived";
  const presets: SnoozePreset[] = snoozePresets(now);
  // The assistant's chat stays while it's on, and its runs are its own: find, copy and, for the chat, rename.
  if (t.kind === "assistant_home" || t.kind === "assistant_run") {
    return [
      ...(canFind ? [{ id: "find" as const, label: "Find in thread", shortcut: shortcuts?.find }] : []),
      ...(t.kind === "assistant_home" ? [{ id: "rename" as const, label: "Rename chat", separatorBefore: true }] : []),
      {
        id: "copy",
        label: "Copy",
        separatorBefore: true,
        children: [
          { id: "copy-link", label: "Link" },
          { id: "copy-id", label: "Thread ID" },
        ],
      },
    ];
  }
  return [
    ...(canFind ? [{ id: "find" as const, label: "Find in thread", shortcut: shortcuts?.find }] : []),
    t.pinned
      ? { id: "unpin" as const, label: "Unpin thread", shortcut: shortcuts?.pin }
      : { id: "pin" as const, label: "Pin thread", shortcut: shortcuts?.pin },
    settled(t, at, days)
      ? { id: "unsettle" as const, label: "Un-settle thread", shortcut: shortcuts?.settle }
      : { id: "settle" as const, label: "Settle thread", shortcut: shortcuts?.settle },
    snoozed(t, at)
      ? { id: "wake" as const, label: "Wake thread" }
      : {
          id: "snooze" as const,
          label: "Snooze",
          children: [
            ...presets.map((p) => ({ id: `snooze:${p.id}` as const, label: p.label, detail: p.when })),
            { id: "snooze:custom" as const, label: "Custom…", separatorBefore: presets.length > 0 },
          ],
        },
    { id: "rename", label: "Rename thread", separatorBefore: true, disabled: archived },
    {
      id: "regenerate-title",
      label: regenerating ? "Regenerating…" : "Regenerate title",
      disabled: archived || regenerating,
    },
    { id: "mark-unread", label: "Mark unread", disabled: t.latest_entry == null },
    {
      id: "auto-settle",
      label: "Auto-settle",
      children: [
        { id: "auto-settle:on", label: "Follow settings", checked: t.auto_settle },
        { id: "auto-settle:off", label: "Never", checked: !t.auto_settle },
      ],
    },
    {
      id: "copy",
      label: "Copy",
      separatorBefore: true,
      children: [
        { id: "copy-link", label: "Link" },
        { id: "copy-reference", label: "Thread", shortcut: shortcuts?.copyReference },
        { id: "copy-id", label: "Thread ID" },
      ],
    },
    ...(canFork && !archived ? [{ id: "fork" as const, label: "Fork thread" }] : []),
    ...(!boards || archived || t.side_of || t.spawned_by ? [] : [{ id: "add-to-board" as const, label: "Add to board…" }]),
    ...(archived
      ? []
      : [{ id: "archive" as const, label: "Archive thread", separatorBefore: true, disabled: t.status === "running" || t.status === "waiting" }]),
    { id: "delete", label: "Delete thread", destructive: true, separatorBefore: archived },
  ];
}

/** The menu for several selected threads (T3 Code's multi-select menu). */
export function bulkActionItems(threads: Thread[], now: Date): ThreadActionItem[] {
  const n = threads.length;
  const presets = snoozePresets(now);
  return [
    ...(threads.some((t) => !t.pinned) ? [{ id: "pin" as const, label: `Pin (${n})` }] : []),
    ...(threads.some((t) => t.pinned) ? [{ id: "unpin" as const, label: `Unpin (${n})` }] : []),
    { id: "settle", label: `Settle (${n})` },
    {
      id: "snooze",
      label: `Snooze (${n})`,
      children: [
        ...presets.map((p) => ({ id: `snooze:${p.id}` as const, label: p.label, detail: p.when })),
        { id: "snooze:custom" as const, label: "Custom…", separatorBefore: presets.length > 0 },
      ],
    },
    { id: "mark-unread", label: `Mark unread (${n})` },
    { id: "delete", label: `Delete (${n})`, destructive: true, separatorBefore: true },
  ];
}

/** Your state of the thread once `p` is applied, as the server will have it. */
export function applyPatch(t: Thread, p: ThreadPatch, now = new Date()): Thread {
  const iso = now.toISOString();
  const n = { ...t };
  if (p.pinned === true) {
    n.pinned = true;
    n.pin_order = p.pin_order ?? (t.pinned ? t.pin_order : null);
  } else if (p.pinned === false) {
    n.pinned = false;
    n.pin_order = null;
  } else if (p.pin_order != null) {
    n.pin_order = p.pin_order;
  }
  if (p.active_order != null) n.active_order = p.active_order;
  if (p.settled === true) Object.assign(n, { settled_at: iso, unsettled_at: null, snoozed_until: null });
  else if (p.settled === false) Object.assign(n, { settled_at: null, unsettled_at: iso });
  if (p.settled !== true && "snoozed_until" in p) {
    n.snoozed_until = p.snoozed_until ?? null;
    if (p.snoozed_until) n.settled_at = null;
  }
  if (p.auto_settle != null) n.auto_settle = p.auto_settle;
  if (p.seen === true) {
    n.unread = false;
    if (woke(t, now.getTime())) n.snoozed_until = null;
  } else if (p.seen === false) {
    n.unread = t.latest_entry != null;
  }
  return n;
}

const MINE = ["pinned", "pin_order", "active_order", "settled_at", "unsettled_at", "snoozed_until", "auto_settle", "unread"] as const;

/** Put your state of `t` in the caches that list or show it. */
export function putThread(qc: QueryClient, t: Thread) {
  const mine = Object.fromEntries(MINE.map((k) => [k, t[k]])) as Pick<Thread, (typeof MINE)[number]>;
  qc.setQueryData(threadsQuery(t.project).queryKey, (list) => list?.map((x) => (x.id === t.id ? { ...x, ...mine } : x)));
  qc.setQueryData<ThreadDetail>(["thread", t.id], (d) => d && { ...d, thread: { ...d.thread, ...mine } });
}

/** The thread as the caches have it now. */
export function cached(qc: QueryClient, t: Thread): Thread {
  return qc.getQueryData(threadsQuery(t.project).queryKey)?.find((x) => x.id === t.id) ?? t;
}

/** Change your state of a thread, showing the change at once; on failure, as it was. */
export async function patchThread(qc: QueryClient, t: Thread, p: ThreadPatch): Promise<Thread> {
  const before = cached(qc, t);
  putThread(qc, applyPatch(before, p));
  try {
    const next = await call(api.PATCH("/v1/threads/{id}/state", { params: { path: { id: t.id } }, body: p }));
    putThread(qc, next);
    return next;
  } catch (e) {
    putThread(qc, before);
    throw e;
  }
}

/** What puts back a thread's state from before a change (T3 Code's undo for settle, snooze and unpin). */
export function inverse(before: Thread, p: ThreadPatch): ThreadPatch {
  const out: ThreadPatch = {};
  if (p.pinned !== undefined || p.pin_order != null) {
    out.pinned = before.pinned;
    if (before.pinned && before.pin_order != null) out.pin_order = before.pin_order;
  }
  if (p.settled !== undefined || p.snoozed_until) out.settled = !!before.settled_at;
  if (p.settled === true ? !!before.snoozed_until : "snoozed_until" in p) out.snoozed_until = before.snoozed_until ?? null;
  if (p.auto_settle != null) out.auto_settle = before.auto_settle;
  if (p.seen === false) out.seen = true;
  return out;
}

export type UndoAction = "Settled" | "Snoozed" | "Unpinned" | "Discarded" | "Marked unread";

type Notice = { action: UndoAction; count: number };
type PendingUndo = Notice & { generation: number; undos: (() => Promise<unknown> | void)[] };

/** The last thread action that can be undone, for 5 seconds (T3 Code's undo notice). */
export const useThreadUndo = create<{ notice: Notice | null }>(() => ({ notice: null }));

let expiry: ReturnType<typeof setTimeout> | undefined;
let pendingUndo: PendingUndo | undefined;

/** Cancel the timer and erase callback closures before another account can load. */
export function clearThreadUndo() {
  const timer = expiry;
  expiry = undefined;
  pendingUndo = undefined;
  if (timer !== undefined) clearTimeout(timer);
  useThreadUndo.setState({ notice: null });
}

/** Offer to undo an action; the same action again soon after joins it. */
export function offerUndo(action: UndoAction, undo: () => Promise<unknown> | void) {
  const generation = sensitiveStateLease();
  const undos = pendingUndo?.action === action && pendingUndo.generation === generation ? [...pendingUndo.undos, undo] : [undo];
  const next = { action, count: undos.length, generation, undos };
  pendingUndo = next;
  useThreadUndo.setState({ notice: { action, count: undos.length } });
  if (expiry !== undefined) clearTimeout(expiry);
  expiry = setTimeout(() => {
    if (pendingUndo !== next) return;
    expiry = undefined;
    pendingUndo = undefined;
    useThreadUndo.setState({ notice: null });
  }, 5_000);
}

/** Undo the action on offer, if one is. */
export function undoLatest(): boolean {
  const notice = pendingUndo;
  if (!notice || !sensitiveStateLeaseIsCurrent(notice.generation)) {
    clearThreadUndo();
    return false;
  }
  clearThreadUndo();
  for (const undo of notice.undos) void undo();
  return true;
}

/** "Settled", "Snoozed 3 threads". */
export function undoSummary(n: Pick<Notice, "action" | "count">): string {
  const noun = n.action === "Discarded" ? "draft" : "thread";
  return n.count === 1 ? n.action : `${n.action} ${n.count} ${noun}s`;
}

/** The undo offered for a change of your state, if the change is one T3 Code offers to undo. */
export function undoFor(p: ThreadPatch, before: Thread): UndoAction | null {
  if (p.settled === true && !before.settled_at) return "Settled";
  if (p.snoozed_until) return "Snoozed";
  if (p.pinned === false && before.pinned) return "Unpinned";
  if (p.seen === false) return "Marked unread";
  return null;
}

/** The threads picked in the sidebar with mod+click and shift+click (T3 Code's thread selection). */
export const useThreadSelection = create<{ ids: string[]; anchor?: string }>(() => ({ ids: [] }));

/** Toggle `id` (mod+click), or pick from the anchor to it in `order` (shift+click). */
export function pick(id: string, order: string[], range: boolean) {
  const { ids, anchor } = useThreadSelection.getState();
  const from = anchor ? order.indexOf(anchor) : -1;
  const to = order.indexOf(id);
  if (range && from >= 0 && to >= 0) {
    const span = order.slice(Math.min(from, to), Math.max(from, to) + 1);
    useThreadSelection.setState({ ids: [...new Set([...ids, ...span])], anchor });
    return;
  }
  useThreadSelection.setState({ ids: ids.includes(id) ? ids.filter((x) => x !== id) : [...ids, id], anchor: id });
}

export const clearSelection = () => useThreadSelection.setState({ ids: [], anchor: undefined });

/** Clear account-bearing thread actions even if one backing store fails. */
export function clearThreadActionState() {
  let failure: unknown;
  let failed = false;
  try {
    clearThreadUndo();
  } catch (error) {
    failure = error;
    failed = true;
  }
  try {
    clearSelection();
  } catch (error) {
    if (!failed) failure = error;
    failed = true;
  }
  if (failed) throw failure;
}
