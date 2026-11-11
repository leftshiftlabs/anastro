import { expect, test } from "vitest";
import { DRAWER_HEIGHT, drawerOf, useUi } from "./store";

test("a side chat opens in a tab of the thread's panel, once, keeping the machine shown", () => {
  const ui = useUi.getState();
  ui.showThread("t5");
  ui.inspect("diff", "m1");
  ui.openSideChat("s1");
  ui.openSideChat("s1");
  expect(useUi.getState().tabs).toEqual([
    { id: "diff", kind: "diff" },
    { id: "side:s1", kind: "side", thread: "s1" },
  ]);
  expect(useUi.getState().inspector).toEqual({ tab: "side:s1", machine: "m1" });
  ui.showThread("t6");
  expect(useUi.getState().tabs).toEqual([]);
  ui.showThread("t5");
  expect(useUi.getState().inspector.tab).toBe("side:s1");
  ui.showThread(undefined);
});

test("each thread keeps its panel, and gets it back after a reload", async () => {
  const ui = useUi.getState();
  ui.showThread("t1");
  ui.inspectFile("m1", "src/main.rs");
  ui.setPanel({ width: 700 });

  ui.showThread("t2");
  expect(useUi.getState()).toMatchObject({ inspector: { tab: null, machine: undefined }, tabs: [] });
  expect(useUi.getState().panel.width).toBe(540);
  ui.inspectDiff("m2", { from: "s0", to: "s1", path: "auth.ts" });

  ui.showThread(undefined);
  ui.inspect("term", "m3");

  ui.showThread("t1");
  expect(useUi.getState()).toMatchObject({ inspector: { tab: "file:m1:src/main.rs", machine: "m1" }, panel: { width: 700 } });

  // A reload: the panel outside threads as it was, each thread's when it shows.
  const stored = localStorage.getItem("anastro.ui")!;
  useUi.setState({ thread: undefined, threads: {}, inspector: { tab: null }, tabs: [], diff: undefined });
  localStorage.setItem("anastro.ui", stored);
  await useUi.persist.rehydrate();
  expect(useUi.getState().inspector).toEqual({ tab: "term", machine: "m3" });
  useUi.getState().showThread("t2");
  expect(useUi.getState().inspector).toEqual({ tab: "diff", machine: "m2" });
  expect(useUi.getState().diff).toEqual({ machine: "m2", from: "s0", to: "s1" });
  useUi.getState().showThread("t1");
  expect(useUi.getState()).toMatchObject({ inspector: { tab: "file:m1:src/main.rs", machine: "m1" }, panel: { width: 700 } });
  expect(useUi.getState().tabs).toEqual([{ id: "file:m1:src/main.rs", kind: "file", machine: "m1", path: "src/main.rs" }]);
});

test("the tabs you open, close and reopen, latest first; the one shown comes back first", () => {
  const ui = useUi.getState();
  ui.showThread("t1");
  ui.inspect("diff", "m1");
  ui.inspect("files");
  ui.inspect("machine");
  ui.inspect("term");
  ui.activateTab("files");
  expect(useUi.getState()).toMatchObject({ tabs: ["diff", "files", "machine", "term"].map((id) => ({ id, kind: id })), inspector: { tab: "files", machine: "m1" } });

  ui.closeTabsToRight("files");
  expect(useUi.getState().tabs.map((t) => t.id)).toEqual(["diff", "files"]);
  expect(useUi.getState().closed.map((t) => t.id)).toEqual(["term", "machine"]);
  ui.closeTab("files");
  expect(useUi.getState()).toMatchObject({ inspector: { tab: "diff" }, panel: { open: true } });
  ui.closeAllTabs();
  expect(useUi.getState()).toMatchObject({ tabs: [], inspector: { tab: null }, panel: { open: false } });
  expect(useUi.getState().closed.map((t) => t.id)).toEqual(["diff", "files", "term", "machine"]);

  ui.reopenClosedTab();
  ui.reopenClosedTab();
  expect(useUi.getState()).toMatchObject({ tabs: [{ id: "diff" }, { id: "files" }], inspector: { tab: "files" }, panel: { open: true } });
  ui.moveTab("files", 0);
  ui.inspect("term");
  ui.reopenClosedTab();
  expect(useUi.getState().tabs.map((t) => t.id)).toEqual(["files", "diff", "term", "machine"]);
  expect(useUi.getState().closed).toEqual([]);

  // Each thread has its own.
  ui.showThread("t2");
  expect(useUi.getState()).toMatchObject({ tabs: [], closed: [] });
  ui.showThread("t1");
  expect(useUi.getState().tabs).toHaveLength(4);
});

test("a panel kept before tabs were yours opens with the tab it showed", async () => {
  localStorage.setItem("anastro.ui", JSON.stringify({ state: { threads: { "": { tab: "diff", machine: "m1", files: {}, width: 540 } } }, version: 0 }));
  await useUi.persist.rehydrate();
  expect(useUi.getState()).toMatchObject({ tabs: [{ id: "diff", kind: "diff" }], inspector: { tab: "diff", machine: "m1" } });
});

test("a panel kept with plan mode's Plan tab opens without it", async () => {
  const plan = { id: "plan", kind: "plan" };
  const kept = { tabs: [plan, { id: "files", kind: "files" }], tab: "plan", closed: [plan], width: 540 };
  localStorage.setItem("anastro.ui", JSON.stringify({ state: { threads: { "": kept, t1: kept } }, version: 0 }));
  await useUi.persist.rehydrate();
  expect(useUi.getState()).toMatchObject({ tabs: [{ id: "files" }], closed: [], inspector: { tab: "files" } });
  useUi.getState().showThread("t1");
  expect(useUi.getState()).toMatchObject({ tabs: [{ id: "files" }], closed: [], inspector: { tab: "files" } });
});

test("each thread keeps its terminal drawer, shown or not, how tall and on which machine, across a reload", async () => {
  const ui = useUi.getState();
  ui.showThread("t1");
  expect(drawerOf(useUi.getState())).toEqual({ open: false, height: DRAWER_HEIGHT });
  ui.toggleDrawer();
  ui.setDrawer({ height: 400 });
  ui.openDrawer("m2");
  expect(drawerOf(useUi.getState())).toEqual({ open: true, height: 400, machine: "m2" });

  ui.showThread("t2");
  expect(drawerOf(useUi.getState()).open).toBe(false);
  // Outside threads, its machine is the one shown.
  ui.showThread(undefined);
  ui.openDrawer("m3");
  expect(useUi.getState().inspector.machine).toBe("m3");
  expect(drawerOf(useUi.getState())).toEqual({ open: true, height: DRAWER_HEIGHT });

  const stored = localStorage.getItem("anastro.ui")!;
  useUi.setState({ drawers: {} });
  localStorage.setItem("anastro.ui", stored);
  await useUi.persist.rehydrate();
  useUi.getState().showThread("t1");
  expect(drawerOf(useUi.getState())).toEqual({ open: true, height: 400, machine: "m2" });
  useUi.getState().toggleDrawer();
  expect(drawerOf(useUi.getState()).open).toBe(false);
});
