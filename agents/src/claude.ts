// Claude subscriptions run through Claude Code, as T3 Code does. Pi owns the
// durable loop: each SDK query generates one model turn, then Pi executes the
// proposed tools with its normal permissions and records their results.
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { query, type Options, type SDKMessage, type SDKUserMessage } from "@anthropic-ai/claude-agent-sdk/core";
import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { CallToolRequestSchema, ListToolsRequestSchema } from "@modelcontextprotocol/sdk/types.js";
import { z } from "zod";

const Block = z.record(z.string(), z.unknown());
export const ClaudeRequest = z.object({
  model: z.string().min(1),
  stream: z.boolean().optional(),
  system: z.union([z.string(), z.array(Block)]).optional(),
  messages: z.array(z.object({ role: z.enum(["user", "assistant"]), content: z.union([z.string(), z.array(Block)]) })).min(1),
  tools: z.array(z.object({ name: z.string().regex(/^[a-zA-Z0-9_-]{1,64}$/), description: z.string().optional(), input_schema: Block })).optional(),
  reasoning_effort: z.enum(["off", "minimal", "low", "medium", "high", "xhigh", "max"]).optional(),
  speed: z.enum(["fast", "standard"]).optional(),
  max_tokens: z.number().int().positive().optional(),
});
export type ClaudeRequest = z.infer<typeof ClaudeRequest>;
export type QueryRunner = (args: { prompt: AsyncIterable<SDKUserMessage>; options: Options }) => AsyncIterable<SDKMessage>;

const prefix = "mcp__anastro__";

class ClaudeError extends Error {
  constructor(readonly type: string, message: string, readonly resetsIn?: number) { super(message); }
}

/** No parent provider login, API key, hooks or ambient session can cross accounts. */
export function claudeEnvironment(token: string, directory: string): Record<string, string> {
  const env: Record<string, string> = {
    HOME: directory,
    CLAUDE_CONFIG_DIR: directory,
    CLAUDE_CODE_OAUTH_TOKEN: token,
    CLAUDE_CODE_ENTRYPOINT: "sdk-ts",
    CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1",
    DISABLE_AUTOUPDATER: "1",
    ENABLE_TOOL_SEARCH: "false",
  };
  for (const key of ["PATH", "TMPDIR", "SSL_CERT_FILE", "SSL_CERT_DIR", "NODE_EXTRA_CA_CERTS", "LANG"])
    if (process.env[key]) env[key] = process.env[key]!;
  return env;
}

// A fresh native turn can recover on any node from Pi's durable history. Do not
// replay private thinking signatures from another native session.
export function claudePrompt(body: ClaudeRequest): SDKUserMessage["message"]["content"] {
  if (body.messages.length === 1 && typeof body.messages[0]!.content === "string") return body.messages[0]!.content;
  const content: Record<string, unknown>[] = [];
  const text = (value: string) => content.push({ type: "text", text: value });
  const block = (value: Record<string, unknown>) => {
    if (value.type === "thinking" || value.type === "redacted_thinking") return;
    // Claude Code places its own cache breakpoints (1h); Pi's (5m) left in
    // would come before them, which the API refuses.
    const { cache_control: _, ...rest } = value;
    if (rest.type === "image" || rest.type === "text") content.push(rest);
    else if (rest.type === "tool_result" && Array.isArray(rest.content)) {
      const { content: nested, ...metadata } = rest;
      text(JSON.stringify(metadata));
      for (const item of nested as Record<string, unknown>[]) block(item);
    } else text(JSON.stringify(rest));
  };
  if (body.messages.length > 1) text("Previous conversation and the latest input follow. Tool calls with results already ran. Continue the user's task without repeating completed actions.");
  for (const [index, message] of body.messages.entries()) {
    text(`[${index === body.messages.length - 1 ? "Latest" : "Historical"} ${message.role}]`);
    if (typeof message.content === "string") text(message.content);
    else for (const value of message.content) block(value);
  }
  // Images, including those inside past tool results, remain native image
  // blocks instead of base64 text in the transcript.
  return content as unknown as SDKUserMessage["message"]["content"];
}

