import { expect, test } from "vitest";
import { thread } from "@/test/fake-api";
import { dropTarget, dropVerb, itemId, listItems, markerId, planDrop } from "./sidebar-drag";

const t = (id: string, extra: Record<string, unknown> = {}) => thread({ id, ...extra }).thread;
const p1 = { project: "p1", working: false, snoozed: true };
const items = listItems(
  [
    {
      ...p1,
      rows: [
        { thread: t("a", { pinned: true, pin_order: 0 }), section: "pinned" },
        { thread: t("b", { pinned: true, pin_order: 1 }), section: "pinned" },
        { thread: t("c"), section: "active" },
        { thread: t("z"), section: "snoozed" },
      ],
    },
    { project: "p2", working: false, snoozed: false, rows: [{ thread: t("d", { project: "p2" }), section: "active" }] },
  ],
  [t("s")],
);

test("the list has each open folder's sections, then the settled shelf", () => {
  expect(items.map(itemId)).toEqual([
    markerId("pinned-header", "p1"), "a", "b", markerId("pinned-divider", "p1"), markerId("active-placeholder", "p1"), "c",
    markerId("snoozed-header", "p1"), "z",
    markerId("pinned-header", "p2"), markerId("pinned-divider", "p2"), markerId("active-placeholder", "p2"), "d",
    markerId("settled-header"), markerId("settled-placeholder"), "s",
  ]);
});

test("a drop lands in the section and folder of the slot it takes", () => {
  expect(dropTarget(items, "b", "a")).toEqual({ section: "pinned", project: "p1", pinnedOrder: ["b", "a"] });
  expect(dropTarget(items, "c", "b")).toEqual({ section: "pinned", project: "p1", pinnedOrder: ["a", "c", "b"] });
  // Over a folder's Pinned label from below: first among its pins.
  expect(dropTarget(items, "c", markerId("pinned-header", "p1"))).toEqual({ section: "pinned", project: "p1", pinnedOrder: ["c", "a", "b"] });
  expect(dropTarget(items, "a", "c")).toMatchObject({ section: "active", project: "p1", pinnedOrder: ["b"] });
  expect(dropTarget(items, "d", markerId("pinned-header", "p2"))).toMatchObject({ section: "pinned", project: "p2", pinnedOrder: ["d"] });
  expect(dropTarget(items, "c", markerId("settled-header"))).toMatchObject({ section: "settled", project: null });
  // Snoozed and working rows come from a thread's state, not a drop.
  expect(dropTarget(items, "c", "z")).toBeNull();
});

test("a drop's plan: the patch to undo, and the pins renumbered", () => {
  const pins = [t("a", { pinned: true, pin_order: 0 }), t("b", { pinned: true, pin_order: 1 })];
  const pin = (id: string, over: string) => planDrop(t(id), "active", dropTarget(items, id, over)!, pins);
  expect(pin("c", "b")).toEqual({ patch: { pinned: true, pin_order: 1 }, renumber: [{ id: "b", pin_order: 2 }] });
  expect(planDrop(pins[1], "pinned", dropTarget(items, "b", "a")!, pins)).toEqual({ patch: null, renumber: [{ id: "b", pin_order: 0 }, { id: "a", pin_order: 1 }] });
  expect(planDrop(pins[0], "pinned", { section: "pinned", project: "p1", pinnedOrder: ["a", "b"] }, pins)).toBeNull();
  expect(planDrop(pins[0], "pinned", dropTarget(items, "a", "c")!, pins)).toEqual({ patch: { pinned: false }, renumber: [] });
  expect(planDrop(pins[0], "pinned", { section: "settled", project: null, pinnedOrder: [] }, pins)).toEqual({ patch: { settled: true, pinned: false }, renumber: [] });
  expect(planDrop(t("s"), "settled", { section: "active", project: "p1", pinnedOrder: [] }, pins)).toEqual({ patch: { settled: false }, renumber: [] });
  expect(planDrop(t("z"), "snoozed", { section: "pinned", project: "p1", pinnedOrder: ["z", "a", "b"] }, pins)).toEqual({
    patch: { pinned: true, pin_order: 0, snoozed_until: null },
    renumber: [{ id: "a", pin_order: 1 }, { id: "b", pin_order: 2 }],
  });
  // The active list is by time; a working row only drags out.
  expect(planDrop(t("c"), "active", { section: "active", project: "p1", pinnedOrder: [] }, pins)).toBeNull();
  expect(planDrop(t("w"), "working", { section: "settled", project: null, pinnedOrder: [] }, pins)).toBeNull();
});

test("a dragged row names what dropping it does", () => {
  expect(dropVerb("active", "pinned")).toBe("pin");
  expect(dropVerb("pinned", "active")).toBe("unpin");
  expect(dropVerb("active", "settled")).toBe("settle");
  expect(dropVerb("settled", "active")).toBe("unsettle");
  expect(dropVerb("snoozed", "active")).toBe("wake");
  expect(dropVerb("active", "active")).toBeNull();
  expect(dropVerb("active", null)).toBeNull();
});
