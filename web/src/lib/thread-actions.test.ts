import { afterEach, expect, test, vi } from "vitest";
import { thread } from "@/test/fake-api";
import { invalidateSensitiveStateLeases } from "./account-generation";
import {
  applyPatch,
  bulkActionItems,
  clearSelection,
  clearThreadUndo,
  inverse,
  offerUndo,
  pick,
  threadActionItems,
  undoFor,
  undoLatest,
  undoSummary,
  useThreadSelection,
  useThreadUndo,
} from "./thread-actions";

const NOW = new Date("2026-11-10T12:00:00Z");
const t = (over: Parameters<typeof thread>[0] = {}) => thread({ last_activity_at: "2026-11-10T11:00:00Z", ...over }).thread;

afterEach(() => {
  clearThreadUndo();
  clearSelection();
});

test("the menu is T3 Code's: find, pin, settle, snooze, rename, regenerate, unread, auto-settle, copy, add to board, archive, delete", () => {
  const items = threadActionItems({ thread: t(), now: NOW, days: 7, canFind: true, boards: true });
  expect(items.map((i) => i.label)).toEqual([
    "Find in thread",
    "Pin thread",
    "Settle thread",
    "Snooze",
    "Rename thread",
    "Regenerate title",
    "Mark unread",
    "Auto-settle",
    "Copy",
    "Add to board…",
    "Archive thread",
    "Delete thread",
  ]);
  expect(threadActionItems({ thread: t({ spawned_by: "parent" }), now: NOW, days: 7, canFind: false, boards: true }).some((i) => i.id === "add-to-board")).toBe(false);
  // Only where boards are on.
  expect(threadActionItems({ thread: t(), now: NOW, days: 7, canFind: false }).some((i) => i.id === "add-to-board")).toBe(false);
  expect(items.find((i) => i.id === "snooze")?.children?.at(-1)?.label).toBe("Custom…");
  expect(items.find((i) => i.id === "copy")?.children?.map((c) => c.label)).toEqual(["Link", "Thread", "Thread ID"]);
  // What it is, it undoes.
  const other = threadActionItems({
    thread: t({ pinned: true, settled_at: NOW.toISOString(), snoozed_until: "2026-11-11T09:00:00Z", status: "running" }),
    now: NOW,
    days: 7,
    canFind: false,
  });
  expect(other.map((i) => i.label).slice(0, 3)).toEqual(["Unpin thread", "Un-settle thread", "Wake thread"]);
  expect(other.find((i) => i.id === "archive")?.disabled).toBe(true);
  expect(bulkActionItems([t(), t({ pinned: true })], NOW).map((i) => i.label)).toEqual([
    "Pin (2)",
    "Unpin (2)",
    "Settle (2)",
    "Snooze (2)",
    "Mark unread (2)",
    "Delete (2)",
  ]);
});

test("a change shows as the server will have it, and its inverse puts it back", () => {
  const before = t({ pinned: true, pin_order: 3, snoozed_until: "2026-11-12T09:00:00Z" });
  const settled = applyPatch(before, { settled: true }, NOW);
  expect(settled).toMatchObject({ settled_at: NOW.toISOString(), snoozed_until: null, pinned: true });
  expect(inverse(before, { settled: true })).toEqual({ settled: false, snoozed_until: "2026-11-12T09:00:00Z" });
  expect(applyPatch(before, { pinned: false })).toMatchObject({ pinned: false, pin_order: null });
  expect(inverse(before, { pinned: false })).toEqual({ pinned: true, pin_order: 3 });
  expect(applyPatch(t({ latest_entry: 4 }), { seen: false }).unread).toBe(true);
  expect(applyPatch(t({ unread: true, snoozed_until: "2026-11-10T11:00:00Z" }), { seen: true }, NOW)).toMatchObject({
    unread: false,
    snoozed_until: null,
  });
  expect(undoFor({ settled: true }, before)).toBe("Settled");
  expect(undoFor({ snoozed_until: "2026-11-11T09:00:00Z" }, before)).toBe("Snoozed");
  expect(undoFor({ pinned: false }, before)).toBe("Unpinned");
  expect(undoFor({ pinned: true }, before)).toBeNull();
});

test("an undo groups the same action and runs them all; it lapses after 5 seconds", () => {
  vi.useFakeTimers();
  const undone: string[] = [];
  offerUndo("Settled", () => void undone.push("a"));
  offerUndo("Settled", () => void undone.push("b"));
  expect(undoSummary(useThreadUndo.getState().notice!)).toBe("Settled 2 threads");
  expect(undoLatest()).toBe(true);
  expect(undone).toEqual(["a", "b"]);
  expect(undoLatest()).toBe(false);
  offerUndo("Snoozed", () => void undone.push("expired"));
  vi.advanceTimersByTime(5_001);
  expect(useThreadUndo.getState().notice).toBeNull();
  expect(undoLatest()).toBe(false);
  expect(undone).toEqual(["a", "b"]);
  vi.useRealTimers();
});

test("an undo captured under a stale account lease is rejected", () => {
  const undo = vi.fn();
  offerUndo("Discarded", undo);
  invalidateSensitiveStateLeases();

  expect(undoLatest()).toBe(false);
  expect(undo).not.toHaveBeenCalled();
  expect(useThreadUndo.getState().notice).toBeNull();
});

test("mod+click toggles a thread into the selection; shift+click takes the range", () => {
  const order = ["a", "b", "c", "d"];
  pick("b", order, false);
  pick("d", order, true);
  expect(useThreadSelection.getState().ids).toEqual(["b", "c", "d"]);
  pick("c", order, false);
  expect(useThreadSelection.getState().ids).toEqual(["b", "d"]);
});
