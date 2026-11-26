// The machine tools a thread works through (§14.3), calling the cluster API
// as the thread (§18.6). Tool names use `_` where the spec writes `.`
// (`machine.create` is `machine_create`): model providers allow only
// `[a-zA-Z0-9_-]` in function names.
//
// Every call carries the Pi `(thread, task)` of its tool call as its
// idempotency key, so a call retried after a crash is answered from the
// recorded result instead of running twice (§14.9, §14.10), and names its
// conversation and task so apid writes the checkpoint link (§14.5).
import type { Context, JsonValue } from "@earendil-works/chord";
import {
  defineExtension,
  defineTool,
  type Extension,
  type JsonObject,
  type ToolExecutionApi,
  type ToolExecutionResult,
} from "@earendil-works/pi-durable";
import { arr, bool, int, obj, opt, str } from "@earendil-works/pi-schema";
import type { Cluster } from "./anastrod/client";
import type { BashResult, Machine } from "./anastrod/machines";
import { allowed, requestApproval, type AllowRule } from "./approvals";

export type ThreadInfo = {
  thread: string;
  project: string;
  access: "supervised" | "full";
  plan_mode?: boolean;
  /** The assistant's threads go by its own rules (docs/assistant.md §6.3). */
  kind?: "thread" | "assistant_home" | "assistant_run";
};

export type ToolDeps = {
  /** The thread a conversation of this session belongs to. */
  thread(conversationId: number): ThreadInfo | undefined;
  cluster(thread: string): Cluster;
  allowRules(project: string): Promise<AllowRule[]>;
};

export const text = (t: string, isError = false): ToolExecutionResult => ({ output: [{ type: "text", text: t }], isError });

export class ToolError extends Error {}

export function headers(info: ThreadInfo, api: ToolExecutionApi) {
  return {
    "idempotency-key": `${info.thread}/${api.taskId}`,
    "x-anastro-thread-entry": `${api.conversationId}/${api.taskId}`,
  };
}

export async function unwrap<T>(res: { data?: T; error?: unknown; response: Response }): Promise<T> {
  if (res.error !== undefined || res.data === undefined) {
    const detail =
      typeof res.error === "object" && res.error !== null && "detail" in res.error
        ? String((res.error as { detail: unknown }).detail)
        : `${res.response.status} ${res.response.statusText}`;
    throw new ToolError(detail);
  }
  return res.data;
}

/** How long a call that can be repeated keeps trying while apid can't be reached. */
const RETRY = { attempts: 12, firstMs: 500, maxMs: 10_000 };

/** `call` again, backing off, while it can't reach apid; until the tool call is aborted. */
async function again<T>(context: Context, call: () => Promise<T>): Promise<T> {
  for (let attempt = 1; ; attempt++) {
    try {
      return await call();
    } catch (error) {
      const signal = context.abortSignal;
      if (signal?.aborted || attempt >= RETRY.attempts || error instanceof ToolError) throw error;
      const ms = Math.min(RETRY.firstMs * 2 ** (attempt - 1), RETRY.maxMs);
      await new Promise<void>((resolve) => {
        const timer = setTimeout(resolve, ms);
        signal?.addEventListener("abort", () => (clearTimeout(timer), resolve()), { once: true });
      });
      if (signal?.aborted) throw error;
    }
  }
}

/** One server-sent event of a bash call: `output` with `data`, or `result`. */
type BashEvent = { event: string; data: { type: string; data?: string } & Partial<BashResult> };

/** The events of a `text/event-stream` body, as they arrive. */
async function* sse(body: ReadableStream<Uint8Array>): AsyncGenerator<BashEvent> {
  const decoder = new TextDecoder();
  let buf = "";
  for await (const chunk of body as unknown as AsyncIterable<Uint8Array>) {
    buf += decoder.decode(chunk, { stream: true });
    for (let end = buf.indexOf("\n\n"); end >= 0; end = buf.indexOf("\n\n")) {
      const block = buf.slice(0, end);
      buf = buf.slice(end + 2);
      let event = "message";
      const data: string[] = [];
      for (const line of block.split("\n")) {
        if (line.startsWith("event:")) event = line.slice(6).trim();
        else if (line.startsWith("data:")) data.push(line.slice(5).replace(/^ /, ""));
      }
      if (data.length) yield { event, data: JSON.parse(data.join("\n")) };
    }
  }
}