function rename(event: Record<string, unknown>, names: Map<string, string>): Record<string, unknown> {
  const block = event.content_block as Record<string, unknown> | undefined;
  if (block?.type !== "tool_use") return event;
  const name = String(block.name);
  const original = name.startsWith(prefix) ? names.get(name.slice(prefix.length)) : undefined;
  if (!original) throw new Error("Claude Code proposed a tool outside this thread's tool set");
  return { ...event, content_block: { ...block, name: original } };
}

export async function claudeMessages(body: ClaudeRequest, token: string, signal: AbortSignal, run: QueryRunner = query): Promise<Response> {
  const directory = await mkdtemp(join(tmpdir(), "anastro-claude-"));
  const controller = new AbortController();
  const abort = () => controller.abort();
  signal.addEventListener("abort", abort, { once: true });
  if (signal.aborted) abort();
  const tools = body.tools ?? [];
  const used = new Set(tools.map((t) => t.name));
  const native = tools.map((t, index) => {
    if (t.name.length + prefix.length <= 64) return t;
    let name: string;
    let suffix = 0;
    do { name = `anastro_tool_${index}_${suffix++}`; } while (used.has(name));
    used.add(name);
    return { ...t, name };
  });
  const names = new Map(native.map((t, index) => [t.name, tools[index]!.name]));
  const server = new McpServer({ name: "anastro", version: "1" });
  server.server.registerCapabilities({ tools: {} });
  server.server.setRequestHandler(ListToolsRequestSchema, async () => ({ tools: native.map((t) => ({
    name: t.name, description: t.description, inputSchema: t.input_schema as { type: "object" },
    _meta: { "anthropic/alwaysLoad": true },
  })) }));
  // The native runtime must never execute a machine or approval operation.
  // maxTurns: 1 ends after this model turn; Pi executes these proposals next.
  server.server.setRequestHandler(CallToolRequestSchema, async () => ({
    content: [{ type: "text", text: "Execution is deferred to Anastro's durable tool loop." }],
  }));
  const prompt = async function* (): AsyncGenerator<SDKUserMessage> {
    yield { type: "user", session_id: "", parent_tool_use_id: null, message: { role: "user", content: claudePrompt(body) } };
  };
  const options: Options = {
    pathToClaudeCodeExecutable: process.env.ANASTRO_CLAUDE_EXECUTABLE ?? "claude",
    cwd: directory,
    env: { ...claudeEnvironment(token, directory), ...(body.max_tokens ? { CLAUDE_CODE_MAX_OUTPUT_TOKENS: String(body.max_tokens) } : {}) },
    abortController: controller,
    model: body.model,
    maxTurns: 1,
    persistSession: false,
    includePartialMessages: true,
    tools: [],
    settingSources: [],
    settings: { disableAllHooks: true, ...(body.speed === "fast" ? { fastMode: true } : {}) },
    strictMcpConfig: true,
    mcpServers: { anastro: { type: "sdk", name: "anastro", instance: server } },
    allowedTools: native.map((t) => prefix + t.name),
    permissionMode: "dontAsk",
    systemPrompt: typeof body.system === "string" ? body.system : (body.system ?? []).map((b) => b.text ?? "").join("\n"),
    ...(body.reasoning_effort === "off" ? { thinking: { type: "disabled" as const } } : {}),
    ...(body.reasoning_effort && body.reasoning_effort !== "off" ? { effort: body.reasoning_effort === "minimal" ? "low" as const : body.reasoning_effort } : {}),
  };
  const encode = (event: Record<string, unknown>) => new TextEncoder().encode(`event: ${event.type}\ndata: ${JSON.stringify(event)}\n\n`);
  let cancelled = false;
  const stream = new ReadableStream<Uint8Array>({
    start(sink) {
      void (async () => {
        let completed = false;
        let toolUse = false;
        let failed = false;
        try {
          for await (const message of run({ prompt: prompt(), options })) {
            if (message.type === "stream_event") {
              const event = rename(message.event as unknown as Record<string, unknown>, names);
              if (event.type === "content_block_start" && (event.content_block as { type?: string })?.type === "tool_use") toolUse = true;
              // Completion waits for the SDK result, so errors cannot look like success.
              if (event.type === "message_stop") completed = true;
              else sink.enqueue(encode(event));
            } else if (message.type === "assistant" && message.error) {
              const type = message.error === "rate_limit" ? "rate_limit_error" : message.error === "authentication_failed" ? "authentication_error" : "api_error";
              throw new ClaudeError(type, message.message.content.flatMap((b) => b.type === "text" ? [b.text] : []).join("\n") || message.error);
            } else if (message.type === "rate_limit_event") {
              // A comment: callers ignore it; the gateway records the account's windows from it.
              const { status, rateLimitType, utilization, resetsAt } = message.rate_limit_info;
              sink.enqueue(new TextEncoder().encode(`: anastro-rate-limit ${JSON.stringify({ status, rateLimitType, utilization, resetsAt })}\n\n`));
              if (status !== "rejected") continue;
              const reset = message.rate_limit_info.resetsAt;
              throw new ClaudeError("rate_limit_error", "Claude subscription usage limit reached", reset ? Math.max(1, Math.ceil(reset - Date.now() / 1000)) : undefined);
            } else if (message.type === "result") {
              if (message.subtype !== "success" && !(message.subtype === "error_max_turns" && toolUse))
                throw new Error("errors" in message ? message.errors.join("\n") : "Claude Code request failed");
            }
          }
        } catch (error) {
          // Current SDK versions also throw after yielding the max-turn result.
          // Only a completed tool proposal may use this one-turn boundary.
          if (!(completed && toolUse && error instanceof Error && error.message === "Claude Code returned an error result: Reached maximum number of turns (1)")) {
            completed = false;
            failed = true;
            if (!controller.signal.aborted && !cancelled) sink.enqueue(encode({ type: "error", error: {
              type: error instanceof ClaudeError ? error.type : "api_error",
              ...(error instanceof ClaudeError && error.resetsIn ? { resets_in_seconds: error.resetsIn } : {}),
              message: String(error instanceof Error ? error.message : error).replaceAll(token, "[redacted]"),
            } }));
          }
        } finally {
          if (!failed && !cancelled && !controller.signal.aborted) {
            sink.enqueue(encode(completed ? { type: "message_stop" } : { type: "error", error: { type: "api_error", message: "Claude Code ended before completing its response" } }));
          }
          try {
            await server.close();
          } finally {
            await rm(directory, { recursive: true, force: true });
            signal.removeEventListener("abort", abort);
            if (!cancelled) sink.close();
          }
        }
      })();
    },
    cancel() { cancelled = true; abort(); },
  });
  return messagesResponse(stream, body.stream === true, "Claude Code returned no message");
}

