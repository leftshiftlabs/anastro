import { chmod, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, beforeEach, expect, test } from "vitest";
import { Antigravity, agyEnvironment, fingerprint, loginResponse, turnError, versionAtLeast } from "./antigravity";

const fake = fileURLToPath(new URL("./testing/fake-agy.mjs", import.meta.url));
const CREDENTIAL = JSON.stringify({ token: { access_token: "at", token_type: "Bearer", refresh_token: "fake-refresh", expiry: "2099-01-01T00:00:00Z", expires_in: 3600 } });
const ACCOUNT = "00000000-0000-4000-8000-000000000001";
const tools = [{ name: "bash", description: "Run a command on the user's machine.", input_schema: { type: "object", properties: { command: { type: "string" } } } }];

let dir: string;
let agy: Antigravity;
let logFile: string;

async function executable(env: Record<string, string> = {}) {
  const exports = Object.entries({ FAKE_AGY_LOG: logFile, ...env }).map(([k, v]) => `export ${k}='${v}'`).join("\n");
  const path = join(dir, "agy");
  await writeFile(path, `#!/bin/sh\n${exports}\nexec '${process.execPath}' '${fake}' "$@"\n`);
  await chmod(path, 0o755);
  return path;
}

async function entries(): Promise<Record<string, any>[]> {
  return (await readFile(logFile, "utf8").catch(() => "")).split("\n").filter(Boolean).map((l) => JSON.parse(l));
}

async function ask(body: Record<string, unknown>, session?: string) {
  const res = await agy.messages({ model: "gemini-3.8-flash", stream: false, tools, system: "You are Pi.", ...body } as any, ACCOUNT, CREDENTIAL, session, new AbortController().signal);
  return { status: res.status, body: await res.json() as any };
}

beforeEach(async () => {
  dir = await mkdtemp(join(tmpdir(), "anastro-agy-test-"));
  logFile = join(dir, "log.jsonl");
  agy = new Antigravity({ executable: await executable(), root: join(dir, "root"), holdMs: 60_000 });
});

afterEach(async () => {
  await agy.stop();
  await rm(dir, { recursive: true, force: true });
});

test("a thread's tool call is held for Pi, answered by its next request, and the session carries on", async () => {
  const messages: any[] = [{ role: "user", content: [{ type: "text", text: "Please use the tool.", cache_control: { type: "ephemeral" } }] }];
  const first = await ask({ messages, reasoning_effort: "low" }, "thread-1");
  expect(first.body.stop_reason).toBe("tool_use");
  const use = first.body.content.find((b: any) => b.type === "tool_use");
  expect(use).toMatchObject({ name: "bash", input: { command: "ls" } });
  expect(first.body.content[0]).toMatchObject({ type: "thinking", thinking: "Thinking about it." });

  // Pi moves its cache breakpoints along; the conversation is the same.
  messages[0].content[0] = { type: "text", text: "Please use the tool." };
  messages.push({ role: "assistant", content: first.body.content });
  messages.push({ role: "user", content: [{ type: "tool_result", tool_use_id: use.id, content: [{ type: "text", text: "README.md" }], cache_control: { type: "ephemeral" } }] });
  const second = await ask({ messages, reasoning_effort: "low" }, "thread-1");
  expect(second.body.stop_reason).toBe("end_turn");
  expect(second.body.content).toEqual([{ type: "text", text: "The tool said: README.md" }]);
  expect(second.body.usage).toEqual({ input_tokens: 100, output_tokens: 20, cache_read_input_tokens: 50 });

  messages.push({ role: "assistant", content: second.body.content });
  messages.push({ role: "user", content: [{ type: "text", text: "And now?" }] });
  const third = await ask({ messages }, "thread-1");
  expect(third.body.content).toEqual([{ type: "text", text: "echo: And now?" }]);

  const log = await entries();
  expect(log.filter((e) => e.new)).toHaveLength(1);
  expect(log.filter((e) => e.prompt).map((e) => e.prompt)).toEqual(["Please use the tool.", "And now?"]);
  expect(log.find((e) => e.set === "thought_level")?.value).toBe("low");
  expect(log.find((e) => e.clientInfo)?.clientInfo).toEqual({ name: "anastro", title: "Anastro", version: "0.1.0" });
  expect(log.find((e) => e.clientInfo)?.clientCapabilities).toEqual({ fs: { readTextFile: true, writeTextFile: false }, terminal: false });
  const created = log.find((e) => e.new)!;
  expect(created.mcpServers[0]).toMatchObject({ type: "http", name: "anastro" });
  expect(created.mcpServers[0].url).toMatch(/^http:\/\/127\.0\.0\.1:\d+\/mcp\/[\w-]+$/);
  expect(created.append).toContain("You are Pi.");
  expect(created.append).toContain("only the tools of the `anastro` MCP server reach");
});

