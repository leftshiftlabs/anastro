// An in-memory anastrod for the sidecar's tests (§16.3): the machine API of
// §15.5, in the fields the tools read, recording each call.
import { anastrod, type Cluster } from "../anastrod/client";
import type { components } from "../anastrod/cluster";

type McpTool = components["schemas"]["McpTool"];
type McpCallResult = components["schemas"]["McpCallResult"];
type Subagent = components["schemas"]["Subagent"];

/** The machine fields the tools read; the fake keeps no more. */
export type FakeMachine = {
  id: string;
  name: string;
  project: string;
  state: string;
  host?: string | null;
  thread?: string | null;
  head?: string | null;
  environment?: unknown;
  capabilities?: string[];
  resources?: { cpus: number; memory_bytes: number; disk_bytes: number };
};
type FakeBash = {
  exit_code: number | null;
  output: string;
  /** Streamed as these chunks (their join is `output`); `output` as one otherwise. */
  chunks?: string[];
  fs_before?: string | null;
  fs_after?: string | null;
  interrupted?: boolean;
};

export type Call = { method: string; path: string; body: unknown; headers: Record<string, string> };

export class FakeAnastrod {
  readonly machines = new Map<string, FakeMachine>();
  readonly calls: Call[] = [];
  /** Recorded bash results by idempotency key, as apid keeps them. */
  readonly results = new Map<string, FakeBash>();
  executions = 0;
  /** Awaited after a streamed bash call's first chunk: the command is still running meanwhile. */
  between: () => Promise<void> = async () => {};
  /** Lose this many bash responses after running the command, as a restarting apid does. */
  dropBashResponses = 0;
  /** What a bash command does; may wait on `signal` (an interrupt aborts the request). */
  bash: (cmd: string, signal: AbortSignal | null) => Promise<FakeBash> = async (cmd) => ({
    exit_code: 0,
    output: `ran ${cmd}\n`,
    fs_before: "snap-1",
    fs_after: "snap-2",
  });
  /** MCP tools every thread gets (§19.9), and what a call answers. */
  mcpTools: McpTool[] = [];
  /** The servers a thread can't use. */
  mcpUnavailable: (thread: string) => { server: string; reason: string }[] = () => [];
  mcpCall: (server: string, tool: string, args: unknown) => McpCallResult = (_s, tool, args) => ({
    content: [{ type: "text", text: `${tool} ${JSON.stringify(args)}` }],
    is_error: false,
  });
  /** Sub-agents by ID; one is done once `answers` has its answer. */
  readonly subagents = new Map<string, Subagent>();
  readonly answers = new Map<string, string>();
  /** The project's notes, and whether agents may read them. */
  notes = { text: "", agent_access: false };
  /** The project's boards as its threads see them; undefined when boards are off. */
  boards: { id: string; name: string; columns: { id: string; name: string; position: number; cards: number; step?: { prompt: string; advance: string } }[] }[] | undefined;
  /** The cards on them. */
  cards: { id: string; column: string; position: number; title: string; description: string; pull_requests: []; created_at: string; updated_at: string; step?: string; thread?: unknown }[] = [];
  /** The models `GET /v1/inference/models` lists. */
  models = [{ id: "claude-opus-4-6", account_kind: "anthropic" }, { id: "gpt-5-codex", account_kind: "openai" }];
  private seq = 0;

  private subagent(parent: string, child: string | undefined, action: string | undefined, request: Request, body: unknown, key: string | undefined): Response {
    const now = (s: Subagent): Subagent => {
      const answer = this.answers.get(s.thread.id);
      if (answer !== undefined && s.status === "running") return { ...s, status: "done", answer };
      return s;
    };
    if (child === undefined) {
      if (request.method === "GET") return this.json(200, [...this.subagents.values()].filter((s) => s.thread.spawned_by === parent).map(now));
      const existing = [...this.subagents.values()].find((s) => s.thread.spawned_by === parent && key && s.thread.title.endsWith(`#${key}`));
      if (existing) return this.json(200, now(existing));
      const b = body as { task: string; model?: string; title?: string };
      const id = crypto.randomUUID();
      const s = {
        thread: { id, title: `${b.title ?? b.task.split("\n")[0]}#${key ?? id}`, model: b.model ?? "test-model", spawned_by: parent },
        status: "running",
        answer: null,
        failure: null,
        machines: [],
        returned: [],
      } as unknown as Subagent;
      this.subagents.set(id, s);
      return this.json(201, s);
    }
    const s = this.subagents.get(child);
    if (s === undefined || s.thread.spawned_by !== parent) return this.json(404, { detail: "no such sub-agent of this thread" });
    if (action === "cancel") this.subagents.set(child, { ...s, status: "cancelled" });
    return this.json(200, now(this.subagents.get(child)!));
  }