/**
 * A bash call with its output streamed (§14.4): each chunk becomes the tool's running output as it comes, which the
 * UI shows under the call, then the result. A retry (the same idempotency key) gets apid's record, whose output comes
 * whole: only what wasn't shown yet is added.
 */
async function streamed(
  cluster: Cluster,
  id: string,
  body: { cmd: string; commit: boolean },
  head: Record<string, string>,
  api: ToolExecutionApi,
  context: Context,
): Promise<BashResult> {
  let shown = 0;
  return again(context, async () => {
    const res = await cluster.POST("/v1/machines/{id}/bash", {
      params: { path: { id } },
      body,
      headers: { ...head, accept: "text/event-stream" },
      signal: context.abortSignal,
      parseAs: "stream",
    });
    if (!res.response.ok || !res.response.body) {
      const detail = await res.response.text().catch(() => "");
      const problem = (() => {
        try {
          return (JSON.parse(detail) as { detail?: string }).detail;
        } catch {
          return undefined;
        }
      })();
      // A client error won't change on asking again; anything else (apid restarting) may.
      const message = problem ?? `${res.response.status} ${res.response.statusText}`;
      if (res.response.status >= 400 && res.response.status < 500) throw new ToolError(message);
      throw new Error(message);
    }
    let seen = 0;
    for await (const e of sse(res.response.body)) {
      if (e.event === "output" && typeof e.data.data === "string") {
        const chunk = e.data.data;
        const fresh = chunk.slice(Math.max(0, Math.min(chunk.length, shown - seen)));
        seen += chunk.length;
        if (fresh) {
          api.output(fresh);
          shown = Math.max(shown, seen);
        }
      } else if (e.event === "result") {
        const { type: _, ...result } = e.data;
        return result as unknown as BashResult;
      }
    }
    throw new Error("the bash call's stream ended without its result");
  });
}

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

/** A machine by ID, or by name among the project's machines. */
export async function resolve(cluster: Cluster, info: ThreadInfo, machine: string, context: Context): Promise<string> {
  if (UUID.test(machine)) return machine;
  const list = await unwrap(
    await cluster.GET("/v1/machines", { params: { query: { project: info.project } }, signal: context.abortSignal }),
  );
  const found = list.find((m) => m.name === machine);
  if (found === undefined) throw new ToolError(`no machine named ${machine} in this project`);
  return found.id;
}

const describe = (m: Machine) => `${m.name} (${m.id}): ${m.state}${m.host ? ` on ${m.host}` : ""}`;

type Gate = {
  tool: string;
  summary: string;
  args: JsonObject;
  subject: string;
  /** For the assistant's gate: what the tool says of itself. */
  description?: string;
  readOnly?: boolean;
  destructive?: boolean;
  /** One of the assistant's own tools: its action class. */
  class?: "read" | "self" | "delegate" | "outward" | "destructive";
};

/**
 * In supervised mode, ask a person first unless a project rule allows it; the assistant's threads ask its gate.
 * Returns an error result when denied, `undefined` to go ahead.
 */
export async function gate(deps: ToolDeps, info: ThreadInfo, api: ToolExecutionApi, context: Context, g: Gate) {
  if (info.kind === "assistant_home" || info.kind === "assistant_run") return assistantGate(deps, info, api, context, g);
  if (info.plan_mode && g.tool !== "bash") {
    return g.readOnly ? undefined : text("Plan mode only permits read-only tools.", true);
  }
  if (!info.plan_mode && info.access === "full") return undefined;
  if (!info.plan_mode && allowed(await deps.allowRules(info.project), g.tool, g.subject)) return undefined;
  const decision = await requestApproval(api, context, { tool: g.tool, summary: g.summary, args: g.args });
  if (decision.status === "approved") return undefined;
  const why = decision.reason !== undefined ? `\nThey sent this instead: ${decision.reason}` : "";
  return text(`denied by ${decision.decidedBy ?? "a person"}: ${g.summary}${why}`, true);
}

