import { expect, test } from "vitest";
import { sameOriginPath } from "./same-origin-path";

test("normalizes same-origin paths and preserves query and fragment", () => {
  expect(sameOriginPath("/settings?tab=security#tokens")).toBe("/settings?tab=security#tokens");
  expect(sameOriginPath("/a/../settings?tab=1")).toBe("/settings?tab=1");
});

test("falls back for authority, scheme, separator, whitespace, and control tricks", () => {
  for (const target of [
    "//attacker.example",
    "/\\attacker.example",
    "/%2fattacker.example",
    "/%5Cattacker.example",
    "/%252fattacker.example",
    "/%255cattacker.example",
    "/a/..//attacker.example",
    "/%2e%2e//attacker.example",
    "HtTpS://attacker.example",
    "//user:password@attacker.example",
    " /settings",
    "/\tsettings",
    "/%0dsettings",
  ]) {
    expect(sameOriginPath(target, "/safe"), target).toBe("/safe");
  }
});
