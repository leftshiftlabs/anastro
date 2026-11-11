import { describe, expect, it } from "vitest";
import { pullRef } from "./pulls";

describe("pullRef", () => {
  it("reads URLs and owner/name#n", () => {
    expect(pullRef("https://github.com/acme/api/pull/12")).toEqual({ owner: "acme", name: "api", number: 12 });
    expect(pullRef("github.com/acme/api/pull/12/files")).toEqual({ owner: "acme", name: "api", number: 12 });
    expect(pullRef("acme/api#7")).toEqual({ owner: "acme", name: "api", number: 7 });
    expect(pullRef("#7")).toBeUndefined();
    expect(pullRef("acme/api")).toBeUndefined();
  });
});
