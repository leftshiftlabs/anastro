import assert from "node:assert/strict";
import { test } from "node:test";
import { handle } from "./index.ts";

function upstream(status: number, body = "", headers: Record<string, string> = {}) {
  const calls: string[] = [];
  const fetch = async (input: string) => {
    calls.push(input);
    return new Response(status === 200 ? body : null, { status, headers });
  };
  return { calls, fetch };
}

const get = (path: string, method = "GET") => new Request(`https://releases.anastro.dev${path}`, { method });

test("serves an architecture's manifest from its release asset", async () => {
  const github = upstream(200, "sums\n", { "content-length": "5", "content-encoding": "gzip" });
  const response = await handle(get("/v0.2.0/x86_64/manifest.json"), github.fetch);
  assert.equal(response.status, 200);
  assert.equal(await response.text(), "sums\n");
  assert.equal(response.headers.get("content-length"), "5");
  assert.equal(response.headers.get("content-encoding"), null);
  assert.deepEqual(github.calls, [
    "https://github.com/leftshiftlabs/anastro/releases/download/v0.2.0/x86_64-manifest.json",
  ]);
});

test("refuses anything but a manifest without asking GitHub", async () => {
  for (const path of [
    "/v0.2.0/x86_64",
    "/v0.2.0/riscv64/manifest.json",
    "/latest/x86_64/manifest.json",
    "/v0.2/x86_64/manifest.json",
    "/v0.02.0/x86_64/manifest.json",
    "/v0.2.0/x86_64/../manifest.json",
    "/v0.2.0/x86_64/.hidden",
    "/v0.2.0/x86_64/a/b",
    "/v0.2.0/x86_64/SHA256SUMS",
    "/v0.2.0/x86_64/anastro_0.2.0.efi",
    "/v0.2.0/x86_64/manifest.json.bak",
  ]) {
    const github = upstream(200);
    const response = await handle(get(path), github.fetch);
    assert.equal(response.status, 404, path);
    assert.deepEqual(github.calls, [], path);
  }
});

test("reports missing assets as missing and other failures as a bad gateway", async () => {
  assert.equal((await handle(get("/v0.2.0/aarch64/manifest.json.sig"), upstream(404).fetch)).status, 404);
  assert.equal((await handle(get("/v0.2.0/aarch64/manifest.json"), upstream(503).fetch)).status, 502);
});

test("answers only reads", async () => {
  const response = await handle(get("/v0.2.0/x86_64/manifest.json", "POST"), upstream(200).fetch);
  assert.equal(response.status, 405);
  const head = await handle(get("/v0.2.0/x86_64/manifest.json", "HEAD"), upstream(200, "x").fetch);
  assert.equal(head.status, 200);
  assert.equal(await head.text(), "");
});
