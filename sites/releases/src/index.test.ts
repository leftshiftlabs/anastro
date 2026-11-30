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

test("serves an architecture's file from its release asset", async () => {
  const github = upstream(200, "sums\n", { "content-length": "5", "content-encoding": "gzip" });
  const response = await handle(get("/v0.2.0/x86_64/SHA256SUMS"), github.fetch);
  assert.equal(response.status, 200);
  assert.equal(await response.text(), "sums\n");
  assert.equal(response.headers.get("content-length"), "5");
  assert.equal(response.headers.get("content-encoding"), null);
  assert.deepEqual(github.calls, [
    "https://github.com/leftshiftlabs/anastro/releases/download/v0.2.0/x86_64-SHA256SUMS",
  ]);
});

test("refuses paths outside a release directory without asking GitHub", async () => {
  for (const path of [
    "/v0.2.0/x86_64",
    "/v0.2.0/riscv64/SHA256SUMS",
    "/latest/x86_64/SHA256SUMS",
    "/v0.2/x86_64/SHA256SUMS",
    "/v0.02.0/x86_64/SHA256SUMS",
    "/v0.2.0/x86_64/../SHA256SUMS",
    "/v0.2.0/x86_64/.hidden",
    "/v0.2.0/x86_64/a/b",
  ]) {
    const github = upstream(200);
    const response = await handle(get(path), github.fetch);
    assert.equal(response.status, 404, path);
    assert.deepEqual(github.calls, [], path);
  }
});

test("reports missing assets as missing and other failures as a bad gateway", async () => {
  assert.equal((await handle(get("/v0.2.0/aarch64/SHA256SUMS.sig"), upstream(404).fetch)).status, 404);
  assert.equal((await handle(get("/v0.2.0/aarch64/SHA256SUMS"), upstream(503).fetch)).status, 502);
});

test("answers only reads", async () => {
  const response = await handle(get("/v0.2.0/x86_64/SHA256SUMS", "POST"), upstream(200).fetch);
  assert.equal(response.status, 405);
  const head = await handle(get("/v0.2.0/x86_64/SHA256SUMS", "HEAD"), upstream(200, "x").fetch);
  assert.equal(head.status, 200);
  assert.equal(await head.text(), "");
});