  client(thread: string, token = `token-${thread}`): Cluster {
    return anastrod({
      baseUrl: "http://anastrod.test",
      token: async () => token,
      fetch: ((input: Request, init?: RequestInit) => this.handle(input, init?.signal ?? input.signal)) as unknown as typeof fetch,
    });
  }

  /** A bash call's `text/event-stream`: its output in chunks, then its result. */
  private sse(chunks: string[], result: FakeBash) {
    const enc = new TextEncoder();
    const event = (name: string, data: unknown) => enc.encode(`event: ${name}\ndata: ${JSON.stringify(data)}\n\n`);
    const between = this.between;
    const body = new ReadableStream<Uint8Array>({
      async start(c) {
        for (const [i, data] of chunks.entries()) {
          if (data) c.enqueue(event("output", { type: "output", stream: "stdout", data }));
          if (i === 0) await between();
        }
        const { chunks: _, ...r } = result;
        c.enqueue(event("result", { type: "result", run: "r1", signal: null, replayed: false, interrupted: false, ...r }));
        c.close();
      },
    });
    return new Response(body, { status: 200, headers: { "content-type": "text/event-stream" } });
  }

  private json(status: number, body: unknown) {
    return new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
  }

  private async handle(request: Request, signal: AbortSignal): Promise<Response> {
    const url = new URL(request.url);
    const body = request.method === "GET" || request.method === "DELETE" ? undefined : await request.json().catch(() => undefined);
    const headers = Object.fromEntries(request.headers.entries());
    this.calls.push({ method: request.method, path: url.pathname + url.search, body, headers });
    const parts = url.pathname.split("/").filter(Boolean); // v1 machines {id} {action}
    if (parts[1] === "threads" && parts[3] === "mcp") {
      if (parts[4] === "tools") return this.json(200, { tools: this.mcpTools, unavailable: this.mcpUnavailable(parts[2]!) });
      const b = body as { server: string; tool: string; arguments: unknown };
      return this.json(200, this.mcpCall(b.server, b.tool, b.arguments));
    }
    if (parts[1] === "projects" && parts[3] === "notes") {
      if (!this.notes.agent_access) return this.json(403, { detail: "the project's notes are off for agents" });
      return this.json(200, { ...this.notes, can_edit: false, updated_by: "frank" });
    }
    if (parts[1] === "threads" && parts[3] === "board") {
      if (this.boards === undefined) return this.json(409, { type: "urn:anastro:problem:boards-off", detail: "boards are off for this project" });
      const card = (key: string) => this.cards.find((c) => c.id === key);
      if (parts[4] === undefined) return this.json(200, { boards: this.boards, cards: [] });
      if (parts[4] === "boards") {
        const b = this.boards.find((x) => x.id === parts[5] || x.name === decodeURIComponent(parts[5]!));
        return b ? this.json(200, { board: b, cards: this.cards }) : this.json(404, { detail: "no such board" });
      }
      if (parts[4] === "step-done") return this.json(200, { cards: this.cards.filter((c) => c.step === "running").map((c) => ({ ...c, step: "done" })) });
      if (parts[4] === "cards" && parts[5] === undefined) {
        const b = body as { title: string; description?: string; start?: boolean };
        const c = { id: crypto.randomUUID(), column: this.boards[0]!.columns[0]!.id, position: 0, title: b.title, description: b.description ?? "", pull_requests: [] as [], created_at: "2026-11-17T00:00:00Z", updated_at: "2026-11-17T00:00:00Z" };
        this.cards.push(c);
        return this.json(201, { card: c });
      }
      const c = card(parts[5]!);
      if (c === undefined) return this.json(404, { detail: "no such card" });
      if (parts[6] === "move" || parts[6] === "start" || parts[6] === undefined) return this.json(200, parts[6] === undefined ? c : { card: c });
      if (parts[6] === "read") return this.json(200, { card: c, answer: "Done.", messages: [{ role: "assistant", text: "Done." }] });
      return this.json(200, c);
    }
    if (parts[1] === "inference" && parts[2] === "models") {
      return this.json(200, { object: "list", data: this.models.map((m) => ({ ...m, object: "model", owned_by: m.account_kind, account: crypto.randomUUID() })) });
    }
    if (parts[1] === "threads" && parts[3] === "subagents") {
      return this.subagent(parts[2]!, parts[4], parts[5], request, body, headers["idempotency-key"]);
    }
    if (parts[1] === "threads" && parts[3] === "pull-requests") {
      const b = body as { url?: string; repo?: string; head?: string; title?: string };
      if (parts[4] === "open") {
        const number = 39 + this.calls.filter((c) => c.path.endsWith("/pull-requests/open")).length;
        const repo = b.repo ?? "acme/api";
        return this.json(200, { repo, number, url: `https://github.com/${repo}/pull/${number}`, source: "created" });
      }
      if (parts[4] === undefined) {
        const [repo = "acme/api", n = "1"] = (b.url ?? "").replace(/^https:\/\/github\.com\//, "").split(/#|\/pull\//);
        return this.json(200, { repo, number: Number(n), url: `https://github.com/${repo}/pull/${n}`, source: "agent", summary: { title: "Linked" } });
      }
      if (parts[7] === "comments") return this.json(200, {acting_as:{kind:"app",login:"anastro-test[bot]",can_act:true}});
      return this.json(200, body);
    }
    if (parts[0] !== "v1" || parts[1] !== "machines") return this.json(404, { detail: "not found" });
    const id = parts[2];
    const action = parts[3];
    if (id === undefined) {
      if (request.method === "GET") {
        const project = url.searchParams.get("project");
        return this.json(200, [...this.machines.values()].filter((m) => !project || m.project === project));
      }
      const b = body as { project: string; name?: string; thread?: string };
      const m: FakeMachine = {
        id: crypto.randomUUID(),
        name: b.name ?? `m${++this.seq}`,
        project: b.project,
        state: "running",
        host: "cp1",
        thread: b.thread ?? null,
        head: null,
      };
      this.machines.set(m.id, m);
      return this.json(201, m);
    }
    const m = this.machines.get(id);
    if (m === undefined) return this.json(404, { detail: `no machine ${id}` });
    switch (action) {
      case undefined:
        if (request.method === "DELETE") m.state = "destroyed";
        return this.json(200, m);
      case "attach":
        m.thread = (body as { thread: string }).thread;
        return this.json(200, m);
      case "detach":
        m.thread = null;
        return this.json(200, m);
      case "spin-down":
        m.state = "stopped";
        return this.json(200, m);
      case "bash": {
        const key = headers["idempotency-key"] ?? "";
        const stream = (headers.accept ?? "").includes("text/event-stream");
        const recorded = this.results.get(key);
        // A replay, as apid sends it: the whole output at once, then the result.
        if (recorded) return stream ? this.sse([recorded.output], recorded) : this.json(200, recorded);
        this.executions++;
        const result = await this.bash((body as { cmd: string }).cmd, signal);
        this.results.set(key, result);
        m.head = result.fs_after ?? m.head;
        if (this.dropBashResponses > 0) {
          this.dropBashResponses--;
          throw new TypeError("fetch failed: the connection was reset");
        }
        return stream ? this.sse(result.chunks ?? [result.output], result) : this.json(200, result);
      }
      case "checkpoint":
        return this.json(200, { fs_id: `snap-${++this.seq}` });
      case "restore":
        m.head = (body as { fs_id: string }).fs_id;
        return this.json(200, m);
      default:
        return this.json(404, { detail: "not found" });
    }
  }
}