test("a conversation that no longer matches starts a fresh session with Pi's history", async () => {
  await ask({ messages: [{ role: "user", content: "first question" }] }, "thread-2");
  const edited = await ask({ messages: [
    { role: "user", content: "an edited first question" },
    { role: "assistant", content: [{ type: "text", text: "earlier answer" }] },
    { role: "user", content: "follow-up" },
  ] }, "thread-2");
  expect(edited.body.content[0].text).toBe("echo: follow-up");
  const log = await entries();
  expect(log.filter((e) => e.new)).toHaveLength(2);
  expect(log.filter((e) => e.close)).toHaveLength(1);
  const replayed = log.filter((e) => e.prompt).at(-1)!.prompt;
  expect(replayed).toContain("an edited first question");
  expect(replayed).toContain("earlier answer");
});

test("side requests without tools get a session of their own, leaving the thread's alone", async () => {
  await ask({ messages: [{ role: "user", content: "hello" }] }, "thread-3");
  const summary = await ask({ messages: [{ role: "user", content: "summarise" }], tools: [] }, "thread-3");
  expect(summary.body.content[0].text).toBe("echo: summarise");
  const next = await ask({ messages: [
    { role: "user", content: "hello" },
    { role: "assistant", content: [{ type: "text", text: "echo: hello" }] },
    { role: "user", content: "again" },
  ] }, "thread-3");
  expect(next.body.content[0].text).toBe("echo: again");
  const log = await entries();
  expect(log.filter((e) => e.new)).toHaveLength(2);
  expect(log.filter((e) => e.new)[1].mcpServers).toEqual([]);
  expect(log.filter((e) => e.prompt).at(-1)!.prompt).toBe("again");
});

test("a call held past the agent's deadline is deferred, and its result is the next prompt", async () => {
  await agy.stop();
  agy = new Antigravity({ executable: await executable(), root: join(dir, "root"), holdMs: 200 });
  const messages: any[] = [{ role: "user", content: "use the tool" }];
  const first = await ask({ messages }, "thread-4");
  const use = first.body.content.find((b: any) => b.type === "tool_use");
  await new Promise((r) => setTimeout(r, 600));
  messages.push({ role: "assistant", content: first.body.content });
  messages.push({ role: "user", content: [{ type: "tool_result", tool_use_id: use.id, content: "done after a long time" }] });
  const second = await ask({ messages }, "thread-4");
  expect(second.body.content[0].text).toMatch(/^echo: /);
  const log = await entries();
  expect(log.filter((e) => e.new)).toHaveLength(1);
  const prompt = log.filter((e) => e.prompt).at(-1)!.prompt;
  expect(prompt).toContain(`The \`bash\` call ${use.id} finished. Its result:`);
  expect(prompt).toContain("done after a long time");
  // The deferral turn's usage is reported with the next answer.
  expect(second.body.usage.input_tokens).toBe(200);
});

test("the agent's built-in tools are refused", async () => {
  const r = await ask({ messages: [{ role: "user", content: "use a builtin" }] }, "thread-5");
  expect(r.body.content[0].text).toContain("built-in tools, which Anastro refuses");
  expect((await entries()).find((e) => e.builtin)?.builtin).toBe("deny");
});

test("an unknown model fails the request without a stuck session", async () => {
  const r = await ask({ messages: [{ role: "user", content: "hi" }], model: "gpt-5" }, "thread-6");
  expect(r.status).toBe(502);
  expect(r.body.error.message).toContain("unknown model gpt-5");
});

