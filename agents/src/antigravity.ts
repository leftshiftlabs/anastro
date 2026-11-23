// Antigravity accounts run through Google's own agent, `agy acp`, as T3 Code
// runs it: the official executable with its own sign-in, one long-lived native
// session per thread, and the client named as itself. Nothing here calls
// Google with the account's credential.
//
// Pi still owns the durable loop. Each thread's native session gets Anastro's
// tools over MCP; when the agent calls one, the call is held open and returned
// to Pi as a tool_use, and Pi's result (from the next request) answers that
// held call, so the agent continues its own turn. The agent's built-in tools
// are refused: they would act on the sidecar's node, not the user's machine.
import { spawn, type ChildProcess } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { existsSync } from "node:fs";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { createServer, type IncomingMessage, type Server as HttpServer, type ServerResponse } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Server } from "@modelcontextprotocol/sdk/server/index.js";
import { StreamableHTTPServerTransport } from "@modelcontextprotocol/sdk/server/streamableHttp.js";
import { CallToolRequestSchema, ListToolsRequestSchema, type CallToolResult } from "@modelcontextprotocol/sdk/types.js";
import { claudePrompt, messagesResponse, type ClaudeRequest } from "./claude";

/** `agy acp` before 1.5.1 offers non-Gemini models only to clients that name themselves as an allowlisted editor. */
export const MINIMUM_VERSION = [1, 5, 1] as const;
const CLIENT = { name: "anastro", title: "Anastro", version: "0.1.0" };
const SERVER = "anastro";
/** The agent names MCP tools `mcp_<server>_<tool>`, and Gemini takes 64 characters. */
const PREFIX = `mcp_${SERVER}_`;
const LEVELS = ["low", "medium", "high", "xhigh"] as const;
/** The agent gives up on an MCP call after 3 minutes; a call held this long is answered with a deferral. */
const HOLD_MS = 150_000;
const MODELS_TTL_MS = 10 * 60_000;
const SESSION_IDLE_MS = 2 * 3600_000;
const RUNTIME_IDLE_MS = 10 * 60_000;
const LOGIN_TTL_MS = 15 * 60_000;
const TOKEN_FILE = ["antigravity-acp", "antigravity-oauth-token"];

const NOTE = [
  "You are running inside Anastro. The user's workspace is on a remote machine that only the tools of the",
  `\`${SERVER}\` MCP server reach. Your built-in file, terminal, browser, scheduling and subagent tools act on an empty`,
  `scratch directory on another computer and are refused: do all work with the \`${SERVER}\` tools.`,
  "A long-running tool may answer that its result arrives in the next message. Then stop and wait for that message",
  "without calling any other tool.",
].join(" ");
const DEFERRED = "This call is still running in Anastro. Its result arrives in the next message: stop here and wait for it. Do not call other tools or retry the call.";

export class AntigravityError extends Error {
  constructor(readonly type: "authentication_error" | "rate_limit_error" | "api_error" | "invalid_request_error", message: string, readonly resetsIn?: number) {
    super(message);
  }
}

export function versionAtLeast(version: string | undefined, minimum: readonly number[]): boolean {
  const m = /^(\d+)\.(\d+)\.(\d+)/.exec(version ?? "");
  if (!m) return false;
  for (let i = 0; i < 3; i++) {
    const d = Number(m[i + 1]) - (minimum[i] ?? 0);
    if (d !== 0) return d > 0;
  }
  return true;
}

// ---------------------------------------------------------------------------
// ACP over stdio (JSON-RPC 2.0, one message per line).

type Json = Record<string, any>;
class AcpError extends Error {
  constructor(readonly code: number, message: string) { super(message); }
}

export class Acp {
  private next = 0;
  private pending = new Map<number, { resolve(v: any): void; reject(e: Error): void }>();
  private buffer = "";
  readonly exited: Promise<number | null>;
  stderr = "";
  onNotification: (method: string, params: Json) => void = () => {};
  onRequest: (method: string, params: Json) => Promise<unknown> = async (method) => { throw new AcpError(-32601, `${method} is not supported`); };

  constructor(readonly child: ChildProcess) {
    child.stdout!.setEncoding("utf8");
    child.stdout!.on("data", (chunk: string) => {
      this.buffer += chunk;
      let i;
      while ((i = this.buffer.indexOf("\n")) >= 0) {
        const line = this.buffer.slice(0, i).trim();
        this.buffer = this.buffer.slice(i + 1);
        if (line) this.receive(line);
      }
    });
    child.stderr!.setEncoding("utf8");
    child.stderr!.on("data", (chunk: string) => { this.stderr = (this.stderr + chunk).slice(-8_000); });
    child.stdin!.on("error", () => {});
    this.exited = new Promise((resolve) => child.once("exit", (code) => {
      for (const p of this.pending.values()) p.reject(new AcpError(-32099, "the Antigravity agent exited"));
      this.pending.clear();
      resolve(code);
    }));
  }

  private receive(line: string) {
    let m: Json;
    try { m = JSON.parse(line); } catch { return; }
    if (m.method === undefined && m.id !== undefined) {
      const p = this.pending.get(m.id);
      this.pending.delete(m.id);
      if (m.error) p?.reject(new AcpError(m.error.code ?? -32603, String(m.error.message ?? "Antigravity request failed")));
      else p?.resolve(m.result);
    } else if (m.id !== undefined) {
      this.onRequest(m.method, m.params ?? {}).then(
        (result) => this.send({ id: m.id, result: result ?? null }),
        (e) => this.send({ id: m.id, error: { code: e instanceof AcpError ? e.code : -32603, message: e instanceof Error ? e.message : String(e) } }),
      );
    } else if (m.method) {
      try { this.onNotification(m.method, m.params ?? {}); } catch (e) { console.error("antigravity notification:", e); }
    }
  }

  private send(m: Json) {
    if (this.child.stdin!.writable) this.child.stdin!.write(`${JSON.stringify({ jsonrpc: "2.0", ...m })}\n`);
  }

