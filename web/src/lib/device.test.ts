import { expect, test } from "vitest";
import { deviceModel, deviceOs, deviceSummary } from "./device";

test("Apple model identifiers read as their family", () => {
  expect(deviceModel("iPhone17,1")).toBe("iPhone");
  expect(deviceModel("iPad14,3")).toBe("iPad");
  expect(deviceModel("MacBookPro18,3")).toBe("MacBook Pro");
  expect(deviceModel("Mac16,8")).toBe("Mac");
  expect(deviceModel("Macmini9,1")).toBe("Mac mini");
  expect(deviceModel("ThinkPad X1 Carbon Gen 11")).toBe("ThinkPad X1 Carbon Gen 11");
  expect(deviceModel(null)).toBeUndefined();
});

test("an OS reads with its version, or a distribution's own name", () => {
  expect(deviceOs({ os: "ios", os_version: "26.1" })).toBe("iOS 26.1");
  expect(deviceOs({ os: "macos", os_version: null })).toBe("macOS");
  expect(deviceOs({ os: "linux", os_version: "NixOS 25.05 (Warbler)" })).toBe("NixOS 25.05 (Warbler)");
  expect(deviceOs({ os: null, os_version: null })).toBeUndefined();
});

test("a device's summary leaves out what it didn't say", () => {
  const none = { kind: null, hostname: null, os: null, os_version: null, model: null, arch: null, client: null };
  expect(deviceSummary({ ...none, model: "iPhone17,1", os: "ios", os_version: "26.1", hostname: "pocket" })).toBe(
    "iPhone · iOS 26.1 · pocket",
  );
  expect(deviceSummary({ ...none, hostname: "build-box" })).toBe("build-box");
  expect(deviceSummary(none)).toBe("");
  expect(deviceSummary(undefined)).toBe("");
});
