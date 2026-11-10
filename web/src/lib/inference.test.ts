import { expect, test } from "vitest";
import { fmt, windows } from "./inference";

test("reads Codex windows from the headers last seen", () => {
  const w = windows({
    "x-codex-primary-used-percent": "12.5",
    "x-codex-primary-window-minutes": "300",
    "x-codex-primary-reset-after-seconds": "600",
    "x-codex-secondary-used-percent": "40",
    "x-codex-secondary-window-minutes": "10080",
    observed_at: "2026-11-10T12:00:00Z",
  });
  expect(w.map((x) => [x.name, x.used])).toEqual([
    ["5-hour", 0.125],
    ["Weekly", 0.4],
  ]);
  expect(w[0].resets?.toISOString()).toBe("2026-11-10T12:10:00.000Z");
  expect(w[1].resets).toBeUndefined();
});

test("reads OpenAI and Anthropic rate limits", () => {
  const w = windows({
    "x-ratelimit-limit-requests": "500",
    "x-ratelimit-remaining-requests": "400",
    "anthropic-ratelimit-tokens-limit": "100000",
    "anthropic-ratelimit-tokens-remaining": "25000",
    "anthropic-ratelimit-tokens-reset": "2026-11-10T12:01:00Z",
  });
  expect(w.map((x) => [x.name, x.used, x.detail])).toEqual([
    ["Requests per minute", 0.2, "400 of 500 left"],
    ["Tokens per minute", 0.75, "25k of 100k left"],
  ]);
  expect(windows(null)).toEqual([]);
  expect(windows({ observed_at: "2026-11-10T12:00:00Z" })).toEqual([]);
});

test("formats counts", () => {
  expect([fmt(512), fmt(34_000), fmt(1_250_000), fmt(3e9)]).toEqual(["512", "34k", "1.3M", "3B"]);
});