  request<T = any>(method: string, params: Json, timeoutMs = 60_000): Promise<T> {
    const id = ++this.next;
    return new Promise<T>((resolve, reject) => {
      const timer = timeoutMs > 0 ? setTimeout(() => {
        this.pending.delete(id);
        reject(new AcpError(-32098, `Antigravity didn't answer ${method}`));
      }, timeoutMs) : undefined;
      this.pending.set(id, {
        resolve: (v) => { clearTimeout(timer); resolve(v); },
        reject: (e) => { clearTimeout(timer); reject(e); },
      });
      this.send({ id, method, params });
    });
  }

  notify(method: string, params: Json) { this.send({ method, params }); }
  kill() { if (this.child.exitCode === null) this.child.kill("SIGKILL"); }
}

// ---------------------------------------------------------------------------
// The agent's process environment: its own profile, nothing of the sidecar's.

const CA_BUNDLES = ["/etc/ssl/certs/ca-bundle.crt", "/etc/ssl/certs/ca-certificates.crt", "/etc/pki/tls/certs/ca-bundle.crt", "/etc/ssl/cert.pem"];

/**
 * `SSH_CONNECTION` makes the CLI keep the sign-in in the profile's file rather than one OS keyring entry
 * shared by every profile; no display makes `--login` print its link rather than open a browser.
 */
export function agyEnvironment(home: string, temp: string, parent: NodeJS.ProcessEnv = process.env): Record<string, string> {
  const env: Record<string, string> = {
    HOME: home,
    GEMINI_HOME: home,
    AGY_ACP_FORCE_FILE_STORAGE: "1",
    AGY_CLI_DISABLE_AUTO_UPDATE: "1",
    SSH_CONNECTION: "127.0.0.1 0 127.0.0.1 0",
    BROWSER: "true",
    PYTHONUNBUFFERED: "1",
    TMPDIR: temp,
  };
  for (const key of ["PATH", "LANG", "SSL_CERT_FILE", "SSL_CERT_DIR", "TZ"]) if (parent[key]) env[key] = parent[key]!;
  if (!env.SSL_CERT_FILE && !env.SSL_CERT_DIR) {
    const bundle = [parent.NIX_SSL_CERT_FILE, ...CA_BUNDLES].find((p) => p && existsSync(p));
    if (bundle) env.SSL_CERT_FILE = bundle;
  }
  return env;
}

const agyArgs = (home: string) => ["acp", "--gemini-dir", home, "--app-data-dir", "antigravity-acp"];

function credentialOf(text: string): { json: string; refresh: string } {
  let parsed: Json;
  try { parsed = JSON.parse(text); } catch { throw new AntigravityError("authentication_error", "the Antigravity sign-in isn't valid JSON; sign in again"); }
  const refresh = parsed?.token?.refresh_token;
  if (typeof refresh !== "string" || !refresh) throw new AntigravityError("authentication_error", "the Antigravity sign-in has no refresh token; sign in again");
  return { json: JSON.stringify(parsed), refresh };
}

// ---------------------------------------------------------------------------
// Anthropic Messages events for Pi, one response at a time.

type Usage = { input: number; output: number; cached: number };
const noUsage = (): Usage => ({ input: 0, output: 0, cached: 0 });

class Writer {
  readonly stream: ReadableStream<Uint8Array>;
  private sink!: ReadableStreamDefaultController<Uint8Array>;
  private index = -1;
  private open?: "text" | "thinking";
  private closed = false;
  /** What Pi will send back of this response: its tool calls. */
  readonly calls: string[] = [];
  wrote = false;
  readonly done: Promise<void>;
  private finish!: () => void;
  onCancel = () => {};

  constructor(model: string) {
    this.done = new Promise((r) => { this.finish = r; });
    this.stream = new ReadableStream<Uint8Array>({
      start: (sink) => { this.sink = sink; },
      cancel: () => { this.closed = true; this.finish(); this.onCancel(); },
    });
    this.event({ type: "message_start", message: { id: `msg_${randomUUID().replaceAll("-", "")}`, type: "message", role: "assistant", model, content: [], stop_reason: null, stop_sequence: null, usage: { input_tokens: 0, output_tokens: 0 } } });
  }

  get ended() { return this.closed; }

  private event(e: Json) {
    if (this.closed) return;
    this.sink.enqueue(new TextEncoder().encode(`event: ${e.type}\ndata: ${JSON.stringify(e)}\n\n`));
  }

  private block(kind: "text" | "thinking") {
    if (this.open === kind) return;
    this.stop();
    this.index++;
    this.open = kind;
    this.event({ type: "content_block_start", index: this.index, content_block: kind === "text" ? { type: "text", text: "" } : { type: "thinking", thinking: "" } });
  }

  private stop() {
    if (this.open === undefined) return;
    this.event({ type: "content_block_stop", index: this.index });
    this.open = undefined;
  }

  text(delta: string) {
    if (!delta) return;
    this.block("text");
    this.wrote = true;
    this.event({ type: "content_block_delta", index: this.index, delta: { type: "text_delta", text: delta } });
  }

  thinking(delta: string) {
    if (!delta) return;
    this.block("thinking");
    this.event({ type: "content_block_delta", index: this.index, delta: { type: "thinking_delta", thinking: delta } });
  }

  tool(id: string, name: string, input: unknown) {
    this.stop();
    this.index++;
    this.calls.push(id);
    this.wrote = true;
    this.event({ type: "content_block_start", index: this.index, content_block: { type: "tool_use", id, name, input: {} } });
    this.event({ type: "content_block_delta", index: this.index, delta: { type: "input_json_delta", partial_json: JSON.stringify(input ?? {}) } });
    this.event({ type: "content_block_stop", index: this.index });
  }

  end(reason: "end_turn" | "tool_use", usage: Usage) {
    if (this.closed) return;
    this.stop();
    this.event({ type: "message_delta", delta: { stop_reason: reason, stop_sequence: null }, usage: { input_tokens: usage.input, cache_read_input_tokens: usage.cached, output_tokens: usage.output } });
    this.event({ type: "message_stop" });
    this.close();
  }

  fail(error: unknown) {
    if (this.closed) return;
    const e = error instanceof AntigravityError ? error : new AntigravityError("api_error", error instanceof Error ? error.message : String(error));
    this.event({ type: "error", error: { type: e.type, message: e.message, ...(e.resetsIn ? { resets_in_seconds: e.resetsIn } : {}) } });
    this.close();
  }

