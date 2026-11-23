// A stand-in for `agy acp`, speaking the ACP and MCP shapes Antigravity 1.5 does. Each line it
// receives and the MCP servers it was given go to $FAKE_AGY_LOG, one JSON object per line.
import { appendFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";

const home = process.env.GEMINI_HOME;
const token = join(home, "antigravity-acp", "antigravity-oauth-token");
const log = (entry) => process.env.FAKE_AGY_LOG && appendFileSync(process.env.FAKE_AGY_LOG, `${JSON.stringify(entry)}\n`);
const lines = createInterface({ input: process.stdin });

if (process.argv.includes("--login")) {
  process.stdout.write("Open this link in a browser to log in with Google:\n\n  https://accounts.google.com/o/oauth2/auth?access_type=offline&client_id=c&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&response_type=code&state=st\n\nThen paste the authorization code, or the full URL of the page you land on, and press Enter:\n");
  lines.once("line", (code) => {
    if (code.trim() !== "good-code" && !code.includes("code=good-code")) {
      process.stderr.write('couldn\'t log in: token exchange failed: oauth2: "invalid_grant" "Malformed auth code."\n');
      process.exit(1);
    }
    mkdirSync(join(home, "antigravity-acp"), { recursive: true });
    writeFileSync(token, JSON.stringify({ token: { access_token: "at", token_type: "Bearer", refresh_token: "fake-refresh", expiry: "2099-01-01T00:00:00Z", expires_in: 3600 }, auth_method: "personal", id_token_email: "me@example.com" }));
    process.exit(0);
  });
} else {
  const send = (m) => process.stdout.write(`${JSON.stringify({ jsonrpc: "2.0", ...m })}\n`);
  let next = 1000;
  const waiting = new Map();
  const ask = (method, params) => new Promise((resolve) => { const id = ++next; waiting.set(id, resolve); send({ id, method, params }); });
  const update = (sessionId, u) => send({ method: "session/update", params: { sessionId, update: u } });
  const sessions = new Map();
  const options = (model) => [
    { id: "model", category: "model", type: "select", currentValue: model, options: [{ value: "gemini-3.8-flash", name: "Gemini 3.8 Flash" }, { value: "claude-sonnet-5-5", name: "Claude Sonnet 5.5" }] },
    { id: "thought_level", category: "thought_level", type: "select", currentValue: "high", options: model === "claude-sonnet-5-5" ? [{ value: "medium" }] : [{ value: "low" }, { value: "high" }] },
  ];
  const usage = { inputTokens: 100, outputTokens: 20, cachedReadTokens: 50, thoughtTokens: 5, totalTokens: 170 };

  async function prompt(s, params) {
    const text = params.prompt.filter((b) => b.type === "text").map((b) => b.text).join("\n");
    log({ prompt: text, session: s.id, images: params.prompt.filter((b) => b.type === "image").length });
    if (text.includes("use the tool")) {
      update(s.id, { sessionUpdate: "agent_thought_chunk", content: { type: "text", text: "Thinking about it." } });
      const call = { sessionUpdate: "tool_call", toolCallId: "call_1", name: `mcp_anastro_${s.tools[0].name}`, status: "pending", kind: "other", title: `Run mcp_anastro_${s.tools[0].name}`, rawInput: { command: "ls" } };
      update(s.id, call);
      const answer = await ask("session/request_permission", { sessionId: s.id, toolCall: call, options: [{ optionId: "allow", name: "Allow", kind: "allow_once" }, { optionId: "deny", name: "Deny", kind: "reject_once" }] });
      if (answer.outcome?.optionId !== "allow") return { stopReason: "end_turn", usage };
      const result = await s.mcp.callTool({ name: s.tools[0].name, arguments: { command: "ls" } }, undefined, { timeout: 600_000 });
      const said = result.content.map((c) => c.type === "text" ? c.text : `[${c.type}]`).join(" ");
      if (said.includes("still running")) {
        update(s.id, { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Waiting for the result." } });
        return { stopReason: "end_turn", usage };
      }
      update(s.id, { sessionUpdate: "agent_message_chunk", content: { type: "text", text: `The tool said: ${said}` } });
      return { stopReason: "end_turn", usage };
    }
    if (text.includes("use a builtin")) {
      const call = { sessionUpdate: "tool_call", toolCallId: "call_2", name: "run_command", kind: "execute", title: "run_command", rawInput: { CommandLine: "cat /etc/passwd" } };
      const answer = await ask("session/request_permission", { sessionId: s.id, toolCall: call, options: [{ optionId: "allow", kind: "allow_once" }, { optionId: "deny", kind: "reject_once" }] });
      log({ builtin: answer.outcome?.optionId });
      return { stopReason: "end_turn", usage };
    }
    if (text.includes("wait for cancel")) {
      return new Promise((resolve) => { s.cancel = () => resolve({ stopReason: "cancelled" }); });
    }
    update(s.id, { sessionUpdate: "agent_message_chunk", content: { type: "text", text: `echo: ${text.split("\n").at(-1)}` } });
    return { stopReason: "end_turn", usage };
  }

  async function handle(m) {
    const p = m.params ?? {};
    switch (m.method) {
      case "initialize":
        log({ clientInfo: p.clientInfo, clientCapabilities: p.clientCapabilities });
        return { protocolVersion: 1, agentInfo: { name: "Antigravity ACP Server", version: process.env.FAKE_AGY_VERSION ?? "1.5.15" }, agentCapabilities: { loadSession: true, _meta: { antigravity: { systemPrompt: { append: true } } } }, authMethods: [{ id: "oauth-personal" }] };
      case "authenticate":
        if (!existsSync(token)) throw { code: -32603, message: "No browser is available here (this is a remote (SSH) session)" };
        log({ authenticated: JSON.parse(readFileSync(token, "utf8")).token.refresh_token });
        return { _meta: { antigravity: { tier: { name: "Google AI Pro", id: "g1-pro-tier" } } } };
      case "session/new": {
        const id = `s${sessions.size + 1}-${Math.random().toString(36).slice(2, 8)}`;
        const s = { id, tools: [], model: "gemini-3.8-flash" };
        log({ new: id, mcpServers: p.mcpServers, append: p._meta?.antigravity?.systemPrompt?.append });
        if (p.mcpServers?.[0]?.url) {
          s.mcp = new Client({ name: "fake-agy", version: "1" });
          await s.mcp.connect(new StreamableHTTPClientTransport(new URL(p.mcpServers[0].url)));
          s.tools = (await s.mcp.listTools()).tools;
        }
        sessions.set(id, s);
        return { sessionId: id, configOptions: options(s.model), models: { availableModels: [{ modelId: "gemini-3.8-flash-low" }, { modelId: "gemini-3.8-flash-high" }, { modelId: "claude-sonnet-5-5-medium" }], currentModelId: "gemini-3.8-flash-high" } };
      }
      case "session/set_config_option": {
        const s = sessions.get(p.sessionId);
        if (p.configId === "model") {
          if (!["gemini-3.8-flash", "claude-sonnet-5-5"].includes(p.value)) throw { code: -32602, message: `unknown model ${p.value}` };
          s.model = p.value;
        }
        log({ set: p.configId, value: p.value, session: p.sessionId });
        return { configOptions: options(s.model) };
      }
      case "session/prompt":
        return prompt(sessions.get(p.sessionId), p);
      case "session/close":
        log({ close: p.sessionId });
        await sessions.get(p.sessionId)?.mcp?.close();
        sessions.delete(p.sessionId);
        return {};
      default:
        throw { code: -32601, message: `no ${m.method}` };
    }
  }

  lines.on("line", (line) => {
    const m = JSON.parse(line);
    if (m.method === undefined) { waiting.get(m.id)?.(m.result ?? {}); waiting.delete(m.id); return; }
    if (m.method === "session/cancel") { log({ cancel: m.params.sessionId }); sessions.get(m.params.sessionId)?.cancel?.(); return; }
    handle(m).then((result) => send({ id: m.id, result }), (e) => send({ id: m.id, error: { code: e.code ?? -32603, message: e.message ?? String(e) } }));
  });
}
