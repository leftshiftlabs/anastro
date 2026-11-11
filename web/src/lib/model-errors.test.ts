import { expect, test } from "vitest";
import { upcoming } from "./format";
import { modelErrorText, runFailureText, usageLimit, usageLimitText } from "./model-errors";

const limited = `429 ${JSON.stringify({ title: "Too Many Requests", detail: 'limit reached on "work", resets at 2026-11-11T15:00:00Z' })}`;

test("a usage limit says when it resets, from the gateway's problem", () => {
  expect(usageLimit(limited)).toEqual({ resetAt: Date.parse("2026-11-11T15:00:00Z") });
  // Pi's error as the log keeps it reads the same.
  expect(usageLimit(modelErrorText(limited))).toEqual({ resetAt: Date.parse("2026-11-11T15:00:00Z") });
  expect(usageLimit("429 Too Many Requests")).toEqual({});
  expect(usageLimit("500 upstream failed")).toBeNull();
});

test("a usage limit reads as when to retry, in your zone", () => {
  const zone = new Intl.DateTimeFormat().resolvedOptions().timeZone;
  const at = Date.parse("2026-11-11T15:00:00Z");
  expect(usageLimitText({ resetAt: at }, upcoming)).toBe(`Usage limit reached. Retry after ${upcoming(at)} (${zone}).`);
  expect(usageLimitText({}, upcoming)).toBe("Usage limit reached.");
  expect(runFailureText("model_error", modelErrorText(limited))).toMatch(/^Usage limit reached\. Retry after/);
});

test("a time to come names tomorrow", () => {
  const now = new Date(2026, 10, 11, 20, 0).getTime();
  expect(upcoming(new Date(2026, 10, 12, 9, 5).getTime(), now)).toMatch(/^tomorrow at /);
  expect(upcoming(new Date(2026, 10, 11, 21, 0).getTime(), now)).not.toMatch(/tomorrow/);
});
