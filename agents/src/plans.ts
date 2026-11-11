// Plan mode and the agent's task list (§14.11). A thread is in `plan` or
// `build` mode. In plan mode the agent investigates and proposes: tools that
// change the work are refused (`planRefusal`), and it delivers its plan with
// `plan_propose`, which records it in the conversation's `anastro.plan`
// document with an `anastro.plan` entry and ends the run. In build mode it
// keeps a task list with `plan_update` (`anastro.todos` entries). The
// document is rewindable, so a rollback or a fork sees the plan and the tasks
// as of its entry.
import type { Context, JsonValue } from "@earendil-works/chord";
import { defineDoc, defineExtension, defineTool, type Extension, type ToolExecutionApi } from "@earendil-works/pi-durable";
import { arr, obj, oneOf, opt, str } from "@earendil-works/pi-schema";
import { refusal, text, type ToolDeps } from "./tools";

export type InteractionMode = "plan" | "build";

export type Plan = { id: string; callId: string; markdown: string; proposedAt: number };

export type TodoStatus = "pending" | "in_progress" | "completed";

export type Todos = { explanation?: string; steps: { step: string; status: TodoStatus }[]; updatedAt: number };

export type PlanState = { plan?: Plan; todos?: Todos };

export const PlanDoc = defineDoc<PlanState>({
  kind: "anastro.plan",
  version: 1,
  scope: "conversation",
  history: "rewindable",
  fork: "asOf",
  initial: () => ({}),
  checkpointWhen: () => true,
});

/** Tools that change the work; plan mode refuses them. */
const CHANGES = new Set(["machine_destroy", "machine_move", "fs_restore", "fs_checkpoint"]);

/**
 * Why `tool` can't run in this mode, or `undefined` when it can. In plan mode: the tools above, a committing `bash`,
 * an MCP tool its server doesn't mark read-only, and `plan_update`. In build mode: `plan_propose`.
 */
export function planRefusal(
  mode: InteractionMode,
  tool: string,
  opts: { commit?: boolean; readOnly?: boolean } = {},
): string | undefined {
  if (mode === "build") {
    return tool === "plan_propose"
      ? "plan_propose is for plan mode, and this thread is in build mode: do the work, and track it with plan_update"
      : undefined;
  }
  const refuse = (what: string) =>
    `plan mode: ${what} waits until the person implements the plan. Investigate with read-only commands ` +
    "(bash with commit: false) and propose the plan with plan_propose.";
  if (CHANGES.has(tool)) return refuse(`${tool} changes the work, which`);
  if (tool === "bash" && opts.commit === true) return refuse("a committing bash call changes the work, which");
  if (tool.startsWith("mcp__") && opts.readOnly !== true) return refuse(`${tool} isn't marked read-only, and it`);
  if (tool === "plan_update") return refuse("tracking tasks with plan_update");
  return undefined;
}

/** The `mode` section of the system prompt: plan mode's rules while in it, and a line saying it ended after. */
export function modeSection(mode: InteractionMode, shown: string | undefined): string | undefined {
  if (mode === "plan") return PLAN_PROMPT;
  return shown === undefined ? undefined : BUILD_PROMPT;
}

export const PLAN_PROMPT = [
  "# Plan mode",
  "",
  "You are in plan mode until the person switches the thread back to build mode. Work out a plan with them; " +
    "don't carry it out. A request to do the work, while in plan mode, is a request to plan it.",
  "",
  "Investigate first: read the code, configs and docs on the thread's machines, and run what tells you more " +
    "without changing tracked files (searches, `git log`, tests and builds whose only writes are caches and build " +
    "output). bash doesn't commit in plan mode; don't edit, format, generate or install into the workspace, don't " +
    "commit or push, and don't destroy, move or restore machines: those tools are refused. Create or attach a " +
    "machine if you need one to read on.",
  "",
  "Ask the person with user_ask about what you can't find out: intent, trade-offs, preferences. Don't ask what you " +
    "can find out yourself.",
  "",
  "When the plan is complete, so whoever implements it has no decisions left to make, call plan_propose with it " +
    "as markdown: a title (`# …`), a short summary, the changes grouped by area, how to test them, and the " +
    "assumptions you made. Concise; name files only where it avoids a mistake. That ends your turn: the person " +
    "implements it or asks you to refine it. A refined plan replaces the last one in full. Propose at most one " +
    "plan a turn, and don't ask whether to go ahead.",
].join("\n");

export const BUILD_PROMPT =
  "Plan mode is over: the thread is in build mode, and you may change files and machines again. For work of " +
  "several steps, keep a task list with plan_update.";

export function planTools(deps: ToolDeps): Extension {
  const refused = (api: ToolExecutionApi, tool: string) => {
    const info = deps.thread(api.conversationId);
    return info === undefined ? text("this conversation isn't a thread", true) : refusal(info, tool);
  };
  const propose = defineTool({
    name: "plan_propose",
    description:
      "Plan mode only: propose your plan to the person, as markdown starting with a `# Title`. It ends your turn; " +
      "they implement it or ask you to refine it. A new plan replaces the last one.",
    parameters: obj({ plan: str({ description: "The whole plan, markdown", minLength: 1 }) }),
    // A rerun after a restart finds the plan it recorded.
    replay: "safe",
    execute: async (args, api, context: Context) => {
      const no = refused(api, "plan_propose");
      if (no) return no;
      const id = await api.memo<string>("plan", crypto.randomUUID(), context);
      const conversationId = api.conversationId;
      await api.commit(async (tx) => {
        const doc = await tx.doc(PlanDoc, conversationId);
        if (doc.plan?.id === id) return;
        const plan: Plan = { id, callId: api.callId, markdown: args.plan.trim(), proposedAt: api.now() };
        doc.plan = plan;
        await tx.appendEntry(conversationId, { kind: "anastro.plan", data: plan as unknown as JsonValue });
      }, context);
      return { ...text("Plan proposed. The person will implement it or ask you to refine it."), control: { terminate: true } };
    },
  });
  const update = defineTool({
    name: "plan_update",
    description:
      "Keep your task list for the work: every step, each pending, in_progress or completed, with at most one " +
      "in_progress. Send the whole list each time; the person sees it as it changes.",
    parameters: obj({
      explanation: opt(str({ description: "What changed, briefly" })),
      steps: arr(
        obj({ step: str({ minLength: 1 }), status: oneOf(["pending", "in_progress", "completed"] as const) }),
        { minItems: 1, maxItems: 50 },
      ),
    }),
    replay: "safe",
    execute: async (args, api, context: Context) => {
      const no = refused(api, "plan_update");
      if (no) return no;
      if (args.steps.filter((s) => s.status === "in_progress").length > 1) return text("at most one step is in_progress", true);
      const conversationId = api.conversationId;
      const todos: Todos = {
        ...(args.explanation ? { explanation: args.explanation } : {}),
        steps: args.steps.map((s) => ({ step: s.step, status: s.status })),
        updatedAt: api.now(),
      };
      await api.commit(async (tx) => {
        const doc = await tx.doc(PlanDoc, conversationId);
        if (JSON.stringify(doc.todos?.steps) === JSON.stringify(todos.steps) && doc.todos?.explanation === todos.explanation) return;
        doc.todos = todos;
        await tx.appendEntry(conversationId, { kind: "anastro.todos", data: todos as unknown as JsonValue });
      }, context);
      const done = todos.steps.filter((s) => s.status === "completed").length;
      return text(`Plan updated: ${done} of ${todos.steps.length} complete.`);
    },
  });
  return defineExtension({ name: "anastro-plans", tools: [propose, update] as never });
}
