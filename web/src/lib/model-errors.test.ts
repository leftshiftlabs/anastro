import { expect, test } from "vitest";
import { upcoming } from "./format";
import { modelErrorText, providerFailure, providerFailureText, runFailureText, usageLimit, usageLimitText } from "./model-errors";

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

// What Pi recorded when the provider's edge reset the connection (thread 01a1ec6d…).
const envoy =
  "anastro-01a1ec6d-dfc5-76fb-9e66-b3a57e1d084f API error (503): 503 upstream connect error or disconnect/reset before headers. reset reason: connection termination";

test("a provider's 5xx reads as the provider's, without Pi's prefix", () => {
  const text = modelErrorText(envoy);
  expect(text).toBe(
    "503 Service Unavailable: upstream connect error or disconnect/reset before headers. reset reason: connection termination",
  );
  const failure = {
    label: "503 Service Unavailable",
    detail: "upstream connect error or disconnect/reset before headers. reset reason: connection termination",
  };
  expect(providerFailure(envoy)).toEqual(failure);
  // The log keeps the readable text; it still reads as the provider's.
  expect(providerFailure(text)).toEqual(failure);
  expect(providerFailureText(failure)).toMatch(/^The model provider answered 503 Service Unavailable\. .*not in Anastro\.$/);
  expect(runFailureText("model_error", text)).toMatch(/^The model provider answered 503 Service Unavailable\..*upstream connect error/);
});

test("a provider's JSON error reads as its message", () => {
  const overloaded = `anastro-x API error (529): 529 ${JSON.stringify({ type: "error", error: { type: "overloaded_error", message: "Overloaded" } })}`;
  expect(modelErrorText(overloaded)).toBe("529 Overloaded");
  expect(providerFailure(overloaded)).toEqual({ label: "529 Overloaded", detail: "" });
});

test("the gateway's own refusals aren't the provider's", () => {
  const refused = `502 ${JSON.stringify({ title: "Bad Gateway", detail: "reaching the provider: connection refused" })}`;
  expect(modelErrorText(refused)).toBe("reaching the provider: connection refused");
  expect(providerFailure(refused)).toBeNull();
  expect(providerFailure(`anastro-x API error (502): ${refused}`)).toBeNull();
  expect(providerFailure("anastro-x API error (400): 400 bad request")).toBeNull();
  expect(providerFailure("Connection error.")).toBeNull();
  expect(modelErrorText("Connection error.")).toBe("Connection error.");
});

test("a run failure's banner gives the reason, not the provider's raw error", () => {
  const raw = "API Error: 400 messages.1.content.0.cache_control.ttl: a ttl='1h' cache_control block must not come after a ttl='5m' cache_control block.";
  expect(runFailureText("model_error", raw)).toBe("The model call failed.");
});
