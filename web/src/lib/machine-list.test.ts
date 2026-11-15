import { describe, expect, test } from "vitest";
import { machine, thread } from "@/test/fake-api";
import { sidebarMachines } from "./machine-list";

const NOW = Date.parse("2026-11-10T12:00:00Z");
const ago = (ms: number) => new Date(NOW - ms).toISOString();
const t = (over: Parameters<typeof thread>[0]) => thread({ last_activity_at: ago(60_000), ...over }).thread;

describe("sidebar machines", () => {
  test("machines of settled, archived or deleted threads leave the list", () => {
    const threads = [t({ id: "live" }), t({ id: "done", settled_at: ago(1) })];
    const { shown, settled } = sidebarMachines(
      [
        machine({ id: "a", thread: "live", created_by: { kind: "thread", id: "live" } }),
        machine({ id: "b", thread: "done", created_by: { kind: "thread", id: "done" } }),
        machine({ id: "c", thread: null, created_by: { kind: "thread", id: "archived" }, state: "stopped" }),
        machine({ id: "d", thread: null, created_by: { kind: "user", id: "u1" }, state: "stopped" }),
        machine({ id: "e", state: "destroyed" }),
      ],
      threads,
      NOW,
      7,
    );
    expect(shown.map((m) => m.id)).toEqual(["a", "d"]);
    expect(settled.map((m) => m.id)).toEqual(["b", "c"]);
  });

  test("before the threads load, every machine is listed", () => {
    const { shown, settled } = sidebarMachines([machine({ thread: "gone" })], undefined, NOW, 7);
    expect(shown).toHaveLength(1);
    expect(settled).toHaveLength(0);
  });

  test("running machines first, then by latest activity", () => {
    const threads = [t({ id: "t1" })];
    const { shown } = sidebarMachines(
      [
        machine({ id: "old-stopped", state: "stopped", last_activity: ago(3_000) }),
        machine({ id: "new-stopped", state: "stopped", last_activity: ago(1_000) }),
        machine({ id: "running", state: "running", last_activity: ago(9_000) }),
        machine({ id: "starting", state: "starting", last_activity: ago(1_000) }),
      ],
      threads,
      NOW,
      7,
    );
    expect(shown.map((m) => m.id)).toEqual(["running", "starting", "new-stopped", "old-stopped"]);
  });
});
