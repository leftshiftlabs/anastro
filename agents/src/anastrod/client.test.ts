import { describe, expect, it } from "vitest";
import { anastrod } from "./client";

describe("anastrod client", () => {
  it("gives fetch the caller's own signal, with and without a token", async () => {
    for (const token of [undefined, async () => "t"]) {
      const seen: (AbortSignal | null | undefined)[] = [];
      const fetch = (async (request: Request, init?: RequestInit) => {
        seen.push(init?.signal);
        expect(request.signal.aborted).toBe(false);
        return new Response("[]", { headers: { "content-type": "application/json" } });
      }) as unknown as typeof globalThis.fetch;
      const cluster = anastrod({ baseUrl: "http://apid", fetch, token });
      const caller = new AbortController();
      await cluster.GET("/v1/machines", { signal: caller.signal });
      expect(seen).toEqual([caller.signal]);
      expect(seen[0]).toBe(caller.signal);
    }
  });
});