/** Auto-review's verdict on a call, as the thread's log shows it. */
export type AutoReview = {
  review: string;
  callId: string;
  tool: string;
  verdict: "approve" | "deny";
  reason: string;
  model: string | null;
};

/**
 * The assistant's rules for a call (§6.3, §6.4): act, ask its person first, or don't, as `apid` says after its
 * person's rules, what woke a run, and auto-review. When `apid` can't say, it asks.
 */
async function assistantGate(deps: ToolDeps, info: ThreadInfo, api: ToolExecutionApi, context: Context, g: Gate) {
  let verdict:
    | { verdict: "act" | "ask" | "deny"; reason?: string | null; reviewed: boolean; review?: string | null; model?: string | null }
    | undefined;
  try {
    const res = await deps.cluster(info.thread).POST("/v1/assistant/gate", {
      body: {
        call: headers(info, api)["idempotency-key"],
        tool: g.tool,
        summary: g.summary,
        args: g.args as Record<string, never>,
        description: g.description ?? "",
        subject: g.subject || null,
        read_only: g.readOnly ?? false,
        destructive: g.destructive ?? false,
        class: g.class ?? null,
      },
      signal: context.abortSignal,
    });
    if (res.data) verdict = res.data;
  } catch {
    verdict = undefined;
  }
  // What the reviewer decided goes in the thread's log beside the call (§6.3).
  if (verdict?.review && verdict.verdict !== "ask") {
    const review: AutoReview = {
      review: verdict.review,
      callId: api.callId,
      tool: g.tool,
      verdict: verdict.verdict === "act" ? "approve" : "deny",
      reason: verdict.reason ?? "",
      model: verdict.model ?? null,
    };
    await api.commit(async (tx) => {
      await tx.appendEntry(api.conversationId, { kind: "anastro.auto-review", data: review as unknown as JsonValue });
    }, context);
  }
  if (verdict?.verdict === "act") return undefined;
  if (verdict?.verdict === "deny") return text(`the reviewer stopped this: ${verdict.reason ?? "it didn't match what your person asked for"}`, true);
  const why = verdict?.reason ? `\n\nWhy it asks: ${verdict.reason}` : "";
  const decision = await requestApproval(api, context, { tool: g.tool, summary: `${g.summary}${why}`, args: g.args });
  if (decision.status === "approved") return undefined;
  const instead = decision.reason !== undefined ? `\nThey sent this instead: ${decision.reason}` : "";
  return text(`denied by ${decision.decidedBy ?? "your person"}: ${g.summary}${instead}`, true);
}

