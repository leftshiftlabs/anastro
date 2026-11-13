import { expect, test } from "vitest";
import { type Activity, announcement } from "./thread-activity";

const at = (status: Activity["status"], request: string | null = null, stopped = false): Activity => ({ status, request, stopped });

test("opening a thread says nothing of what already happened", () => {
  expect(announcement(null, at("approval", "a1"))).toBeNull();
  expect(announcement(null, at("idle"))).toBeNull();
});

test("it says when the thread needs you, once a request", () => {
  expect(announcement(at("working"), at("approval", "a1"))).toBe("Needs approval");
  expect(announcement(at("approval", "a1"), at("approval", "a1"))).toBeNull();
  expect(announcement(at("approval", "a1"), at("approval", "a2"))).toBe("Needs approval");
  expect(announcement(at("working"), at("input", "q1"))).toBe("Needs your input");
});

test("it says how the work ended: done, stopped or failed; not that it started", () => {
  expect(announcement(at("working"), at("idle"))).toBe("Done");
  expect(announcement(at("approval", "a1"), at("idle", null, true))).toBe("Stopped");
  expect(announcement(at("working"), at("failed"))).toBe("Failed");
  expect(announcement(at("idle"), at("working"))).toBeNull();
  expect(announcement(at("failed"), at("idle"))).toBeNull();
});

test("usage limits announce a pause and don't announce a completed task when recovery starts", () => {
  expect(announcement(at("working"), at("paused"))).toBe("Paused for usage limit");
  expect(announcement(at("paused"), at("paused"))).toBeNull();
  expect(announcement(at("paused"), at("idle"))).toBeNull();
});
