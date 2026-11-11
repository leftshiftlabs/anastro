import { expect, test } from "vitest";
import { initialGuard, TYPING_IDLE_MS, updateGuard } from "./typing-guard";

test("a request that arrives while you type is held until you pause, leave the composer or send", () => {
  let s = updateGuard(initialGuard(), { type: "focus" });
  s = updateGuard(s, { type: "type", now: 1_000 });
  s = updateGuard(s, { type: "requests", ids: ["a1"], now: 1_500 });
  expect([...s.held]).toEqual(["a1"]);
  // Seen once, it isn't held again.
  for (const end of ["idle", "send", "blur"] as const) {
    const after = updateGuard(s, { type: end });
    expect(after.held.size).toBe(0);
    expect(updateGuard(updateGuard(after, { type: "type", now: 2_000 }), { type: "requests", ids: ["a1"], now: 2_100 }).held.size).toBe(0);
  }
});

test("one that arrives after a pause, or with the composer not focused, shows at once", () => {
  let s = updateGuard(initialGuard(), { type: "focus" });
  s = updateGuard(s, { type: "type", now: 1_000 });
  expect(updateGuard(s, { type: "requests", ids: ["a1"], now: 1_000 + TYPING_IDLE_MS }).held.size).toBe(0);
  const unfocused = updateGuard(updateGuard(s, { type: "blur" }), { type: "type", now: 5_000 });
  expect(updateGuard(unfocused, { type: "requests", ids: ["q1"], now: 5_100 }).held.size).toBe(0);
});

test("a held request that goes away isn't held any more", () => {
  let s = updateGuard(initialGuard(), { type: "focus" });
  s = updateGuard(s, { type: "type", now: 1_000 });
  s = updateGuard(s, { type: "requests", ids: ["a1", "a2"], now: 1_100 });
  expect(updateGuard(s, { type: "requests", ids: ["a2"], now: 1_200 }).held).toEqual(new Set(["a2"]));
});