export function machineTools(deps: ToolDeps): Extension {
  const run = <A extends JsonObject>(
    body: (a: A, info: ThreadInfo, cluster: Cluster, api: ToolExecutionApi, context: Context) => Promise<ToolExecutionResult>,
  ) => {
    return async (args: A, api: ToolExecutionApi, context: Context): Promise<ToolExecutionResult> => {
      const info = deps.thread(api.conversationId);
      if (info === undefined) return text("this conversation isn't a thread", true);
      try {
        return await body(args, info, deps.cluster(info.thread), api, context);
      } catch (error) {
        if (error instanceof ToolError) return text(error.message, true);
        throw error;
      }
    };
  };

  const tools = [
    defineTool({
      name: "machine_create",
      description:
        "Create a machine (a sandbox with its own workspace) in this thread's project and attach it to this thread. " +
        "Only when no machine attached to this thread will do (machine_list): a spun-down one resumes on next use with what was installed and saved on it. " +
        "For a parallel workstream, fork a machine that's already set up rather than cloning and setting up again. " +
        "Spin it down when no work or service still needs it; keep requested dev servers, HMR and ongoing jobs running.",
      parameters: obj({
        name: opt(str()),
        fork: opt(
          str({
            description:
              "Machine ID or name to fork: the new machine starts from a snapshot of its /workspace taken now, with its environment and size " +
              "unless given here. Only /workspace is copied; packages installed with Nix outside it are not.",
          }),
        ),
        environment: opt(
          str({
            description:
              "Only a prebuilt guest image (a flake output made with anastro.lib.guestEnvironment, e.g. github:acme/envs#node), " +
              "never a package such as nixpkgs#bash. Use macos for a Tart VM or base for Linux. Omit to inherit project defaults. Install packages inside Linux machines with Nix.",
          }),
        ),
        capabilities: opt(arr(str({ description: "Required worker capability; [] overrides project defaults" }))),
        cpus: opt(int({ description: "default 2 on Linux, 4 on macOS" })),
        memory_mib: opt(int({ description: "default 4096; at least 1024 for a machine that installs packages with Nix" })),
        disk_gib: opt(int({ description: "default 20" })),
      }),
      execute: run(async (a, info, cluster, api, context) => {
        let environment = a.environment === "macos" ? { kind: "macos" as const } : a.environment === "base" ? { kind: "base" as const } : a.environment ? { kind: "nix" as const, flake: a.environment } : undefined;
        let fork: { from: string; capabilities?: string[]; cpus: number; memory_bytes: number; disk_bytes: number } | undefined;
        // Some models fill optional strings with "" rather than leave them out.
        if (a.fork) {
          const id = await resolve(cluster, info, a.fork, context);
          const source = await unwrap(await cluster.GET("/v1/machines/{id}", { params: { path: { id } }, signal: context.abortSignal }));
          const from = source.state === "running"
            ? (await unwrap(await cluster.POST("/v1/machines/{id}/checkpoint", { params: { path: { id } }, headers: headers(info, api), signal: context.abortSignal }))).fs_id
            : source.head;
          if (!from) throw new ToolError(`${source.name} has no snapshot to fork yet`);
          environment ??= source.environment;
          fork = { from, ...(source.capabilities ? { capabilities: source.capabilities } : {}), ...source.resources };
        }
        // The key makes a retry get the machine the first try made, so it can ask again.
        const m = await again(context, async () =>
          unwrap(
            await cluster.POST("/v1/machines", {
              body: {
                project: info.project,
                thread: info.thread,
                name: a.name || undefined,
                ...fork,
                ...(environment ? { environment } : {}),
                ...(a.capabilities !== undefined ? { capabilities: a.capabilities } : {}),
                ...(a.cpus !== undefined ? { cpus: a.cpus } : {}),
                ...(a.memory_mib !== undefined ? { memory_bytes: a.memory_mib * 2 ** 20 } : {}),
                ...(a.disk_gib !== undefined ? { disk_bytes: a.disk_gib * 2 ** 30 } : {}),
              },
              headers: headers(info, api),
              signal: context.abortSignal,
            }),
          ),
        );
        return text(`created ${describe(m)}`);
      }),
    }),
    defineTool({
      name: "machine_list",
      description: "Machines attached to this thread, and unattached machines in the project you may attach.",
      parameters: obj({}),
      replay: "safe",
      execute: run(async (_a, info, cluster, _api, context) => {
        const list = await unwrap(
          await cluster.GET("/v1/machines", { params: { query: { project: info.project } }, signal: context.abortSignal }),
        );
        const mine = list.filter((m) => m.thread === info.thread);
        const free = list.filter((m) => !m.thread && m.state !== "destroyed");
        const lines = [
          "attached:",
          ...(mine.length ? mine.map((m) => `  ${describe(m)}`) : ["  (none)"]),
          "unattached:",
          ...(free.length ? free.map((m) => `  ${describe(m)}`) : ["  (none)"]),
        ];
        return text(lines.join("\n"));
      }),
    }),
    defineTool({
      name: "machine_attach",
      description: "Attach an unattached machine in the project to this thread.",
      parameters: obj({ machine: str({ description: "machine ID or name" }) }),
      execute: run(async (a, info, cluster, api, context) => {
        const id = await resolve(cluster, info, a.machine, context);
        const m = await unwrap(
          await cluster.POST("/v1/machines/{id}/attach", {
            params: { path: { id } },
            body: { thread: info.thread },
            headers: headers(info, api),
            signal: context.abortSignal,
          }),
        );
        return text(`attached ${describe(m)}`);
      }),
    }),
    ...(["detach", "spin_down"] as const).map((action) =>
      defineTool({
        name: `machine_${action}`,
        description:
          action === "detach"
            ? "Let go of an attached machine. It keeps running until it's idle long enough to spin down."
            : "Checkpoint and stop an attached machine when no work or service still needs it. " +
              "It stays attached and resumes on next use; running processes stop.",
        parameters: obj({ machine: str({ description: "machine ID or name" }) }),
        execute: run(async (a, info, cluster, api, context) => {
          const id = await resolve(cluster, info, a.machine, context);
          const path = action === "detach" ? "/v1/machines/{id}/detach" : "/v1/machines/{id}/spin-down";
          const m = await unwrap(
            await cluster.POST(path, { params: { path: { id } }, headers: headers(info, api), signal: context.abortSignal }),
          );
          return text(`${action === "detach" ? "detached" : "spun down"} ${describe(m)}`);
        }),
      }),
    ),
    defineTool({
      name: "machine_destroy",
      description: "Destroy an attached machine. Its snapshots follow the retention rules.",
      parameters: obj({ machine: str({ description: "machine ID or name" }) }),
      execute: run(async (a, info, cluster, api, context) => {
        const id = await resolve(cluster, info, a.machine, context);
        const denied = await gate(deps, info, api, context, {
          tool: "machine_destroy",
          summary: `destroy machine ${a.machine}`,
          args: a,
          subject: id,
        });
        if (denied) return denied;
        const m = await unwrap(
          await cluster.DELETE("/v1/machines/{id}", { params: { path: { id } }, headers: headers(info, api), signal: context.abortSignal }),
        );
        return text(`destroyed ${describe(m)}`);
      }),
    }),
    defineTool({
      name: "machine_move",
      description: "Move an attached machine to another host, or to a Mac with a capability.",
      parameters: obj({
        machine: str({ description: "machine ID or name" }),
        selector: str({ description: "host name or capability, e.g. macos" }),
      }),
      execute: run(async (a, info, cluster, api, context) => {
        const id = await resolve(cluster, info, a.machine, context);
        const m = await unwrap(
          await cluster.POST("/v1/machines/{id}/move", {
            params: { path: { id } },
            body: { selector: a.selector },
            headers: headers(info, api),
            signal: context.abortSignal,
          }),
        );
        return text(`moved ${describe(m)}`);
      }),
    }),
    ...(["commit", "branch"] as const).map((action) => defineTool({
      name:`git_${action}`,
      description:action === "commit" ? "Commit staged regular files in a machine repository. Uses GitHub's signed API by default and synchronizes local HEAD, preserving unstaged changes. The branch must already be pushed. Honors the org's unsigned mode. Asks for approval in supervised threads." : "Create and switch to a branch using the org prefix and this thread's ID, or a supplied slug.",
      parameters:obj({machine:str(),cwd:opt(str({description:"repository directory, default /workspace"})),message:opt(str()),slug:opt(str())}),
      execute:run(async (a,info,cluster,api,context) => {
        if (action === "commit" && !a.message?.trim()) return text("supply a commit message",true);
        const quote = (value:string) => "'" + value.replaceAll("'", "'\"'\"'") + "'";
        const cmd = `cd ${quote(a.cwd ?? "/workspace")} && git anastro-${action}${action === "commit" ? ` ${quote(a.message!)}` : a.slug ? ` ${quote(a.slug)}` : ""}`;
        const id = await resolve(cluster,info,a.machine,context);
        const denied = await gate(deps,info,api,context,{tool:`git_${action}`,summary:cmd,args:a,subject:a.machine});
        if (denied) return denied;
        const result = await streamed(cluster,id,{cmd,commit:true},headers(info,api),api,context);
        return text(result.output,result.exit_code !== 0);
      }),
    })),
    defineTool({
      name: "bash",
      description:
        "Run a shell command on an attached machine. By default it checkpoints the machine's files afterwards " +
        "(commit) and returns the exit code, output and the snapshots before and after.",
      parameters: obj({
        machine: str({ description: "machine ID or name" }),
        command: str(),
        commit: opt(bool({ description: "checkpoint afterwards (default true)" })),
      }),
      execute: run(async (a, info, cluster, api, context) => {
        const id = await resolve(cluster, info, a.machine, context);
        const denied = await gate(deps, info, api, context, {
          tool: "bash",
          summary: `${a.machine}$ ${a.command}`,
          args: a,
          subject: a.command,
        });
        if (denied) return denied;
        // Aborting the request (an interrupt-mode steer, §14.6) is how the command is interrupted: apid sends
        // SIGINT, then SIGKILL after `steer_grace`, and checkpoints what it left.
        // The call carries its idempotency key, so when apid goes away mid-call (a restart) asking again returns
        // what was recorded and never runs the command twice (§14.10).
        const r = await streamed(cluster, id, { cmd: a.command, commit: a.commit ?? true }, headers(info, api), api, context);
        await api.details({ exit_code: r.exit_code ?? null, fs_before: r.fs_before ?? null, fs_after: r.fs_after ?? null }, context);
        const status = r.interrupted ? "interrupted" : `exit ${r.exit_code}`;
        const fs = r.fs_after ? `\n[${status}; fs_before ${r.fs_before ?? "-"}, fs_after ${r.fs_after}]` : `\n[${status}]`;
        return { ...text(r.output + fs, r.exit_code !== 0), details: r as unknown as JsonValue };
      }),
    }),
    defineTool({
      name: "fs_checkpoint",
      description: "Snapshot an attached machine's files now, without running a command.",
      parameters: obj({ machine: str({ description: "machine ID or name" }) }),
      replay: "safe",
      execute: run(async (a, info, cluster, api, context) => {
        const id = await resolve(cluster, info, a.machine, context);
        const r = await unwrap(
          await cluster.POST("/v1/machines/{id}/checkpoint", {
            params: { path: { id } },
            headers: headers(info, api),
            signal: context.abortSignal,
          }),
        );
        return text(`checkpointed ${a.machine}: ${r.fs_id}`);
      }),
    }),
    defineTool({
      name: "fs_diff",
      description: "Compare two snapshots of an attached machine (to defaults to its head).",
      parameters: obj({ machine: str({ description: "machine ID or name" }), from: str(), to: opt(str()) }),
      replay: "safe",
      execute: run(async (a, info, cluster, _api, context) => {
        const id = await resolve(cluster, info, a.machine, context);
        const r = await unwrap(
          await cluster.GET("/v1/machines/{id}/diff", {
            params: { path: { id }, query: { from: a.from, ...(a.to ? { to: a.to } : {}) } },
            signal: context.abortSignal,
          }),
        );
        return text(r.diff || "(no changes)");
      }),
    }),
    defineTool({
      name: "fs_restore",
      description: "Remount an earlier snapshot of an attached machine (on a new branch; the current one is kept).",
      parameters: obj({ machine: str({ description: "machine ID or name" }), fs_id: str() }),
      execute: run(async (a, info, cluster, api, context) => {
        const id = await resolve(cluster, info, a.machine, context);
        const denied = await gate(deps, info, api, context, {
          tool: "fs_restore",
          summary: `restore ${a.machine} to ${a.fs_id}`,
          args: a,
          subject: a.fs_id,
        });
        if (denied) return denied;
        const m = await unwrap(
          await cluster.POST("/v1/machines/{id}/restore", {
            params: { path: { id } },
            body: { fs_id: a.fs_id },
            headers: headers(info, api),
            signal: context.abortSignal,
          }),
        );
        return text(`restored ${describe(m)}`);
      }),
    }),
  ];

  return defineExtension({ name: "anastro-machines", tools: tools as never });
}