  private close() {
    this.closed = true;
    try { this.sink.close(); } catch {}
    this.finish();
  }
}

// ---------------------------------------------------------------------------
// What Pi sends, as the agent takes it.

type Block = Record<string, any>;
type Message = ClaudeRequest["messages"][number];
type AcpBlock = { type: "text"; text: string } | { type: "image"; data: string; mimeType: string };

const strip = (value: unknown): unknown =>
  Array.isArray(value) ? value.map(strip)
    : value && typeof value === "object" ? Object.fromEntries(Object.entries(value).filter(([k]) => k !== "cache_control").map(([k, v]) => [k, strip(v)]))
      : value;

/**
 * How a message is recognised when Pi sends it again. The agent's own messages only by their tool calls:
 * Pi keeps their text and thinking in its own shape.
 */
export function fingerprint(m: Message): string {
  if (m.role === "assistant") {
    const ids = typeof m.content === "string" ? [] : m.content.filter((b) => b.type === "tool_use").map((b) => String(b.id));
    return `a:${ids.join(",")}`;
  }
  const content = typeof m.content === "string" ? [{ type: "text", text: m.content }] : m.content;
  return `u:${createHash("sha256").update(JSON.stringify(strip(content))).digest("base64url")}`;
}

function imageBlock(b: Block): AcpBlock | undefined {
  const source = b.source as Block | undefined;
  return source?.type === "base64" && typeof source.data === "string" ? { type: "image", data: source.data, mimeType: String(source.media_type ?? "image/png") } : undefined;
}

function nested(content: unknown): Block[] {
  return typeof content === "string" ? [{ type: "text", text: content }] : Array.isArray(content) ? content as Block[] : [];
}

