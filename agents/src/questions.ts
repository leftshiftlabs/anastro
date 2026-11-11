// Questions from the agent (§14.6): `user_ask` records its questions in the
// conversation's `anastro.questions` document, with an `anastro.question`
// entry in the log, and waits; a person's answers (or a dismissal), through
// apid, land in the same document with an `anastro.question-answer` entry.
// The call is replay-safe: after a restart it finds the same question
// (`memo`) and waits on, so an answer given meanwhile still counts.
import type { Context, JsonValue } from "@earendil-works/chord";
import {
  defineDoc,
  defineExtension,
  defineTool,
  type Conversation,
  type ConversationId,
  type Extension,
  type ToolExecutionApi,
} from "@earendil-works/pi-durable";
import { arr, bool, obj, opt, str } from "@earendil-works/pi-schema";
import { text } from "./tools";

export type QuestionOption = { label: string; description?: string };

export type QuestionItem = { header: string; question: string; options: QuestionOption[]; multi_select: boolean };

export type Question = {
  id: string;
  callId: string;
  questions: QuestionItem[];
  status: "pending" | "answered" | "dismissed";
  /** Per question, the option labels picked and the person's own answer, if any. */
  answers?: string[][];
  requestedAt: number;
  answeredBy?: string;
  answeredAt?: number;
};

export type QuestionsState = { items: Record<string, Question> };

export const QuestionsDoc = defineDoc<QuestionsState>({
  kind: "anastro.questions",
  version: 1,
  scope: "conversation",
  history: "latest",
  // A fork starts without the parent's pending questions: their calls don't run there.
  fork: "initial",
  initial: () => ({ items: {} }),
  checkpointWhen: () => true,
});

export class QuestionConflict extends Error {}
export class BadAnswer extends Error {}

async function ask(api: ToolExecutionApi, context: Context, questions: QuestionItem[]): Promise<Question> {
  const id = await api.memo<string>("question", crypto.randomUUID(), context);
  const conversationId = api.conversationId;
  await api.commit(async (tx) => {
    const doc = await tx.doc(QuestionsDoc, conversationId);
    if (doc.items[id] !== undefined) return;
    const question: Question = { id, callId: api.callId, questions, status: "pending", requestedAt: api.now() };
    doc.items[id] = question;
    await tx.appendEntry(conversationId, { kind: "anastro.question", data: question as unknown as JsonValue });
  }, context);
  return waitForAnswer(api, conversationId, id, context);
}

async function waitForAnswer(api: ToolExecutionApi, conversationId: ConversationId, id: string, context: Context): Promise<Question> {
  const watch = await api.watchDoc(QuestionsDoc, conversationId, context);
  if (watch === undefined) throw new Error("questions document is gone");
  return new Promise<Question>((resolve, reject) => {
    const settle = (value: QuestionsState | undefined) => {
      const item = value?.items[id];
      if (item !== undefined && item.status !== "pending") {
        void watch.stop();
        resolve(item);
        return true;
      }
      return false;
    };
    if (settle(watch.value as QuestionsState | undefined)) return;
    context.abortSignal?.addEventListener("abort", () => {
      void watch.stop();
      reject(context.abortSignal?.reason ?? new Error("aborted"));
    });
    watch.start(async (call) => {
      if (call.kind === "value") settle(call.value as QuestionsState);
    });
    void watch.closed.then((end) => {
      if (end.kind !== "stopped") reject(new Error(`question watch ended: ${end.kind}`));
    });
  });
}

/** What the model reads back: each question with its answer, or that the person dismissed them. */
export function resultText(q: Question): string {
  if (q.status === "dismissed") {
    return `dismissed: ${q.answeredBy ?? "the person"} closed the questions without answering. Go on with your best judgment.`;
  }
  return q.questions.map((item, i) => `${item.header}: ${item.question}\nAnswer: ${(q.answers?.[i] ?? []).join(", ")}`).join("\n\n");
}

function check(questions: QuestionItem[], answers: string[][]) {
  if (answers.length !== questions.length) throw new BadAnswer(`${questions.length} answers needed, got ${answers.length}`);
  answers.forEach((a, i) => {
    const picked = a.map((s) => s.trim()).filter((s) => s.length > 0);
    if (picked.length === 0) throw new BadAnswer(`question ${i + 1} has no answer`);
    if (!questions[i]!.multi_select && picked.length > 1) throw new BadAnswer(`question ${i + 1} takes one answer`);
  });
}

/** Record a person's answers, or `"dismissed"`. A question is answered once: after that, it's a conflict. */
export async function answer(
  conversation: Conversation,
  id: string,
  answers: string[][] | "dismissed",
  by: string,
  now: number,
  context: Context,
): Promise<Question> {
  return conversation.commit(async (tx) => {
    const doc = await tx.doc(QuestionsDoc, conversation.id);
    const item = doc.items[id];
    if (item === undefined) throw new QuestionConflict(`no question ${id}`);
    if (item.status !== "pending") throw new QuestionConflict(`question ${id} is already ${item.status}`);
    const given = answers === "dismissed" ? undefined : answers.map((a) => a.map((s) => s.trim()).filter((s) => s.length > 0));
    if (given !== undefined) check(item.questions, given);
    item.status = given === undefined ? "dismissed" : "answered";
    if (given !== undefined) item.answers = given;
    item.answeredBy = by;
    item.answeredAt = now;
    const decided = JSON.parse(JSON.stringify(item)) as Question;
    await tx.appendEntry(conversation.id, { kind: "anastro.question-answer", data: decided as unknown as JsonValue });
    return decided;
  }, context);
}

/** Pending questions, oldest first. */
export function pendingQuestions(state: QuestionsState | undefined): Question[] {
  return Object.values(state?.items ?? {})
    .filter((q) => q.status === "pending")
    .sort((a, b) => a.requestedAt - b.requestedAt);
}

export function questionTools(): Extension {
  const tool = defineTool({
    name: "user_ask",
    description:
      "Ask the person you work for one to four questions and wait for their answers. Use it when you need a decision " +
      "or a preference you can't work out yourself; don't ask what you can find out. Give each question 2-4 options; " +
      "the person can always write their own answer instead. They may also dismiss the questions: then go on with " +
      "your best judgment.",
    parameters: obj({
      questions: arr(
        obj({
          header: str({ description: "A short label for the question, at most 30 characters, e.g. Auth method", maxLength: 30 }),
          question: str({ description: "The full question, ending in a question mark" }),
          options: arr(
            obj({
              label: str({ description: "A few words" }),
              description: opt(str({ description: "What picking it means" })),
            }),
            { minItems: 2, maxItems: 4 },
          ),
          multi_select: opt(bool({ description: "Allow picking more than one option (default false)" })),
        }),
        { minItems: 1, maxItems: 4 },
      ),
    }),
    // A rerun after a restart finds the same question and waits on.
    replay: "safe",
    execute: async (args, api, context) => {
      const questions: QuestionItem[] = args.questions.map((q) => ({
        header: q.header,
        question: q.question,
        options: q.options.map((o) => ({ label: o.label, ...(o.description ? { description: o.description } : {}) })),
        multi_select: q.multi_select ?? false,
      }));
      return text(resultText(await ask(api, context, questions)));
    },
  });
  return defineExtension({ name: "anastro-questions", tools: [tool] as never });
}
