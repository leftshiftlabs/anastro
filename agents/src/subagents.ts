// Sub-agents (§14.16): the agent hands part of its work to threads of its
// own, each in a fresh context on any model the org's accounts serve (Claude
// to Codex and back), and waits for their answers. Each call goes through
// apid with the thread's token; a retried spawn starts no second one.
import type { Context } from "@earendil-works/chord";
import {
  defineExtension,
  defineTool,
  type Extension,
  type JsonObject,
  type ToolExecutionApi,
  type ToolExecutionResult,
} from "@earendil-works/pi-durable";
import { arr, int, obj, oneOf, opt, str } from "@earendil-works/pi-schema";
import type { Cluster } from "./anastrod/client";
import type { components } from "./anastrod/cluster";
import { headers, text, type ThreadInfo, ToolError, type ToolDeps, unwrap } from "./tools";

type Subagent = components["schemas"]["Subagent"];

/** How long one read of a sub-agent waits, at most (apid's limit). */
const POLL_SECS = 50;
/** An answer as the tool result shows it, at most. */
const ANSWER_MAX = 12_000;

const settled = (s: Subagent) => s.status === "done" || s.status === "failed" || s.status === "cancelled";

/** One line about a sub-agent, then its answer. */
export function report(s: Subagent): string {
  const head = `${s.thread.title} (${s.thread.id}) on ${s.thread.model ?? "the default model"}: ${s.status}`;
  const lines = [head];
  if (s.status === "waiting") lines.push("  waiting on a person: an approval or a question in its thread");
  if (s.failure) lines.push(`  failed: ${s.failure}`);
  if (s.returned?.length) lines.push(`  gave back the machines you lent it: ${s.returned.join(", ")}`);
  if (s.machines.length) lines.push(`  its machines: ${s.machines.join(", ")}`);
  if (s.answer) {
    const answer = s.answer.length > ANSWER_MAX ? `${s.answer.slice(0, ANSWER_MAX)}\n[… cut at ${ANSWER_MAX} characters]` : s.answer;
    lines.push(`  answer:\n${answer.replace(/^/gm, "    ")}`);
  }
  return lines.join("\n");
}

export const SUBAGENTS_PROMPT =
  "You can hand self-contained parts of the work to sub-agents: agent_spawn starts one in a context of its own " +
  "(it doesn't see this conversation, so give it everything it needs in its task) on any model the org serves " +
  "(agent_models lists them; another provider's model is fine, e.g. a Codex model for a focused change while you " +
  "plan). Start several for parallel work, then agent_wait for their answers. Each gets stopped copies of your " +
  "machines, so its changes don't reach yours: have it push a branch or report back, or lend it a machine to work on " +
  "directly (lend), which comes back when it's done. The main thread normally owns persistent dev servers, HMR " +
  "and ongoing jobs, and processes the sub-agents' results. When delegating, include any services or jobs that " +
  "must stay alive. If you are a sub-agent, save your results and spin down machines you no longer need, then " +
  "return findings, data and artifact locations to your parent for processing. Preserve work the parent still " +
  "needs running, including on lent machines. Leave persistent services to the main thread unless it explicitly " +
  "delegates their management; " +
  "report any service left running with its machine, URL or port, and how to stop it.";

