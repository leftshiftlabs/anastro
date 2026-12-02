import { access } from "node:fs/promises";
import { expect, test } from "vitest";
import type { SDKMessage } from "@anthropic-ai/claude-agent-sdk/core";
import { claudeEnvironment, claudeMessages, claudePrompt, type QueryRunner } from "./claude";

const token = "sk-ant-oat01-test-subscription-token-0000000000";
const body = { model: "claude-haiku-4-5", stream: true, messages: [{ role: "user" as const, content: "hello" }] };
const event = (event: object) => ({ type: "stream_event", event });
const start = event({ type: "message_start", message: { id: "msg_1", type: "message", role: "assistant", model: body.model, content: [], usage: { input_tokens: 12, output_tokens: 0 } } });
const finish = (stop_reason = "end_turn") => [
  event({ type: "message_delta", delta: { stop_reason }, usage: { output_tokens: 3 } }),
  event({ type: "message_stop" }),
  { type: "result", subtype: stop_reason === "tool_use" ? "error_max_turns" : "success", errors: [] },
];
function runner(messages: object[], inspect?: (args: Parameters<QueryRunner>[0]) => void): QueryRunner {
  return async function* (args) {
    inspect?.(args);
    for (const message of messages) yield message as SDKMessage;
  };
}

test("streams native proposals without executing tools and removes the isolated config", async () => {
  let directory = "";
  const response = await claudeMessages({ ...body, tools: [{ name: "machine_run", input_schema: { type: "object", properties: { command: { type: "string" } } } }] }, token, new AbortController().signal, runner([
    start,
    event({ type: "content_block_start", index: 0, content_block: { type: "tool_use", id: "call_1", name: "mcp__anastro__machine_run", input: {} } }),
    event({ type: "content_block_delta", index: 0, delta: { type: "input_json_delta", partial_json: '{"command":"pwd"}' } }),
    event({ type: "content_block_stop", index: 0 }),
    ...finish("tool_use"),
  ], ({ options }) => {
    directory = options.cwd!;
    expect(options.maxTurns).toBe(1);
    expect(options.tools).toEqual([]);
    expect(options.settingSources).toEqual([]);
    expect(options.strictMcpConfig).toBe(true);
    expect(options.allowedTools).toEqual(["mcp__anastro__machine_run"]);
    expect(options.env?.CLAUDE_CODE_OAUTH_TOKEN).toBe(token);
  }));
  const text = await response.text();
  expect(text).toContain('"name":"machine_run"');
  expect(text).toContain('"stop_reason":"tool_use"');
  expect(text).toContain("event: message_stop");
  expect(text).not.toContain("event: error");
  expect(text).not.toContain("mcp__anastro__");
  await expect(access(directory)).rejects.toThrow();
});

test("assembles non-stream text and tool arguments with usage", async () => {
  const response = await claudeMessages({ ...body, stream: false }, token, new AbortController().signal, runner([
    start,
    event({ type: "content_block_start", index: 0, content_block: { type: "text", text: "" } }),
    event({ type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "hello" } }),
    event({ type: "content_block_stop", index: 0 }),
    ...finish(),
  ]));
  expect(await response.json()).toMatchObject({ content: [{ type: "text", text: "hello" }], stop_reason: "end_turn", usage: { input_tokens: 12, output_tokens: 3 } });
});

test("an SDK error after partial output cannot complete successfully or leak credentials", async () => {
  for (const messages of [
    [start, ...finish().slice(0, -1), { type: "result", subtype: "error_during_execution", errors: [`invalid ${token}`] }],
    [start],
    [start, event({ type: "content_block_start", index: 0, content_block: { type: "tool_use", name: "Bash" } })],
  ]) {
    const response = await claudeMessages(body, token, new AbortController().signal, runner(messages));
    const text = await response.text();
    expect(text).toContain("event: error");
    expect(text).not.toContain("event: message_stop");
    expect(text).not.toContain(token);
  }
});

test("accepts the native SDK's max-turn exit only after a complete tool proposal", async () => {
  const run: QueryRunner = async function* () {
    for (const message of [start,
      event({ type: "content_block_start", index: 0, content_block: { type: "tool_use", name: "mcp__anastro__machine_run", id: "c1", input: {} } }),
      ...finish("tool_use"),
    ]) yield message as SDKMessage;
    throw new Error("Claude Code returned an error result: Reached maximum number of turns (1)");
  };
  const response = await claudeMessages({ ...body, tools: [{ name: "machine_run", input_schema: { type: "object" } }] }, token, new AbortController().signal, run);
  const text = await response.text();
  expect(text).toContain("event: message_stop");
  expect(text).not.toContain("event: error");
});

