// The agent's task list (§14.11): it keeps one with `todo_update`, recorded in
// the conversation's `anastro.plan` document with an `anastro.todos` entry. The
// document is rewindable, so a rollback or a fork sees the tasks as of its
// entry.
import type { Context, JsonValue } from "@earendil-works/chord";
import { defineDoc, defineExtension, defineTool, type Extension } from "@earendil-works/pi-durable";
import { arr, obj, oneOf, opt, str } from "@earendil-works/pi-schema";
import { text } from "./tools";

export type TodoStatus = "pending" | "in_progress" | "completed";

export type Todos = { explanation?: string; steps: { step: string; status: TodoStatus }[]; updatedAt: number };

export type TodosState = { todos?: Todos };

// Still named for plan mode, which kept its plans in it too: existing threads keep their task lists.
export const TodosDoc = defineDoc<TodosState>({
  kind: "anastro.plan",
  version: 1,
  scope: "conversation",
  history: "rewindable",
  fork: "asOf",
  initial: () => ({}),
  checkpointWhen: () => true,
});

export function todoTools(): Extension {
  const update = defineTool({
    name: "todo_update",
    description:
      "Keep a task list for work of several steps: every step, each pending, in_progress or completed, with at " +
      "most one in_progress. Send the whole list each time; the person sees it as it changes.",
    parameters: obj({
      explanation: opt(str({ description: "What changed, briefly" })),
      steps: arr(
        obj({ step: str({ minLength: 1 }), status: oneOf(["pending", "in_progress", "completed"] as const) }),
        { minItems: 1, maxItems: 50 },
      ),
    }),
    replay: "safe",
    execute: async (args, api, context: Context) => {
      if (args.steps.filter((s) => s.status === "in_progress").length > 1) return text("at most one step is in_progress", true);
      const conversationId = api.conversationId;
      const todos: Todos = {
        ...(args.explanation ? { explanation: args.explanation } : {}),
        steps: args.steps.map((s) => ({ step: s.step, status: s.status })),
        updatedAt: api.now(),
      };
      await api.commit(async (tx) => {
        const doc = await tx.doc(TodosDoc, conversationId);
        if (JSON.stringify(doc.todos?.steps) === JSON.stringify(todos.steps) && doc.todos?.explanation === todos.explanation) return;
        doc.todos = todos;
        await tx.appendEntry(conversationId, { kind: "anastro.todos", data: todos as unknown as JsonValue });
      }, context);
      const done = todos.steps.filter((s) => s.status === "completed").length;
      return text(`Tasks updated: ${done} of ${todos.steps.length} complete.`);
    },
  });
  return defineExtension({ name: "anastro-todos", tools: [update] as never });
}