export function subagentTools(deps: ToolDeps): Extension {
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
  const one = (cluster: Cluster, info: ThreadInfo, child: string, wait: number, context: Context) =>
    cluster.GET("/v1/threads/{id}/subagents/{child}", {
      params: { path: { id: info.thread, child }, query: { wait_secs: wait } },
      signal: context.abortSignal,
    });

  const tools = [
    defineTool({
      name: "agent_models",
      description: "The models you can start a sub-agent on: every model the org's inference accounts serve, with the kind of account.",
      parameters: obj({}),
      replay: "safe",
      execute: run(async (_a, _info, cluster, _api, context) => {
        const list = await unwrap(await cluster.GET("/v1/inference/models", { signal: context.abortSignal }));
        const lines = list.data.map((m) => `${m.id} (${m.account_kind}, ${m.owned_by})`);
        return text(lines.length ? lines.join("\n") : "no models: the org has no inference account linked");
      }),
    }),
    defineTool({
      name: "agent_spawn",
      description:
        "Start a sub-agent: a thread of its own, in a fresh context, given `task` as its first message. It works " +
        "while you go on; agent_wait gets its answer. `model` is any of agent_models (another provider's is fine); " +
        "yours by default. It gets stopped copies of your machines (`machines: none` for none), and `lend` hands it " +
        "some of yours until it's done.",
      parameters: obj({
        task: str({ minLength: 1, description: "Everything it needs: it doesn't see this conversation" }),
        model: opt(str()),
        title: opt(str({ description: "Short; the task's first line by default" })),
        effort: opt(oneOf(["minimal", "low", "medium", "high", "xhigh", "max"] as const)),
        machines: opt(oneOf(["copy", "none"] as const)),
        lend: opt(arr(str(), { description: "Machines of yours (names or IDs) it works on directly until it's done" })),
      }),
      replay: "safe",
      execute: run(async (a, info, cluster, api, context) => {
        const s = await unwrap(
          await cluster.POST("/v1/threads/{id}/subagents", {
            params: { path: { id: info.thread } },
            body: {
              task: a.task,
              ...(a.model ? { model: a.model } : {}),
              ...(a.title ? { title: a.title } : {}),
              ...(a.effort ? { effort: a.effort } : {}),
              ...(a.machines ? { machines: a.machines } : {}),
              ...(a.lend?.length ? { lend: a.lend } : {}),
            },
            headers: headers(info, api),
            signal: context.abortSignal,
          }),
        );
        return text(`started ${report(s)}\nWait for it with agent_wait (id ${s.thread.id}).`);
      }),
    }),
    defineTool({
      name: "agent_wait",
      description:
        "Wait for sub-agents to finish (done, failed or cancelled) and get their answers. Returns when all have, or " +
        "after `timeout_secs` (default 1800) with where each is. One waiting on a person is still at work.",
      parameters: obj({
        ids: arr(str(), { minItems: 1, maxItems: 20 }),
        timeout_secs: opt(int({ minimum: 1, maximum: 7200 })),
      }),
      replay: "safe",
      execute: run(async (a, info, cluster, _api, context) => {
        const deadline = Date.now() + (a.timeout_secs ?? 1800) * 1000;
        const latest = new Map<string, Subagent>();
        for (;;) {
          for (const id of a.ids) {
            const known = latest.get(id);
            if (known && settled(known)) continue;
            const left = Math.max(0, Math.floor((deadline - Date.now()) / 1000));
            // The first still at work waits; the rest are read as they are.
            const wait = [...latest.values()].some((s) => !settled(s)) ? 0 : Math.min(POLL_SECS, left);
            latest.set(id, await unwrap(await one(cluster, info, id, wait, context)));
          }
          const all = a.ids.map((id) => latest.get(id)!);
          if (all.every(settled) || Date.now() >= deadline) {
            const head = all.every(settled) ? "" : "Still at work when the wait ran out; agent_wait again to keep waiting.\n\n";
            return text(head + all.map(report).join("\n\n"));
          }
          // All read once with no wait: wait on the first still at work.
          const working = all.find((s) => !settled(s))!;
          const left = Math.max(0, Math.floor((deadline - Date.now()) / 1000));
          latest.set(working.thread.id, await unwrap(await one(cluster, info, working.thread.id, Math.min(POLL_SECS, left), context)));
        }
      }),
    }),
    defineTool({
      name: "agent_message",
      description: "Send one of your sub-agents a message: it takes it up after what it's doing, or at once if it's done.",
      parameters: obj({ id: str(), message: str({ minLength: 1 }) }),
      replay: "safe",
      execute: run(async (a, info, cluster, api, context) => {
        const s = await unwrap(
          await cluster.POST("/v1/threads/{id}/subagents/{child}/messages", {
            params: { path: { id: info.thread, child: a.id } },
            body: { message: a.message },
            headers: headers(info, api),
            signal: context.abortSignal,
          }),
        );
        return text(`sent; ${report(s)}`);
      }),
    }),
    defineTool({
      name: "agent_cancel",
      description: "Stop one of your sub-agents' work; machines you lent it come back. A message starts it again.",
      parameters: obj({ id: str() }),
      replay: "safe",
      execute: run(async (a, info, cluster, _api, context) => {
        const s = await unwrap(
          await cluster.POST("/v1/threads/{id}/subagents/{child}/cancel", {
            params: { path: { id: info.thread, child: a.id } },
            signal: context.abortSignal,
          }),
        );
        return text(report(s));
      }),
    }),
    defineTool({
      name: "agent_list",
      description: "Your sub-agents, oldest first: where each is, and its answer once it has one.",
      parameters: obj({}),
      replay: "safe",
      execute: run(async (_a, info, cluster, _api, context) => {
        const list = await unwrap(
          await cluster.GET("/v1/threads/{id}/subagents", { params: { path: { id: info.thread } }, signal: context.abortSignal }),
        );
        return text(list.length ? list.map(report).join("\n\n") : "no sub-agents yet");
      }),
    }),
  ];
  return defineExtension({ name: "anastro-subagents", tools: tools as never });
}