test("models come from the agent's own lists, with the thinking levels each offers", async () => {
  const listed = await agy.models(ACCOUNT, CREDENTIAL);
  expect(listed).toEqual({
    plan: "Google AI Pro",
    models: [
      { id: "gemini-3.8-flash", name: "Gemini 3.8 Flash", efforts: ["low", "high"] },
      { id: "claude-sonnet-5-5", name: "Claude Sonnet 5.5", efforts: ["medium"] },
    ],
  });
  const log = await entries();
  expect(log.filter((e) => e.close)).toHaveLength(1);
});

test("an old runtime and a lost sign-in are refused", async () => {
  await agy.stop();
  agy = new Antigravity({ executable: await executable({ FAKE_AGY_VERSION: "1.4.9" }), root: join(dir, "old") });
  await expect(agy.models(ACCOUNT, CREDENTIAL)).rejects.toThrow("needs Antigravity 1.5.1 or newer");
  await agy.stop();
  agy = new Antigravity({ executable: await executable(), root: join(dir, "root2") });
  await expect(agy.models(ACCOUNT, "{}")).rejects.toMatchObject({ type: "authentication_error" });
});

test("signs in through agy --login and returns its sign-in file", async () => {
  const bad = await agy.login();
  expect(bad.url).toMatch(/^https:\/\/accounts\.google\.com\/o\/oauth2\/auth\?/);
  await expect(agy.loginCode(bad.id, "wrong-code")).rejects.toThrow("Malformed auth code");
  await expect(agy.loginCode(bad.id, "good-code")).rejects.toThrow("no such Antigravity sign-in");

  const good = await agy.login();
  await expect(agy.loginCode(good.id, "not a code!")).rejects.toThrow("paste the code");
  const again = await agy.login();
  const done = await agy.loginCode(again.id, "https://antigravity.google/oauth-callback?state=st&code=good-code");
  expect(JSON.parse(done.credential).token.refresh_token).toBe("fake-refresh");
  expect(done).toMatchObject({ plan: "Google AI Pro", email: "me@example.com" });
  await agy.cancelLogin(good.id);
});

test("helpers", () => {
  expect(versionAtLeast("1.5.15", [1, 5, 1])).toBe(true);
  expect(versionAtLeast("1.5.0", [1, 5, 1])).toBe(false);
  expect(versionAtLeast(undefined, [1, 5, 1])).toBe(false);
  expect(loginResponse(" 4/0Abc_d-e ")).toBe("4/0Abc_d-e");
  expect(loginResponse("https://evil.example/oauth-callback?code=x")).toBeUndefined();
  expect(loginResponse("rm -rf /")).toBeUndefined();
  expect(fingerprint({ role: "user", content: [{ type: "text", text: "a", cache_control: { type: "ephemeral" } }] }))
    .toBe(fingerprint({ role: "user", content: "a" }));
  expect(fingerprint({ role: "assistant", content: [{ type: "text", text: "x" }, { type: "tool_use", id: "t1", name: "n", input: {} }] })).toBe("a:t1");
  expect(turnError("end_turn", undefined)).toBeUndefined();
  expect(turnError("refusal", undefined)?.type).toBe("rate_limit_error");
  const quota = turnError("end_turn", "RESOURCE_EXHAUSTED (code 429): You have exhausted your capacity. quotaResetDelay:1h30m0s ]");
  expect(quota).toMatchObject({ type: "rate_limit_error", resetsIn: 5400 });
  expect(turnError("end_turn", "Error 500, Message: backend broke, Status: INTERNAL")).toMatchObject({ type: "api_error", message: "backend broke" });
  const env = agyEnvironment("/h", "/t", { PATH: "/bin", ANASTRO_DATABASE_URL: "postgres://secret", GEMINI_API_KEY: "k" });
  expect(env).toMatchObject({ HOME: "/h", GEMINI_HOME: "/h", TMPDIR: "/t", PATH: "/bin", AGY_ACP_FORCE_FILE_STORAGE: "1", AGY_CLI_DISABLE_AUTO_UPDATE: "1" });
  expect(env.ANASTRO_DATABASE_URL).toBeUndefined();
  expect(env.GEMINI_API_KEY).toBeUndefined();
});