/** Pi's new messages as one prompt: tool results named by their call, everything else as it is. */
export function promptOf(messages: Message[], names: Map<string, string>): AcpBlock[] {
  const out: AcpBlock[] = [];
  const text = (t: string) => { if (t) out.push({ type: "text", text: t }); };
  for (const m of messages) {
    const content = typeof m.content === "string" ? [{ type: "text", text: m.content }] : m.content;
    if (m.role === "assistant") { text(`[Assistant] ${content.flatMap((b) => b.type === "text" ? [String(b.text)] : []).join("\n")}`); continue; }
    for (const b of content) {
      if (b.type === "text") text(String(b.text));
      else if (b.type === "image") { const i = imageBlock(b); if (i) out.push(i); }
      else if (b.type === "tool_result") {
        const name = names.get(String(b.tool_use_id));
        text(`The ${name ? `\`${name}\` ` : ""}call ${b.tool_use_id} finished${b.is_error ? " with an error" : ""}. Its result:`);
        for (const n of nested(b.content)) {
          if (n.type === "text") text(String(n.text));
          else if (n.type === "image") { const i = imageBlock(n); if (i) out.push(i); }
        }
      } else text(JSON.stringify(strip(b)));
    }
  }
  return out;
}

/** A Pi tool result as the MCP result of the call it answers. */
export function callResult(block: Block, extra: AcpBlock[]): CallToolResult {
  const content: CallToolResult["content"] = [];
  for (const n of nested(block.content)) {
    if (n.type === "text") content.push({ type: "text", text: String(n.text) });
    else if (n.type === "image") { const i = imageBlock(n); if (i) content.push(i); }
  }
  if (extra.length > 0) content.push({ type: "text", text: "The user added this while the call ran:" }, ...extra);
  if (content.length === 0) content.push({ type: "text", text: "(no output)" });
  return { content, ...(block.is_error ? { isError: true } : {}) };
}

/** Pi's whole conversation, for a fresh native session. */
function replay(body: ClaudeRequest): AcpBlock[] {
  const blocks = claudePrompt(body);
  if (typeof blocks === "string") return [{ type: "text", text: blocks }];
  return (blocks as Block[]).flatMap((b): AcpBlock[] => {
    if (b.type === "text") return [{ type: "text", text: String(b.text) }];
    const i = b.type === "image" ? imageBlock(b) : undefined;
    return i ? [i] : [];
  });
}

const systemOf = (body: ClaudeRequest) => typeof body.system === "string" ? body.system : (body.system ?? []).map((b) => String(b.text ?? "")).join("\n");

// ---------------------------------------------------------------------------
// Upstream errors: the agent reports them as a chat message and `end_turn`; its own
// session log ends that turn with an error step (as T3 Code reads it).

const ERROR_STEP = 17;
const API_ERROR = /Error (\d{3}), Message: ((?:(?!, Status: |Error \d{3}, Message: ).)+), Status: ([A-Z_]+|\d{3}[^,\n]*)/s;
const STATUS_ERROR = /(?<![A-Z_])([A-Z_]+) \(code (\d{3})\): (\P{Cc}+)/u;
const RESET_TIMESTAMP = /\bquotaResetTimeStamp:([^\s\]]+)/;
const DELAY = /\b(?:quotaResetDelay|retryDelay):((?:\d+(?:\.\d+)?(?:ns|us|µs|ms|h|m|s))+)(?=[\s\]])/;
const UNIT: Record<string, number> = { ns: 1e-9, us: 1e-6, µs: 1e-6, ms: 1e-3, s: 1, m: 60, h: 3600 };

function resetSeconds(text: string): number | undefined {
  const at = RESET_TIMESTAMP.exec(text)?.[1];
  if (at && !Number.isNaN(Date.parse(at))) return Math.max(1, Math.ceil((Date.parse(at) - Date.now()) / 1000));
  const delay = DELAY.exec(text)?.[1];
  if (!delay) return undefined;
  let s = 0;
  for (const [, n, u] of delay.matchAll(/(\d+(?:\.\d+)?)(ns|us|µs|ms|h|m|s)/g)) s += Number(n) * (UNIT[u!] ?? 0);
  return s > 0 ? Math.ceil(s) : undefined;
}

export function turnError(stopReason: string, errorText: string | undefined): AntigravityError | undefined {
  if (errorText === undefined && stopReason !== "refusal") return undefined;
  const text = errorText ?? "";
  if (stopReason === "refusal" || /\breason:QUOTA_EXHAUSTED\b/.test(text))
    return new AntigravityError("rate_limit_error", "Antigravity quota reached for this period", resetSeconds(text));
  if (/SUBSCRIPTION_REQUIRED/.test(text)) return new AntigravityError("authentication_error", "This Google account has no Antigravity plan that allows it");
  const api = API_ERROR.exec(text);
  const status = api ? { code: api[1]!, message: api[2]!.trim(), name: api[3]! } : (() => {
    const m = STATUS_ERROR.exec(text);
    return m ? { code: m[2]!, message: m[3]!.trim(), name: m[1]! } : undefined;
  })();
  if (!status) return new AntigravityError("api_error", "Antigravity stopped this turn because of an error");
  if (status.code === "429" || status.name === "RESOURCE_EXHAUSTED") return new AntigravityError("rate_limit_error", status.message, resetSeconds(text));
  if (status.code === "401" || status.name === "UNAUTHENTICATED") return new AntigravityError("authentication_error", status.message);
  return new AntigravityError("api_error", status.message);
}

async function lastError(home: string, session: string, after: number): Promise<{ text?: string; index: number }> {
  if (!/^[\w-]+$/.test(session)) return { index: after };
  const file = join(home, "antigravity-acp", "conversations", `${session}.db`);
  if (!existsSync(file)) return { index: after };
  try {
    const { DatabaseSync } = await import("node:sqlite");
    const db = new DatabaseSync(file, { readOnly: true });
    try {
      db.exec("PRAGMA busy_timeout = 100");
      if (!db.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'steps'").get()) return { index: after };
      const row = db.prepare("SELECT idx, step_type AS type, substr(step_payload, 1, 16384) AS payload FROM steps WHERE idx > ? ORDER BY idx DESC LIMIT 1").get(after) as Json | undefined;
      if (!row) return { index: after };
      const text = row.type === ERROR_STEP && row.payload instanceof Uint8Array ? new TextDecoder().decode(row.payload) : undefined;
      return { text, index: Number(row.idx) };
    } finally { db.close(); }
  } catch { return { index: after }; }
}

async function lastStep(home: string, session: string): Promise<number> {
  return (await lastError(home, session, -1)).index;
}

// ---------------------------------------------------------------------------
// One account's agent process on this node, with its native sessions.

type Model = { id: string; name: string; efforts: string[] };
type Tool = NonNullable<ClaudeRequest["tools"]>[number];

class Runtime {
  readonly sessions = new Map<string, Native>();
  plan?: string;
  private idle?: NodeJS.Timeout;
  models?: { at: number; list: Model[] };

  private constructor(readonly pool: Antigravity, readonly account: string, readonly home: string, readonly refresh: string, readonly acp: Acp) {
    acp.onNotification = (method, params) => {
      if (method !== "session/update") return;
      this.sessions.get(String(params.sessionId))?.update(params.update ?? {});
    };
    acp.onRequest = async (method, params) => {
      if (method === "session/request_permission") {
        const native = this.sessions.get(String(params.sessionId));
        return native ? native.permission(params) : { outcome: { outcome: "cancelled" } };
      }
      if (method === "fs/read_text_file") throw new AcpError(-32000, `Files live on the user's machine, which only the ${SERVER} tools reach.`);
      throw new AcpError(-32601, `${method} is not offered by Anastro`);
    };
    void acp.exited.then(() => {
      this.pool.runtimes.delete(this.account);
      for (const s of this.sessions.values()) s.lost(new AntigravityError("api_error", `the Antigravity agent exited${acp.stderr ? `: ${acp.stderr.trim().split("\n").at(-1)}` : ""}`));
      this.sessions.clear();
    });
  }

  static async start(pool: Antigravity, account: string, credential: string): Promise<Runtime> {
    const { json, refresh } = credentialOf(credential);
    const home = join(pool.root, "accounts", createHash("sha256").update(account).digest("hex").slice(0, 32));
    const token = join(home, ...TOKEN_FILE);
    await mkdir(join(home, "antigravity-acp"), { recursive: true, mode: 0o700 });
    // The agent renews the access token in this file; write it only when the sign-in itself changed.
    const current = await readFile(token, "utf8").then((t) => credentialOf(t).refresh, () => undefined);
    if (current !== refresh) await writeFile(token, `${json}\n`, { mode: 0o600 });
    await writeFile(join(home, "antigravity-acp", "settings.json"), `${JSON.stringify({ auth: { type: "oauth-personal" } })}\n`);
    const temp = join(home, "tmp");
    const cwd = join(home, "empty");
    await mkdir(temp, { recursive: true });
    await mkdir(cwd, { recursive: true });
    const child = spawn(pool.executable, agyArgs(home), { cwd, env: agyEnvironment(home, temp), stdio: ["pipe", "pipe", "pipe"] });
    const acp = new Acp(child);
    const failed = new Promise<never>((_, reject) => child.once("error", (e) => reject(new AntigravityError("api_error", `the Antigravity agent didn't start: ${e.message}`))));
    const runtime = new Runtime(pool, account, home, refresh, acp);
    try {
      const init = await Promise.race([failed, acp.request("initialize", {
        protocolVersion: 1,
        clientCapabilities: { fs: { readTextFile: true, writeTextFile: false }, terminal: false },
        clientInfo: CLIENT,
      })]);
      const version = init?.agentInfo?.version;
      if (!versionAtLeast(version, MINIMUM_VERSION)) throw new AntigravityError("api_error", `Anastro needs Antigravity ${MINIMUM_VERSION.join(".")} or newer, not ${version ?? "an unknown version"}`);
      const auth = await acp.request("authenticate", { methodId: "oauth-personal" }).catch((e: unknown) => {
        throw e instanceof AcpError && (e.code === -32000 || e.message.startsWith("No browser is available"))
          ? new AntigravityError("authentication_error", "the Antigravity sign-in stopped working; re-authenticate the account")
          : e;
      });
      runtime.plan = auth?._meta?.antigravity?.tier?.name;
      return runtime;
    } catch (e) {
      acp.kill();
      throw e instanceof AntigravityError ? e : new AntigravityError("api_error", e instanceof Error ? e.message : String(e));
    }
  }

  touch() {
    clearTimeout(this.idle);
    if (this.sessions.size === 0) this.idle = setTimeout(() => this.stop(), RUNTIME_IDLE_MS).unref();
  }

  stop() {
    clearTimeout(this.idle);
    for (const s of this.sessions.values()) void s.close();
    this.acp.kill();
  }

  /** A native session in its own empty directory. `system` is appended to the agent's own prompt. */
  async open(key: string, tools: Tool[], system: string | undefined): Promise<Native> {
    const cwd = await mkdtemp(join(this.home, "empty", "s-"));
    const native = new Native(this, key, cwd, tools);
    const mcpServers = tools.length > 0 ? [{ type: "http", name: SERVER, url: await this.pool.mcp.url(native.secret), headers: [] }] : [];
    try {
      const created = await this.acp.request("session/new", {
        cwd,
        mcpServers,
        _meta: { antigravity: { systemPrompt: { append: system ? `${system}\n\n${NOTE}` : NOTE } } },
      });
      native.id = String(created.sessionId);
      native.options = created.configOptions ?? [];
      native.available = (created.models?.availableModels ?? []).map((m: Json) => String(m.modelId));
    } catch (e) {
      this.pool.mcp.drop(native.secret);
      await rm(cwd, { recursive: true, force: true });
      throw e;
    }
    this.sessions.set(native.id, native);
    clearTimeout(this.idle);
    return native;
  }

  async listModels(): Promise<Model[]> {
    if (this.models && Date.now() - this.models.at < MODELS_TTL_MS) return this.models.list;
    const native = await this.open("", [], undefined);
    try {
      const option = native.options.find((o) => o.id === "model" || o.category === "model");
      const values = flatOptions(option).map((o) => ({ id: String(o.value), name: String(o.name ?? o.value) }));
      const list = values.map((m) => ({ ...m, efforts: LEVELS.filter((l) => native.available.includes(`${m.id}-${l}`)) as string[] }));
      this.models = { at: Date.now(), list };
      return list;
    } finally {
      await native.close();
    }
  }
}

function flatOptions(option: Json | undefined): Json[] {
  return (option?.options ?? []).flatMap((o: Json) => Array.isArray(o.options) ? o.options : [o]);
}

// ---------------------------------------------------------------------------
// A native session: its share of the conversation, and the call it holds.

class Native {
  id = "";
  readonly secret = randomBytes(24).toString("base64url");
  options: Json[] = [];
  available: string[] = [];
  /** What Pi will send back of this session's conversation, as fingerprints. */
  seen: string[] = [];
  /** The tools as the agent sees them, and Pi's names for them. */
  readonly mcpTools: { name: string; description?: string; inputSchema: Json }[];
  readonly names = new Map<string, string>();
  /** Pi's names for the calls it was given, by call id. */
  readonly calls = new Map<string, string>();
  readonly toolKey: string;
  model?: string;
  effort?: string;
  private turn?: Promise<Json>;
  private out?: Writer;
  private held?: { id: string; resolve(r: CallToolResult): void; timer: NodeJS.Timeout };
  /** A call answered with a deferral: its result goes to the agent in the next prompt. */
  deferred = false;
  broken = false;
  private usage = noUsage();
  private denied = false;
  private step = -1;
  private lastUsed = Date.now();
  private idle?: NodeJS.Timeout;

  constructor(readonly runtime: Runtime, readonly key: string, readonly cwd: string, tools: Tool[]) {
    const used = new Set<string>();
    this.mcpTools = tools.map((t, i) => {
      let name = t.name;
      if (PREFIX.length + name.length > 64 || used.has(name)) name = `tool_${i}`;
      used.add(name);
      this.names.set(name, t.name);
      return { name, description: t.description, inputSchema: t.input_schema as Json };
    });
    this.toolKey = tools.map((t) => t.name).join("\n");
    runtime.pool.mcp.add(this.secret, this);
  }

  get busy() { return this.turn !== undefined; }

  /** The agent asks before every tool: Anastro's are Pi's to run; its own built-in tools are refused. */
  permission(params: Json): Json {
    const call = params.toolCall ?? {};
    const options = (params.options ?? []) as Json[];
    const pick = (kind: string) => options.find((o) => o.kind === kind)?.optionId;
    const ours = String(call.name ?? "").startsWith(PREFIX) || new RegExp(`^Run ${PREFIX}\\w+\\??$`).test(String(call.title ?? "").trim());
    if (ours && pick("allow_once")) return { outcome: { outcome: "selected", optionId: pick("allow_once") } };
    if (!String(call.toolCallId ?? "").startsWith("interaction_")) this.denied = true;
    const reject = pick("reject_once");
    return reject ? { outcome: { outcome: "selected", optionId: reject } } : { outcome: { outcome: "cancelled" } };
  }

  update(u: Json) {
    const text = typeof u.content?.text === "string" ? u.content.text : "";
    if (u.sessionUpdate === "agent_message_chunk") this.out?.text(text);
    else if (u.sessionUpdate === "agent_thought_chunk") this.out?.thinking(text);
    else if (u.sessionUpdate === "tool_call_update" && u.status === "failed" && this.held && String(u.name ?? "").startsWith(PREFIX)) {
      // The agent gave up on the call (its own deadline) before Pi answered.
      this.release({ content: [{ type: "text", text: "timed out" }], isError: true });
      this.broken = true;
    }
  }

  /** An MCP call from the agent: Pi's to run, so it waits for Pi's next request. */
  call(name: string, args: unknown, signal: AbortSignal): Promise<CallToolResult> {
    const original = this.names.get(name);
    const out = this.out;
    if (!original || !out || out.ended || this.held) {
      return Promise.resolve({ isError: true, content: [{ type: "text", text: this.deferred ? DEFERRED : "Anastro can't run this call now." }] });
    }
    const id = `toolu_${randomBytes(12).toString("hex")}`;
    this.calls.set(id, original);
    return new Promise<CallToolResult>((resolve) => {
      const timer = setTimeout(() => {
        this.deferred = true;
        this.release({ content: [{ type: "text", text: DEFERRED }] });
      }, this.runtime.pool.holdMs).unref();
      this.held = { id, resolve, timer };
      signal.addEventListener("abort", () => { if (this.held?.id === id) { this.release({ content: [], isError: true }); this.broken = true; } }, { once: true });
      out.tool(id, original, args);
      this.respondDone("tool_use");
    });
  }

  private release(result: CallToolResult) {
    const held = this.held;
    if (!held) return;
    this.held = undefined;
    clearTimeout(held.timer);
    held.resolve(result);
  }

  private respondDone(reason: "end_turn" | "tool_use") {
    const out = this.out;
    if (!out) return;
    this.out = undefined;
    const usage = reason === "end_turn" ? this.usage : noUsage();
    if (reason === "end_turn") this.usage = noUsage();
    this.seen.push(`a:${out.calls.join(",")}`);
    out.end(reason, usage);
  }

  /** Whether `messages` carry on this session's conversation, and what's new in them. */
  continues(body: ClaudeRequest): Message[] | undefined {
    if (this.broken || this.toolKey !== (body.tools ?? []).map((t) => t.name).join("\n")) return undefined;
    const prints = body.messages.map(fingerprint);
    if (prints.length <= this.seen.length || this.seen.some((p, i) => prints[i] !== p)) return undefined;
    const rest = body.messages.slice(this.seen.length);
    return rest.every((m) => m.role === "user") ? rest : undefined;
  }

  /** Answer one Pi request: the held call's result, or a new prompt; then stream until the next call or the turn's end. */
  async respond(body: ClaudeRequest, rest: Message[], writer: Writer): Promise<void> {
    this.lastUsed = Date.now();
    clearTimeout(this.idle);
    this.seen.push(...rest.map(fingerprint));
    writer.onCancel = () => { if (this.out === writer) void this.cancel(); };
    const first = rest[0]?.content;
    const results = typeof first === "string" ? [] : (first ?? []).filter((b) => b.type === "tool_result");
    const answer = this.held && results.length === 1 && results[0]!.tool_use_id === this.held.id ? results[0]! : undefined;
    if (answer) {
      this.out = writer;
      const extra = promptOf([{ role: "user", content: (first as Block[]).filter((b) => b !== answer) }, ...rest.slice(1)], this.calls);
      this.release(callResult(answer, extra));
    } else {
      // Whatever the agent says after a dropped call, or after a deferral, nobody reads.
      if (this.held) this.release({ isError: true, content: [{ type: "text", text: "The user stopped this call." }] });
      if (this.turn) await this.settle();
      this.out = writer;
      await this.select(body.model, body.reasoning_effort);
      this.deferred = false;
      this.prompt(promptOf(rest, this.calls));
    }
    await writer.done;
    this.idle = setTimeout(() => { if (!this.busy && Date.now() - this.lastUsed >= SESSION_IDLE_MS) void this.close(); }, SESSION_IDLE_MS).unref();
  }

  /** The first request of a fresh session: Pi's whole conversation. */
  async start(body: ClaudeRequest, writer: Writer): Promise<void> {
    this.seen = body.messages.map(fingerprint);
    writer.onCancel = () => { if (this.out === writer) void this.cancel(); };
    this.out = writer;
    await this.select(body.model, body.reasoning_effort);
    this.prompt(body.messages.length === 1 ? promptOf(body.messages, this.calls) : replay(body));
    await writer.done;
  }

  private async select(model: string, effort: string | undefined) {
    if (model !== this.model) {
      const answer = await this.runtime.acp.request("session/set_config_option", { sessionId: this.id, configId: "model", value: model });
      this.options = answer?.configOptions ?? this.options;
      this.model = model;
      this.effort = undefined;
    }
    const thought = this.options.find((o) => o.id === "thought_level" || o.category === "thought_level");
    const levels = flatOptions(thought).map((o) => String(o.value));
    if (!effort || levels.length === 0) return;
    const wanted = effort === "off" || effort === "minimal" ? "low" : effort === "max" ? "xhigh" : effort;
    const level = levels.includes(wanted) ? wanted : LEVELS.slice(0, LEVELS.indexOf(wanted as never) + 1).reverse().find((l) => levels.includes(l)) ?? levels.at(-1)!;
    if (level === this.effort || level === thought?.currentValue) { this.effort = level; return; }
    await this.runtime.acp.request("session/set_config_option", { sessionId: this.id, configId: thought!.id, value: level });
    this.effort = level;
  }

  private prompt(prompt: AcpBlock[]) {
    this.denied = false;
    const turn = (async () => {
      this.step = await lastStep(this.runtime.home, this.id);
      return this.runtime.acp.request("session/prompt", { sessionId: this.id, prompt }, 0);
    })();
    this.turn = turn;
    turn.then(async (result) => {
      const u = result?.usage ?? {};
      this.usage.input += Number(u.inputTokens ?? 0);
      this.usage.output += Number(u.outputTokens ?? 0);
      this.usage.cached += Number(u.cachedReadTokens ?? 0);
      const logged = await lastError(this.runtime.home, this.id, this.step);
      const error = result?.stopReason === "cancelled" ? undefined : turnError(String(result?.stopReason), logged.text);
      if (this.turn === turn) this.turn = undefined;
      if (!this.out) return;
      if (error) { this.out.fail(error); this.out = undefined; return; }
      if (this.denied && !this.out.wrote) this.out.text("Antigravity tried one of its built-in tools, which Anastro refuses: they can't reach your machine.");
      this.respondDone("end_turn");
    }, (e: unknown) => {
      if (this.turn === turn) this.turn = undefined;
      this.broken = true;
      this.out?.fail(e);
      this.out = undefined;
    });
  }

  /** Stop the agent's turn, as Stop does in its own clients. */
  async cancel() {
    this.out = undefined;
    this.broken = true;
    if (this.held) this.release({ isError: true, content: [{ type: "text", text: "The user stopped this call." }] });
    if (this.turn) {
      this.runtime.acp.notify("session/cancel", { sessionId: this.id });
      await this.settle();
    }
  }

  /** Wait for the running turn (a deferral's reply, which nobody reads) to end, cancelling it after a minute. */
  private async settle() {
    const turn = this.turn;
    if (!turn) return;
    const out = this.out;
    this.out = undefined;
    const ended = await Promise.race([turn.then(() => true, () => true), new Promise<false>((r) => setTimeout(() => r(false), 60_000).unref())]);
    if (!ended) {
      this.runtime.acp.notify("session/cancel", { sessionId: this.id });
      await Promise.race([turn.catch(() => {}), new Promise((r) => setTimeout(r, 10_000).unref())]);
    }
    this.turn = undefined;
    this.out = out;
  }

  lost(error: AntigravityError) {
    this.broken = true;
    this.release({ isError: true, content: [{ type: "text", text: error.message }] });
    this.out?.fail(error);
    this.out = undefined;
    void this.forget();
  }

  async close() {
    clearTimeout(this.idle);
    if (this.turn) await this.cancel().catch(() => {});
    if (this.runtime.sessions.get(this.id) === this) {
      await this.runtime.acp.request("session/close", { sessionId: this.id }, 10_000).catch(() => {});
    }
    await this.forget();
  }

  private async forget() {
    this.runtime.pool.mcp.drop(this.secret);
    if (this.runtime.sessions.get(this.id) === this) this.runtime.sessions.delete(this.id);
    if (this.runtime.pool.live.get(this.key) === this) this.runtime.pool.live.delete(this.key);
    this.runtime.touch();
    const app = join(this.runtime.home, "antigravity-acp");
    await Promise.all([
      rm(this.cwd, { recursive: true, force: true }),
      ...(this.id && /^[\w-]+$/.test(this.id) ? [
        rm(join(app, "conversations", `${this.id}.db`), { force: true }),
        rm(join(app, "conversations", `${this.id}.meta`), { force: true }),
        rm(join(app, "brain", this.id), { recursive: true, force: true }),
        rm(join(app, "annotations", `${this.id}.pbtxt`), { force: true }),
      ] : []),
    ]);
  }
}

// ---------------------------------------------------------------------------
// The MCP endpoint each native session's tools are served from, on loopback.

class Mcp {
  private server?: Promise<HttpServer>;
  private sessions = new Map<string, Native>();

  add(secret: string, native: Native) { this.sessions.set(secret, native); }
  drop(secret: string) { this.sessions.delete(secret); }

  async url(secret: string): Promise<string> {
    this.server ??= new Promise((resolve, reject) => {
      const http = createServer((req, res) => void this.handle(req, res));
      http.once("error", reject);
      http.listen(0, "127.0.0.1", () => resolve(http));
    });
    const address = (await this.server).address();
    return `http://127.0.0.1:${typeof address === "object" && address ? address.port : 0}/mcp/${secret}`;
  }

  private async handle(req: IncomingMessage, res: ServerResponse) {
    const secret = /^\/mcp\/([\w-]+)$/.exec(req.url ?? "")?.[1];
    const native = secret ? this.sessions.get(secret) : undefined;
    if (!native) { res.writeHead(404).end(); return; }
    if (req.method !== "POST") { res.writeHead(405).end(); return; }
    const chunks: Buffer[] = [];
    for await (const c of req) chunks.push(c as Buffer);
    let body: unknown;
    try { body = JSON.parse(Buffer.concat(chunks).toString("utf8")); } catch { res.writeHead(400).end(); return; }
    const server = new Server({ name: SERVER, version: "1" }, { capabilities: { tools: {} } });
    server.setRequestHandler(ListToolsRequestSchema, async () => ({ tools: native.mcpTools }));
    server.setRequestHandler(CallToolRequestSchema, async (r, extra) => native.call(r.params.name, r.params.arguments ?? {}, extra.signal));
    const transport = new StreamableHTTPServerTransport({ sessionIdGenerator: undefined, enableJsonResponse: true });
    res.on("close", () => { void transport.close(); void server.close(); });
    await server.connect(transport);
    await transport.handleRequest(req, res, body);
  }

  close() { void this.server?.then((s) => s.close()); }
}

// ---------------------------------------------------------------------------
// Sign-in: Antigravity's own `agy acp --login`, its code pasted back.

class Login {
  readonly id = randomUUID();
  readonly expires: NodeJS.Timeout;
  constructor(readonly home: string, readonly child: ChildProcess, readonly url: string, readonly output: () => string, onExpire: () => void) {
    this.expires = setTimeout(onExpire, LOGIN_TTL_MS).unref();
  }
}

const GOOGLE_AUTH = /^https:\/\/accounts\.google\.com\/o\/oauth2\/(?:v2\/)?auth\?\S+$/;
const CALLBACK = "https://antigravity.google/oauth-callback";

/** The code Antigravity's page showed, or that page's address with it. */
export function loginResponse(value: string): string | undefined {
  const v = value.trim();
  if (/^[\w./~-]{1,2048}$/.test(v)) return v;
  try {
    const url = new URL(v);
    if (`${url.origin}${url.pathname}` === CALLBACK && url.searchParams.getAll("code").length === 1 && v.length <= 4096) return v;
  } catch {}
  return undefined;
}

// ---------------------------------------------------------------------------

export type AntigravityOptions = { executable?: string; root?: string; holdMs?: number };

/** Every Antigravity account's agent on this node, and the threads' native sessions. */
export class Antigravity {
  readonly executable: string;
  readonly root: string;
  readonly holdMs: number;
  readonly runtimes = new Map<string, Promise<Runtime>>();
  readonly live = new Map<string, Native>();
  readonly mcp = new Mcp();
  private readonly logins = new Map<string, Login>();
  private readonly locks = new Map<string, Promise<unknown>>();

  constructor(options: AntigravityOptions = {}) {
    this.executable = options.executable ?? process.env.ANASTRO_ANTIGRAVITY_EXECUTABLE ?? "agy";
    this.root = options.root ?? process.env.ANASTRO_ANTIGRAVITY_HOME ?? join(tmpdir(), "anastro-antigravity");
    this.holdMs = options.holdMs ?? HOLD_MS;
  }

  private async runtime(account: string, credential: string): Promise<Runtime> {
    const { refresh } = credentialOf(credential);
    const existing = this.runtimes.get(account);
    if (existing) {
      const r = await existing.catch(() => undefined);
      if (r && r.refresh === refresh && r.acp.child.exitCode === null) return r;
      // Re-authenticated: the old sign-in's agent goes.
      if (this.runtimes.get(account) === existing) this.runtimes.delete(account);
      r?.stop();
    }
    const started = Runtime.start(this, account, credential);
    this.runtimes.set(account, started);
    started.catch(() => { if (this.runtimes.get(account) === started) this.runtimes.delete(account); });
    return started;
  }

  private async locked<T>(key: string, run: () => Promise<T>): Promise<T> {
    const before = this.locks.get(key) ?? Promise.resolve();
    const mine = before.catch(() => {}).then(run);
    this.locks.set(key, mine);
    try { return await mine; } finally { if (this.locks.get(key) === mine) this.locks.delete(key); }
  }

  /**
   * A Messages request. With `session` (a thread's own loop), the thread's native session carries on when the
   * request continues its conversation, and a fresh one replays Pi's when it doesn't. Without, or for a side
   * request (no tools: a summary, a title) while the thread's session lives, a one-off session answers it.
   */
  async messages(body: ClaudeRequest, account: string, credential: string, session: string | undefined, signal: AbortSignal): Promise<Response> {
    const writer = new Writer(body.model);
    const work = async () => {
      const runtime = await this.runtime(account, credential);
      const tools = body.tools ?? [];
      const key = session ? `${account}:${session}` : undefined;
      const live = key ? this.live.get(key) : undefined;
      const rest = live && live.runtime === runtime ? live.continues(body) : undefined;
      if (live && rest) return live.respond(body, rest, writer);
      if (key && (tools.length > 0 || !live)) {
        if (live) await live.close();
        const native = await runtime.open(key, tools, systemOf(body));
        this.live.set(key, native);
        return native.start(body, writer);
      }
      const native = await runtime.open("", tools, systemOf(body));
      try { await native.start(body, writer); } finally { await native.close(); }
    };
    const run = session ? this.locked(`${account}:${session}`, work) : work();
    const abort = () => writer.onCancel();
    signal.addEventListener("abort", abort, { once: true });
    run.catch((e) => writer.fail(e)).finally(() => signal.removeEventListener("abort", abort));
    return messagesResponse(writer.stream, body.stream === true, "Antigravity returned no message");
  }

  async models(account: string, credential: string): Promise<{ plan?: string; models: Model[] }> {
    const runtime = await this.runtime(account, credential);
    const models = await runtime.listModels();
    runtime.touch();
    return { plan: runtime.plan, models };
  }

  async login(): Promise<{ id: string; url: string }> {
    await mkdir(join(this.root, "logins"), { recursive: true, mode: 0o700 });
    const home = await mkdtemp(join(this.root, "logins", "l-"));
    const temp = join(home, "tmp");
    await mkdir(temp);
    const child = spawn(this.executable, [...agyArgs(home), "--login"], { cwd: temp, env: agyEnvironment(home, temp), stdio: ["pipe", "pipe", "pipe"] });
    let output = "";
    child.stdout!.setEncoding("utf8");
    child.stderr!.setEncoding("utf8");
    child.stdin!.on("error", () => {});
    child.stderr!.on("data", (d: string) => { output = (output + d).slice(-8_000); });
    const url = await new Promise<string>((resolve, reject) => {
      const timer = setTimeout(() => reject(new AntigravityError("api_error", "Antigravity's sign-in didn't print a link")), 30_000);
      child.stdout!.on("data", (d: string) => {
        output = (output + d).slice(-8_000);
        const link = output.split("\n").map((l) => l.trim()).find((l) => GOOGLE_AUTH.test(l));
        if (link) { clearTimeout(timer); resolve(link); }
      });
      child.once("error", (e) => { clearTimeout(timer); reject(new AntigravityError("api_error", `Antigravity didn't start: ${e.message}`)); });
      child.once("exit", () => { clearTimeout(timer); reject(new AntigravityError("api_error", `Antigravity's sign-in ended: ${output.trim().split("\n").at(-1) ?? ""}`)); });
    }).catch(async (e) => { child.kill("SIGKILL"); await rm(home, { recursive: true, force: true }); throw e; });
    const login = new Login(home, child, url, () => output, () => void this.cancelLogin(login.id));
    this.logins.set(login.id, login);
    return { id: login.id, url };
  }

  /** Give a login its code; once Antigravity has signed in, its sign-in file and the account's plan. */
  async loginCode(id: string, code: string): Promise<{ credential: string; plan?: string; email?: string }> {
    const login = this.logins.get(id);
    if (!login) throw new AntigravityError("invalid_request_error", "no such Antigravity sign-in; start again");
    const response = loginResponse(code);
    if (!response) throw new AntigravityError("invalid_request_error", "paste the code from Antigravity's page, or that page's whole address");
    this.logins.delete(id);
    clearTimeout(login.expires);
    try {
      const exited = new Promise<number | null>((r) => login.child.exitCode !== null ? r(login.child.exitCode) : login.child.once("exit", r));
      login.child.stdin!.write(`${response}\n`);
      const code = await Promise.race([exited, new Promise<"timeout">((r) => setTimeout(() => r("timeout"), 60_000).unref())]);
      if (code !== 0) {
        const last = login.output().trim().split("\n").filter(Boolean).at(-1) ?? "";
        throw new AntigravityError("authentication_error", code === "timeout" ? "Antigravity didn't finish signing in" : last || "Antigravity couldn't sign in");
      }
      const { json } = credentialOf(await readFile(join(login.home, ...TOKEN_FILE), "utf8"));
      // Prove the sign-in works, and learn its plan, the way any later use of it starts.
      const probe = `login:${randomUUID()}`;
      try {
        const runtime = await this.runtime(probe, json);
        const email = JSON.parse(json).id_token_email;
        return { credential: json, plan: runtime.plan, ...(typeof email === "string" ? { email } : {}) };
      } finally {
        (await this.runtimes.get(probe)?.catch(() => undefined))?.stop();
        this.runtimes.delete(probe);
        await rm(join(this.root, "accounts", createHash("sha256").update(probe).digest("hex").slice(0, 32)), { recursive: true, force: true });
      }
    } finally {
      login.child.kill("SIGKILL");
      await rm(login.home, { recursive: true, force: true });
    }
  }

  async cancelLogin(id: string) {
    const login = this.logins.get(id);
    if (!login) return;
    this.logins.delete(id);
    clearTimeout(login.expires);
    login.child.kill("SIGKILL");
    await rm(login.home, { recursive: true, force: true });
  }

  async stop() {
    for (const login of [...this.logins.keys()]) await this.cancelLogin(login);
    for (const r of this.runtimes.values()) (await r.catch(() => undefined))?.stop();
    this.mcp.close();
  }
}
