import { expect, test } from "vitest";
import { thread } from "@/test/fake-api";
import { dropTarget, dropVerb, itemId, listItems, markerId, planDrop } from "./sidebar-drag";

const t = (id: string, extra: Record<string, unknown> = {}) => thread({ id, ...extra }).thread;
const p1 = { project: "p1", snoozed: true };
const items = listItems(
  [
    {
      ...p1,
      rows: [
        { thread: t("a", { pinned: true, pin_order: 0 }), section: "pinned" },
        { thread: t("b", { pinned: true, pin_order: 1 }), section: "pinned" },
        { thread: t("c"), section: "active" },
        { thread: t("e"), section: "active" },
        { thread: t("z"), section: "snoozed" },
      ],
    },
    { project: "p2", snoozed: false, rows: [{ thread: t("d", { project: "p2" }), section: "active" }] },
  ],
  [t("s")],
);

test("the list has each open folder's sections, then the settled shelf", () => {
  expect(items.map(itemId)).toEqual([
    markerId("pinned-header", "p1"), "a", "b", markerId("pinned-divider", "p1"), markerId("active-placeholder", "p1"), "c", "e",
    markerId("snoozed-header", "p1"), "z",
    markerId("pinned-header", "p2"), markerId("pinned-divider", "p2"), markerId("active-placeholder", "p2"), "d",
    markerId("settled-header"), markerId("settled-placeholder"), "s",
  ]);
});

test("a drop lands in the section and folder of the slot it takes", () => {
  expect(dropTarget(items, "b", "a")).toEqual({ section: "pinned", project: "p1", pinnedOrder: ["b", "a"], activeOrder: ["c", "e"] });
  expect(dropTarget(items, "c", "b")).toEqual({ section: "pinned", project: "p1", pinnedOrder: ["a", "c", "b"], activeOrder: ["e"] });
  // Over a folder's Pinned label from below: first among its pins.
  expect(dropTarget(items, "c", markerId("pinned-header", "p1"))).toMatchObject({ section: "pinned", project: "p1", pinnedOrder: ["c", "a", "b"] });
  expect(dropTarget(items, "a", "c")).toEqual({ section: "active", project: "p1", pinnedOrder: ["b"], activeOrder: ["c", "a", "e"] });
  expect(dropTarget(items, "e", "c")).toMatchObject({ section: "active", project: "p1", activeOrder: ["e", "c"] });
  expect(dropTarget(items, "d", markerId("pinned-header", "p2"))).toMatchObject({ section: "pinned", project: "p2", pinnedOrder: ["d"] });
  expect(dropTarget(items, "c", markerId("settled-header"))).toMatchObject({ section: "settled", project: null });
  // Snoozed rows come from snoozing, not a drop.
  expect(dropTarget(items, "c", "z")).toBeNull();
});

test("a drop's plan: the patch to undo, and the rows around it renumbered", () => {
  const pins = [t("a", { pinned: true, pin_order: 0 }), t("b", { pinned: true, pin_order: 1 })];
  const actives = [t("c"), t("e", { active_order: 1 })];
  const plan = (thread: ReturnType<typeof t>, from: Parameters<typeof planDrop>[1], over: string) =>
    planDrop(thread, from, dropTarget(items, thread.id, over)!, pins, actives);
  const to = (section: "pinned" | "active" | "settled", order: string[] = []) => ({
    section, project: section === "settled" ? null : "p1", pinnedOrder: section === "pinned" ? order : [], activeOrder: section === "active" ? order : [],
  });
  const pin = (n: number) => ({ pinned: true, pin_order: n });
  expect(plan(actives[0], "active", "b")).toEqual({ patch: pin(1), renumber: [{ id: "b", patch: pin(2) }] });
  expect(plan(pins[1], "pinned", "a")).toEqual({ patch: null, renumber: [{ id: "b", patch: pin(0) }, { id: "a", patch: pin(1) }] });
  expect(planDrop(pins[0], "pinned", to("pinned", ["a", "b"]), pins, actives)).toBeNull();
  // Unpinned where it's dropped among the active ones.
  expect(plan(pins[0], "pinned", "c")).toEqual({
    patch: { active_order: 1, pinned: false },
    renumber: [{ id: "c", patch: { active_order: 0 } }, { id: "e", patch: { active_order: 2 } }],
  });
  expect(planDrop(pins[0], "pinned", to("settled"), pins, actives)).toEqual({ patch: { settled: true, pinned: false }, renumber: [] });
  expect(planDrop(t("s"), "settled", to("active", ["c", "s", "e"]), pins, actives)).toEqual({
    patch: { active_order: 1, settled: false },
    renumber: [{ id: "c", patch: { active_order: 0 } }, { id: "e", patch: { active_order: 2 } }],
  });
  expect(planDrop(t("z"), "snoozed", to("pinned", ["z", "a", "b"]), pins, actives)).toEqual({
    patch: { ...pin(0), snoozed_until: null },
    renumber: [{ id: "a", patch: pin(1) }, { id: "b", patch: pin(2) }],
  });
  // Moved among the active ones (running or not), it takes its place; left where it was, nothing.
  expect(plan(actives[1], "active", "c")).toEqual({
    patch: null,
    renumber: [{ id: "e", patch: { active_order: 0 } }, { id: "c", patch: { active_order: 1 } }],
  });
  expect(planDrop(actives[0], "active", to("active", ["c", "e"]), pins, actives)).toBeNull();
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