/** The project's GitHub repositories, for the system prompt, so the agent clones them without asking. */
export function reposPrompt(repos: { repo: string; write: boolean }[] | undefined): string | undefined {
  if (!repos?.length) return undefined;
  const list = repos.map((r) => `${r.repo} (${r.write ? "read and write" : "read only"})`).join(", ");
  return (
    `This project's GitHub repositories: ${list}. When a request is about the project's code, use these rather than ` +
    "asking for a URL. Clone into a machine with `git clone https://github.com/<owner>/<name>.git`: git and gh are " +
    "already authorized for these repositories, so don't look for, ask for or set a token (gh's token is a " +
    "placeholder; Anastro adds the real one outside the machine). Run gh inside a clone, or pass " +
    "`--repo <owner>/<name>`; it works for these repositories only. With gh you can read anything in them, and where " +
    "you can write, create, edit, label and comment on issues and pull requests, and review with comments or " +
    "requested changes. Merging, approving and closing pull requests are left to people, so don't try. Open pull " +
    "requests with pull_request_open, which links them to this thread, and link any you open otherwise with " +
    "pull_request_link. If GitHub answers \"Resource not accessible by integration\" for issues, the project's GitHub " +
    "App installation hasn't been granted them: say so rather than retrying. ANASTRO_GIT_SLUG is the default " +
    "branch slug, not a repository."
  );
}

