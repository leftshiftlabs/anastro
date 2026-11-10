import { expect, test } from "vitest";
import { useUi } from "./store";

test("each thread keeps its panel, and gets it back after a reload", async () => {
  const ui = useUi.getState();
  ui.showThread("t1");
  ui.inspectFile("m1", "src/main.rs");
  ui.setPanel({ width: 700 });

  ui.showThread("t2");
  expect(useUi.getState().inspector).toEqual({ tab: "machine", machine: undefined });
  expect(useUi.getState().panel.width).toBe(540);
  ui.inspectDiff("m2", { from: "s0", to: "s1", path: "auth.ts" });

  ui.showThread(undefined);
  ui.inspect("term", "m3");

  ui.showThread("t1");
  expect(useUi.getState()).toMatchObject({ inspector: { tab: "files", machine: "m1" }, files: { m1: "src/main.rs" }, panel: { width: 700 } });

  // A reload: the panel outside threads as it was, each thread's when it shows.
  const stored = localStorage.getItem("anastro.ui")!;
  useUi.setState({ thread: undefined, threads: {}, inspector: { tab: "machine" }, diff: undefined, files: {} });
  localStorage.setItem("anastro.ui", stored);
  await useUi.persist.rehydrate();
  expect(useUi.getState().inspector).toEqual({ tab: "term", machine: "m3" });
  useUi.getState().showThread("t2");
  expect(useUi.getState().inspector).toEqual({ tab: "diff", machine: "m2" });
  expect(useUi.getState().diff).toEqual({ machine: "m2", from: "s0", to: "s1" });
  useUi.getState().showThread("t1");
  expect(useUi.getState()).toMatchObject({ inspector: { tab: "files", machine: "m1" }, files: { m1: "src/main.rs" }, panel: { width: 700 } });
});
