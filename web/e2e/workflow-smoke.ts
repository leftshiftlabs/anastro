// Run after building anastrod, anastroctl, agents and web:
// DATABASE_URL=... node web/e2e/workflow-smoke.ts
// Optional live model: E2E_LIVE_PROXY and E2E_LIVE_CREDENTIAL_FILE point at
// `anastroctl inference proxy`; E2E_LIVE_MODEL names an available model.
// Only the short synthetic task goes upstream.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { readFileSync } from "node:fs";
import { createServer, get } from "node:http";
import type { AddressInfo } from "node:net";
import stack, { anastroctl, sql } from "./stack.ts";

if (process.env.E2E_LIVE_PROXY && !process.env.E2E_LIVE_MODEL) {
  throw new Error("E2E_LIVE_MODEL must name a model available to the inference proxy");
}
const model = process.env.E2E_LIVE_MODEL ?? "workflow-test-model";
const requests: string[] = [];
const modes: string[] = [];
let providerError: unknown;
const provider = createServer(async (req, res) => {
  try {
    if (req.url === "/models") {
      res.setHeader("content-type", "application/json");
      res.end(JSON.stringify({ data: [{ id: model }] }));
      return;
    }
    assert.equal(req.url, "/chat/completions");
    let raw = "";
    for await (const chunk of req) raw += chunk;
    const input = JSON.parse(raw);
    const last = input.messages.filter((m: { role: string }) => m.role === "user").at(-1);
    const prompt = typeof last.content === "string" ? last.content : JSON.stringify(last.content);
    requests.push(prompt);
    modes.push(sql("select plan_mode::text || ':' || access from pi.threads order by updated_at desc limit 1"));
    let answer = "WORKFLOW_OK";
    if (process.env.E2E_LIVE_PROXY) {
      // The personal Codex account takes Responses. This test adapter passes
      // only the synthetic stage prompt, without local tools or credentials.
      const upstream = await fetch(`${process.env.E2E_LIVE_PROXY}/responses`, {
        method: "POST",
        headers: { "content-type": "application/json", origin: new URL(process.env.E2E_LIVE_PROXY).origin, "sec-fetch-site": "same-origin", "sec-fetch-mode": "cors", "sec-fetch-dest": "empty", authorization: `Bearer ${readFileSync(process.env.E2E_LIVE_CREDENTIAL_FILE!, "utf8").trim()}` },
        body: JSON.stringify({ model, input: [{ role: "user", content: prompt }], stream: false }),
      });
      const result = await upstream.json();
      assert.equal(upstream.status, 200, JSON.stringify(result));
      answer = result.output?.flatMap((item: { content?: { text?: string }[] }) => item.content ?? []).map((part: { text?: string }) => part.text ?? "").join("") ?? "";
      assert.match(answer, /WORKFLOW_OK/);
    }
    res.setHeader("content-type", "text/event-stream");
    const chunk = (delta: object, finish: string | null) => `data: ${JSON.stringify({ id: "workflow-smoke", object: "chat.completion.chunk", model, choices: [{ index: 0, delta, finish_reason: finish }] })}\n\n`;
    res.end(chunk({ role: "assistant", content: answer }, null) + chunk({}, "stop") + "data: [DONE]\n\n");
  } catch (error) {
    providerError = error;
    res.writeHead(500, { "content-type": "application/json" });
    res.end(JSON.stringify({ error: String(error) }));
  }
});
await new Promise<void>((resolve) => provider.listen(0, "127.0.0.1", resolve));
const stop = await stack();
let proxy: ReturnType<typeof spawn> | undefined;
try {
  proxy = spawn(anastroctl, ["--anastroconfig", process.env.E2E_CLIENT_FILE!, "ui", "--no-open"], { stdio: ["ignore", "pipe", "pipe"] });
  const link = await new Promise<string>((resolve, reject) => {
    let out = "";
    proxy!.stdout!.on("data", (chunk) => {
      out += chunk;
      const match = /sign in \(once\) with (\S+)/.exec(out);
      if (match) resolve(match[1]);
    });
    proxy!.once("exit", (code) => reject(new Error(`UI proxy exited: ${code}`)));
  });
  const url = new URL(link);
  const authorization = url.username ? `Basic ${Buffer.from(`${decodeURIComponent(url.username)}:${decodeURIComponent(url.password)}`).toString("base64")}` : undefined;
  url.username = "";
  url.password = "";
  const cookie = await new Promise<string>((resolve, reject) => {
    get(url, { headers: { ...(authorization ? { authorization } : {}), "sec-fetch-site": "none", "sec-fetch-mode": "navigate", "sec-fetch-dest": "document" } }, (response) => {
      response.resume();
      assert.equal(response.statusCode, 303);
      resolve((response.headers["set-cookie"] ?? []).map((c) => c.split(";")[0]).join("; "));
    }).on("error", reject);
  });
  const api = async (method: string, path: string, body?: unknown, status?: number) => {
    const response = await fetch(new URL(path, url), { method, headers: { "content-type": "application/json", origin: url.origin, "sec-fetch-site": "same-origin", "sec-fetch-mode": "cors", "sec-fetch-dest": "empty", ...(authorization ? { authorization } : {}), ...(cookie ? { cookie } : {}) }, body: body === undefined ? undefined : JSON.stringify(body) });
    const raw = await response.text();
    let value: any;
    try { value = JSON.parse(raw); } catch { throw new Error(`${method} ${path}: ${response.status} ${raw}`); }
    assert.ok(status ? response.status === status : response.ok, `${method} ${path}: ${response.status} ${JSON.stringify(value)}`);
    return value;
  };
  const until = async (what: string, check: () => Promise<boolean>) => {
    const end = Date.now() + 90_000;
    while (Date.now() < end) {
      if (providerError) throw providerError;
      if (await check()) return;
      await new Promise((resolve) => setTimeout(resolve, 250));
    }
    throw new Error(`Timed out: ${what}`);
  };
  const org = await api("POST", "/v1/orgs", { name: "workflow-smoke" });
  const project = await api("POST", "/v1/projects", { org: org.id, name: "workflow-smoke" });
  execFileSync(anastroctl, ["--anastroconfig", process.env.E2E_CLIENT_FILE!, "project", "boards", "-p", project.id, "on"]);
  await api("POST", "/v1/inference/accounts", { org: org.id, kind: "openai-api-key", api_key: "local-test-provider", base_url: `http://127.0.0.1:${(provider.address() as AddressInfo).port}` });
  const base = `/v1/projects/${project.id}/boards`;
  const board = await api("POST", base, { name: "Workflow" });
  const path = `${base}/${board.board.id}`;
  const columns = (await api("GET", path)).board.columns;
  const [backlog, plan, review, done] = columns;
  const step = (name: string) => ({ prompt: `Stage ${name}. Reply with exactly WORKFLOW_OK. Do not call tools.`, model });
  await api("PATCH", `${path}/columns/${plan.id}`, { step: step("PLAN"), events: { on_enter: [{ type: "enable_plan_mode" }, { type: "auto_start_agent" }], on_exit: [{ type: "disable_plan_mode" }], on_turn_complete: [{ type: "move_to_next" }] } });
  await api("PATCH", `${path}/columns/${review.id}`, { step: step("unused"), gate: { required: 1 }, events: { on_enter: [{ type: "reset_agent_context" }, { type: "set_session_mode", mode: "full" }, { type: "queue_run", prompt: step("REVIEW").prompt }], on_turn_start: [{ type: "move_to_previous" }], on_turn_complete: [{ type: "move_to_next" }] } });
  await api("PATCH", `${path}/columns/${done.id}`, { step: step("DONE"), events: { on_enter: [{ type: "queue_run" }] } });
  const { card: draft } = await api("POST", `${path}/cards`, { title: "Check workflow transitions", column: backlog.id });
  await api("PATCH", `${path}/cards/${draft.id}`, { column: plan.id });
  let card: any;
  await until("review gate after two agent turns", async () => {
    card = (await api("GET", path)).cards.find((c: { id: string }) => c.id === draft.id);
    return card.column === review.id && card.review?.state === "pending";
  });
  const thread = card.thread.id;
  assert.equal(sql(`select plan_mode::text || ':' || access from pi.threads where thread_id='${thread}'`), "false:full");
  assert.match(requests[0]!, /Stage PLAN/);
  assert.match(requests[1]!, /Stage REVIEW/);
  assert.equal(requests.length, 2);
  assert.equal(modes[0], "true:supervised");
  assert.equal(modes[1], "false:full");
  await api("POST", `/v1/threads/${thread}/messages`, { message: "The gate must hold this message.", request_id: "blocked-message" }, 409);
  await stop.restartAgents();
  assert.equal(sql(`select plan_mode::text || ':' || access from pi.threads where thread_id='${thread}'`), "false:full");
  // The creator cannot approve their own card; an owner can explicitly force it.
  await api("POST", `${path}/cards/${draft.id}/review`, { decision: "approve" }, 403);
  await api("PATCH", `${path}/cards/${draft.id}`, { column: done.id, force: true });
  await until("done turn after restart", async () => {
    card = (await api("GET", path)).cards.find((c: { id: string }) => c.id === draft.id);
    return card.column === done.id && requests.length === 3 && card.thread.status === "idle";
  });
  assert.match(requests[2]!, /Stage DONE/);
  const entries = (await api("GET", `/v1/threads/${thread}/entries`)).entries;
  assert.equal(entries.filter((e: { entry: { kind: string } }) => e.entry.kind === "pi.reset").length, 1);
  assert.equal(sql(`select workflow::text from boards.cards where id='${draft.id}'`), "{}");
  console.log(`Workflow smoke passed: ${requests.length} ${process.env.E2E_LIVE_PROXY ? "live" : "fixture"} model turns, gate enforcement, queued prompts, context reset, permission changes and sidecar restart.`);
} finally {
  proxy?.kill("SIGTERM");
  await stop();
  await new Promise<void>((resolve) => provider.close(() => resolve()));
}