test("reports subscription limits and invalid credentials as gateway errors", async () => {
  for (const [message, type] of [
    [{ type: "rate_limit_event", rate_limit_info: { status: "rejected", resetsAt: Math.ceil(Date.now() / 1000) + 600 } }, "rate_limit_error"],
    [{ type: "assistant", error: "authentication_failed", message: { content: [{ type: "text", text: "Please replace your token" }] } }, "authentication_error"],
  ] as const) {
    const response = await claudeMessages(body, token, new AbortController().signal, runner([message]));
    const text = await response.text();
    expect(text).toContain(`"type":"${type}"`);
    expect(text).not.toContain("event: message_stop");
    if (type === "rate_limit_error") expect(text).toContain('"resets_in_seconds":');
  }
});

test("reports rate-limit windows to the gateway in comments callers ignore", async () => {
  const resetsAt = Math.ceil(Date.now() / 1000) + 600;
  const info = { status: "allowed_warning", rateLimitType: "seven_day", utilization: 0.9, resetsAt, overageStatus: "rejected" };
  const response = await claudeMessages({ ...body, stream: true }, token, new AbortController().signal, runner([{ type: "rate_limit_event", rate_limit_info: info }, start, ...finish()]));
  const text = await response.text();
  expect(text).toContain(`: anastro-rate-limit {"status":"allowed_warning","rateLimitType":"seven_day","utilization":0.9,"resetsAt":${resetsAt}}\n\n`);
  expect(text).not.toContain("overageStatus");
  expect(text).toContain("event: message_stop");
  const assembled = await claudeMessages({ ...body, stream: false }, token, new AbortController().signal, runner([{ type: "rate_limit_event", rate_limit_info: info }, start, ...finish()]));
  expect(assembled.status).toBe(200);
});

test("aborting a caller interrupts its native query and cleans up", async () => {
  const abort = new AbortController();
  let directory = "";
  let stopped!: () => void;
  const done = new Promise<void>((resolve) => { stopped = resolve; });
  const run: QueryRunner = async function* ({ options }) {
    directory = options.cwd!;
    await new Promise<void>((resolve) => options.abortController!.signal.addEventListener("abort", () => resolve(), { once: true }));
    stopped();
  };
  const response = await claudeMessages(body, token, abort.signal, run);
  await response.body!.cancel();
  await done;
  // A non-aborted reader can no longer observe a success on a cancelled query.
  expect(directory).toContain("anastro-claude-");
});

test("only the supplied subscription is available to a native process", () => {
  const env = claudeEnvironment(token, "/tmp/isolated");
  expect(env).toMatchObject({ HOME: "/tmp/isolated", CLAUDE_CONFIG_DIR: "/tmp/isolated", CLAUDE_CODE_OAUTH_TOKEN: token });
  for (const name of ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL", "CLAUDECODE", "CLAUDE_CODE_MESSAGING_TOKEN", "ANASTRO_DATABASE_URL", "ANASTRO_AGENTS_TOKEN"])
    expect(env[name]).toBeUndefined();
});

test("portable history keeps completed tool results and new images without private reasoning", () => {
  const prompt = claudePrompt({ ...body, messages: [
    { role: "user", content: "inspect the project" },
    { role: "assistant", content: [{ type: "thinking", thinking: "private", signature: "secret" }, { type: "tool_use", id: "call_1", name: "machine_run", input: { command: "pwd" } }] },
    { role: "user", content: [{ type: "tool_result", tool_use_id: "call_1", content: "/workspace" }, { type: "image", source: { type: "base64", media_type: "image/png", data: "aGVsbG8=" } }] },
  ] });
  expect(JSON.stringify(prompt)).toContain("/workspace");
  expect(JSON.stringify(prompt)).toContain("call_1");
  expect(JSON.stringify(prompt)).not.toMatch(/private|secret/);
  expect(prompt).toContainEqual({ type: "image", source: { type: "base64", media_type: "image/png", data: "aGVsbG8=" } });
});

test("leaves cache breakpoints to Claude Code", () => {
  const ephemeral = { type: "ephemeral" };
  const prompt = claudePrompt({ ...body, messages: [
    { role: "user", content: [{ type: "text", text: "Context handoff: earlier work", cache_control: ephemeral }] },
    { role: "assistant", content: "ok" },
    { role: "user", content: [
      { type: "text", text: "finish it", cache_control: ephemeral },
      { type: "image", source: { type: "base64", media_type: "image/png", data: "aGVsbG8=" }, cache_control: ephemeral },
      { type: "tool_result", tool_use_id: "call_1", cache_control: ephemeral, content: [{ type: "text", text: "done", cache_control: ephemeral }] },
      { type: "tool_result", tool_use_id: "call_2", cache_control: ephemeral, content: "plain" },
    ] },
  ] });
  expect(JSON.stringify(prompt)).not.toContain("cache_control");
  expect(JSON.stringify(prompt)).toContain("finish it");
});