/** The stream as it is when the caller streams; otherwise the assembled Messages response, or its error. */
export async function messagesResponse(stream: ReadableStream<Uint8Array>, streamed: boolean, empty: string): Promise<Response> {
  if (streamed) return new Response(stream, { headers: { "content-type": "text/event-stream" } });
  // Non-stream callers use the same native generation and receive the assembled message.
  const text = await new Response(stream).text();
  const events = text.split("\n\n").flatMap((part) => {
    const data = part.split("\n").find((line) => line.startsWith("data: "));
    return data ? [JSON.parse(data.slice(6))] : [];
  });
  const error = events.find((e) => e.type === "error");
  if (error) return Response.json(error, { status: error.error.type === "authentication_error" ? 401 : error.error.type === "rate_limit_error" ? 429 : 502 });
  const message = events.find((e) => e.type === "message_start")?.message;
  if (!message) return Response.json({ error: { message: empty } }, { status: 502 });
  message.content = [];
  for (const event of events) {
    if (event.type === "content_block_start") message.content[event.index] = event.content_block;
    if (event.type === "content_block_delta") {
      const block = message.content[event.index];
      const delta = event.delta;
      if (delta.type === "text_delta") block.text = (block.text ?? "") + delta.text;
      if (delta.type === "thinking_delta") block.thinking = (block.thinking ?? "") + delta.thinking;
      if (delta.type === "signature_delta") block.signature = (block.signature ?? "") + delta.signature;
      if (delta.type === "input_json_delta") block.partial = (block.partial ?? "") + delta.partial_json;
    }
    if (event.type === "message_delta") { Object.assign(message, event.delta); Object.assign(message.usage, event.usage); }
  }
  for (const block of message.content) if (block.partial !== undefined) { block.input = JSON.parse(block.partial); delete block.partial; }
  return Response.json(message);
}