/** The system prompt section that tells the agent how to treat machines (§14.3). */
export const MACHINES_PROMPT =
  "You work on machines: sandboxes with their own workspace. A new thread has none; create one with " +
  "machine_create, or attach an unattached one, when you need to run anything. Reuse the machines already attached " +
  "to this thread for follow-up requests, even a new topic, and even when spun down (they resume on next use with " +
  "the tools you installed and the files you saved): name the machine in your call and it starts again. Create " +
  "another only for parallel work, a different environment or capabilities, or a clean machine the user asks for. " +
  "For parallel workstreams on the same code, set up one machine (clone, install dependencies) and then fork it " +
  "(machine_create with fork) for each, rather than cloning and installing on every new machine. " +
  "Name machines for the thread's work, not one step of it. Every committing bash call " +
  "snapshots the machine's files. Don't spin machines down at the end of a reply: the user's next message " +
  "usually needs the same machine, and a machine nobody uses for 15 minutes is spun down on its own. Use " +
  "machine_spin_down only when the user asks, or on a machine this thread won't use again (a fork whose parallel " +
  "work is done). Keep machines attached for user-requested dev servers, HMR, previews and ongoing work, including " +
  "across replies and while awaiting feedback. Linux machines come with python3, uv, node and npm, gcc and make, ripgrep, fd, jq, sqlite3, git " +
  "and gh, curl and wget, zip, rsync, tmux and vim. For Python packages use uv (`uv venv` and `uv pip install`, or " +
  "`uv run --with <pkg>`): there's no pip outside a virtualenv, and uv's Python runs prebuilt wheels. Prebuilt " +
  "Linux binaries run as they are. Every machine has Nix with flakes: get anything else with " +
  "`nix shell nixpkgs#<pkg> -c <cmd>` or `nix profile install nixpkgs#<pkg>` inside it, rather than through " +
  "machine_create's environment. Use git_branch before changing a repository to name branches with the org prefix. Use git_commit for staged changes; it publishes a GitHub-verified commit unless the org chose unsigned commits. A message in <activity> tags isn't from the person " +
  "talking to you: it says what someone did to one of your machines outside this thread (saved a file, used a " +
  "terminal, ran a command, spun it down, detached it). It isn't a request; take it into account, and read again " +
  "any files it says changed before you edit them.";
