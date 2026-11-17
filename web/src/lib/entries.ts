// Pi Durable's log as the conversation shows it (§14.5, §15.3). Entries are Pi's
// records as stored: `pi.user`, `pi.assistant` and `pi.tool-result` carry their
// message in `model`; Anastro's approvals are `anastro.approval` and
// `anastro.approval-decision`, whose `data` has the approval ID, decision and
// author, and the agent's questions `anastro.question` and
// `anastro.question-answer` with the question;
// its task lists `anastro.todos`, and the plans an older thread's agent
// proposed `anastro.plan` (§14.11); what a person did to one of the thread's
// machines from outside it is `anastro.activity` (§14.5), and what the agent was
// told of it `anastro.activity-told`, which the log doesn't show; an
// assistant's call auto-review decided carries `anastro.auto-review` (§6.3).
import { fmt } from "./inference";
import { modelErrorText } from "./model-errors";

/** How one of your messages steered the running work: as you sent it, or queued first and sent as a steer (§14.6). */
export type Steer = "steer" | "promoted";

/** `steer`: on a `pi.user` that steered the running work, how (the sidecar says, §14.6). */
export type RawEntry = {
  id: number;
  kind: string;
  model?: Message[];
  data?: unknown;
  steer?: Steer;
};

type Content =
  | { type: "text"; text: string }
  | { type: "thinking"; thinking: string }
  | { type: "toolCall"; id: string; name: string; arguments: Record<string, unknown> }
  | { type: "image"; data?: string; mimeType?: string };

type Message = {
  role: string;
  content: string | Content[];
  toolCallId?: string;
  toolName?: string;
  isError?: boolean;
  details?: unknown;
  /** Epoch ms: when it was sent, or for an answer when its request started. */
  timestamp?: number;
  /** An answer's time from `timestamp` to its end. */
  durationMs?: number;
  /** Why an answer ended: `aborted` when you stopped it, `error` when its model call failed. */
  stopReason?: string;
  /** With `stopReason: "error"`: what failed, often the gateway's `<status> <problem JSON>`. */
  errorMessage?: string;
  /** An answer's tokens, as the provider reported them (pi-ai's `Usage`). */
  usage?: Usage;
  /** The model an answer came from, and the effort it was asked for (pi-ai's `thinkingLevel`). */
  model?: string;
  thinkingLevel?: string;
};

type Usage = { input: number; output: number; cacheRead: number; cacheWrite: number; totalTokens?: number };

/** What a committing `bash` returns (§14.3). */
export type BashDetails = {
  exit_code?: number | null;
  fs_before?: string | null;
  fs_after?: string | null;
  interrupted?: boolean;
};

export type ToolCall = {
  callId: string;
  name: string;
  args: Record<string, unknown>;
  /** When the model made the call (its answer ended), epoch ms. */
  at?: number;
  /** `at`: when it came back, epoch ms. */
  result?: { entry: number; isError: boolean; text: string; details?: unknown; at?: number; images?: string[] };
  /** Output so far, while it runs. */
  live?: { status: string; output?: string };
  /** What auto-review decided about it, in an assistant's thread. */
  review?: AutoReviewData;
};

export type AutoReviewData = {
  review: string;
  callId: string;
  tool: string;
  verdict: "approve" | "deny";
  reason: string;
  model: string | null;
};

export type ApprovalData = {
  id: string;
  tool: string;
  summary: string;
  status: "pending" | "approved" | "denied";
  decidedBy?: string;
};

/** What the agent asked with `user_ask` (§14.6), and, once answered, the answers: per question, what was picked or written. */
export type QuestionData = {
  id: string;
  questions: { header: string; question: string; options: { label: string; description?: string | null }[]; multi_select: boolean }[];
  status: "pending" | "answered" | "dismissed";
  answers?: string[][];
  answeredBy?: string;
};

/** A plan the agent proposed with `plan_propose`, in the plan mode older threads had (§14.11). */
export type PlanData = { id: string; markdown: string; proposedAt: number };

/** The agent's task list, as `todo_update` set it. */
export type TodosData = { explanation?: string; steps: { step: string; status: "pending" | "in_progress" | "completed" }[]; updatedAt: number };

/** A person's action on one of the thread's machines from outside it (§14.5), as apid records it. */
export type ActivityData = {
  action: "saved" | "terminal" | "ran" | "restored" | "attached" | "detached" | "taken" | "spun_down" | "resumed" | "moved" | "destroyed";
  by: { kind: "user" | "service_account"; id: string; name: string };
  machine: { id: string; name: string };
  path?: string;
  command?: string;
  exit_code?: number;
  /** The files before and after, for a change to them. */
  fs_before?: string;
  fs_after?: string;
  /** What the agent was told, and when it happened (epoch ms). */
  text?: string;
  at?: number;
};

/** What the log's line for an activity says. */
export function activityLabel(a: ActivityData): string {
  const m = a.machine.name;
  switch (a.action) {
    case "saved":
      return `${a.by.name} saved ${a.path ?? "a file"} in ${m}`;
    case "terminal":
      return `${a.by.name} changed files in ${m} from a terminal`;
    case "ran":
      return `${a.by.name} ran ${a.command ?? "a command"} in ${m}`;
    case "restored":
      return `${a.by.name} restored ${m} to an earlier snapshot`;
    case "attached":
      return `${a.by.name} attached ${m}`;
    case "detached":
      return `${a.by.name} detached ${m}`;
    case "taken":
      return `${a.by.name} gave ${m} to another thread`;
    case "spun_down":
      return `${a.by.name} spun down ${m}`;
    case "resumed":
      return `${a.by.name} resumed ${m}`;
    case "moved":
      return `${a.by.name} moved ${m} to another host`;
    case "destroyed":
      return `${a.by.name} destroyed ${m}`;
    default:
      return `${a.by?.name ?? "Someone"} changed ${m}`;
  }
}

/** A text file attached to your message. */
export type AttachedFile = { name: string; text: string };

export type Item =
  /** `steer`: it steered the running work, `promoted` when it was queued first (§14.6). */
  | { kind: "user"; id: number; text: string; images?: string[]; files?: AttachedFile[]; at?: number; steer?: Steer }
  /** `at`: when its request started; `done`: when it ended; `stopped`: you stopped it. */
  | {
      kind: "assistant";
      id: number;
      text: string;
      thinking: string;
      tools: ToolCall[];
      streaming?: boolean;
      at?: number;
      done?: number;
      stopped?: boolean;
      /** Its model call failed, and why. */
      error?: string;
      /** The model it came from and the effort asked of it, as the answer records them. */
      model?: string;
      effort?: string;
    }
  | { kind: "approval"; id: number; approval: ApprovalData }
  | { kind: "decision"; id: number; approval: ApprovalData }
  | { kind: "question"; id: number; question: QuestionData }
  | { kind: "answer"; id: number; question: QuestionData }
  | { kind: "plan"; id: number; plan: PlanData }
  | { kind: "todos"; id: number; todos: TodosData }
  | { kind: "activity"; id: number; activity: ActivityData; at?: number }
  /** `compaction`: a compaction's summary, or one running now (`active`). */
  | { kind: "note"; id: number; text: string; compaction?: { active?: boolean }; session?: true; handoff?: Handoff };

/** A context handoff (T3 Code's): the model it came from, and the one that took it, once it answers. */
export type Handoff = { from?: string; to?: string; failed?: boolean };

/** Live state of the conversation, as the `live` event carries it (Pi's `LiveState`). */
export type Live = {
  run?: unknown;
  generation?: { message?: Message; retry?: { at: number; error: string } };
  tools?: { callId: string; name: string; status: string; output?: string }[];
  runFailure?: { reason: string; detail?: string };
  /** Compactions running now (Pi's `CompactionStatus`). */
  compactions?: { trigger: string }[];
};

/** What a request with this answer held: everything it read and wrote (pi-ai's `calculateContextTokens`). */
function contextOf(u: Usage | undefined): number {
  if (!u) return 0;
  return u.totalTokens || u.input + u.output + u.cacheRead + u.cacheWrite;
}

/** What the next request starts from: the context the newest answer measured, or none since a compaction. */
export function contextTokens(entries: RawEntry[]): number | null {
  let used: number | null = null;
  for (const e of [...entries].sort((a, b) => a.id - b.id)) {
    if (e.kind === "pi.compaction") used = null;
    else if (e.kind === "pi.assistant" && contextOf(e.model?.[0]?.usage) > 0) used = contextOf(e.model?.[0]?.usage);
  }
  return used;
}

const compacted = (before?: number, after?: number) =>
  before || after ? `Context compacted · ${before ? fmt(before) : "?"} → ${after ? fmt(after) : "?"} tokens` : "Context compacted";

function text(content: Message["content"] | undefined): string {
  if (content === undefined) return "";
  if (typeof content === "string") return content;
  return content
    .filter((c): c is { type: "text"; text: string } => c.type === "text")
    .map((c) => c.text)
    .join("");
}

/** The images in a message's content, as data URLs. */
function images(content: Message["content"] | undefined): string[] {
  if (content === undefined || typeof content === "string") return [];
  return content.flatMap((c) => (c.type === "image" && c.data ? [`data:${c.mimeType ?? "image/png"};base64,${c.data}`] : []));
}

/**
 * Your message and what it attached: the text first, then a text part per
 * file (its name on the first line, then the file fenced), then the images.
 */
/**
 * A message to the assistant's chat without what `apid` put before it: the notices its assistant sent since its
 * last turn, which the chat shows already (docs/assistant.md §7.4).
 */
export function withoutNotices(text: string): string {
  const m = /^<assistant-notices>[\s\S]*?<\/assistant-notices>\s*/.exec(text);
  return m ? text.slice(m[0].length) : text;
}

function user(content: Message["content"] | undefined): { text: string; images: string[]; files: AttachedFile[] } {
  if (content === undefined || typeof content === "string") return { text: withoutNotices(content ?? ""), images: [], files: [] };
  const texts = content.filter((c): c is { type: "text"; text: string } => c.type === "text");
  return {
    text: withoutNotices(texts[0]?.text ?? ""),
    files: texts.slice(1).map((c) => unfence(c.text)),
    images: images(content),
  };
}

/** A file's part back to its name and text: undoes the agents' `fenced`. */
function unfence(part: string): AttachedFile {
  const [name, fence, ...rest] = part.split("\n");
  if (fence && /^`{3,}$/.test(fence) && rest.at(-1) === fence) return { name, text: `${rest.slice(0, -1).join("\n")}\n` };
  return { name, text: part.slice(name.length + 1) };
}

function thinking(content: Message["content"]): string {
  if (typeof content === "string") return "";
  return content
    .filter((c): c is { type: "thinking"; thinking: string } => c.type === "thinking")
    .map((c) => c.thinking)
    .join("\n");
}

function calls(content: Message["content"]): ToolCall[] {
  if (typeof content === "string") return [];
  return content
    .filter((c) => c.type === "toolCall")
    .map((c) => ({ callId: c.id, name: c.name, args: c.arguments ?? {} }));
}

type ApprovalDecision = { id: string; decision: "approved" | "denied"; by: string };

/** The log, oldest first, as conversation items: tool results join their calls. */
export function items(entries: RawEntry[], live?: Live): Item[] {
  const out: Item[] = [];
  const byCall = new Map<string, ToolCall>();
  const byApproval = new Map<string, ApprovalData>();
  // A compaction shows the context before it and what the next request read after it (T3 Code's before → after).
  let context = 0;
  let summary: { item: Extract<Item, { kind: "note" }>; before: number } | undefined;
  for (const e of [...entries].sort((a, b) => a.id - b.id)) {
    const m = e.model?.[0];
    if (e.kind === "pi.assistant" && contextOf(m?.usage) > 0) {
      if (summary) {
        const u = m!.usage!;
        summary.item.text = compacted(summary.before, u.input + u.cacheRead + u.cacheWrite);
        summary = undefined;
      }
      context = contextOf(m?.usage);
    }
    switch (e.kind) {
      case "pi.user":
        out.push({ kind: "user", id: e.id, ...user(m?.content), at: m?.timestamp, ...(e.steer ? { steer: e.steer } : {}) });
        break;
      case "pi.assistant": {
        const done = m?.timestamp !== undefined ? m.timestamp + (m.durationMs ?? 0) : undefined;
        const tools = m ? calls(m.content).map((t) => ({ ...t, at: done })) : [];
        for (const t of tools) byCall.set(t.callId, t);
        out.push({
          kind: "assistant",
          id: e.id,
          text: text(m?.content),
          thinking: m ? thinking(m.content) : "",
          tools,
          at: m?.timestamp,
          done,
          ...(m?.stopReason === "aborted" ? { stopped: true } : {}),
          ...(m?.stopReason === "error" ? { error: modelErrorText(m.errorMessage ?? "") || "The model call failed." } : {}),
          ...(m?.model ? { model: m.model, ...(m.thinkingLevel ? { effort: m.thinkingLevel } : {}) } : {}),
        });
        break;
      }
      case "pi.tool-result": {
        const shown = images(m?.content);
        const result = { entry: e.id, isError: !!m?.isError, text: text(m?.content), details: m?.details, at: m?.timestamp, ...(shown.length ? { images: shown } : {}) };
        const call = m?.toolCallId ? byCall.get(m.toolCallId) : undefined;
        if (call) call.result = result;
        else out.push({ kind: "note", id: e.id, text: `${m?.toolName ?? "tool"}: ${result.text}` });
        break;
      }
      case "anastro.approval": {
        const approval = e.data as ApprovalData;
        byApproval.set(approval.id, approval);
        out.push({ kind: "approval", id: e.id, approval });
        break;
      }
      case "anastro.approval-decision": {
        const decision = e.data as ApprovalDecision;
        const requested = byApproval.get(decision.id);
        out.push({
          kind: "decision",
          id: e.id,
          approval: {
            id: decision.id,
            tool: requested?.tool ?? "",
            // The request may be on an older page that hasn't loaded yet.
            summary: requested?.summary ?? `Request ${decision.id}`,
            status: decision.decision,
            decidedBy: decision.by,
          },
        });
        break;
      }
      case "anastro.question":
        out.push({ kind: "question", id: e.id, question: e.data as QuestionData });
        break;
      case "anastro.question-answer": {
        // The answer stands for its question.
        const q = e.data as QuestionData;
        const asked = out.findIndex((i) => i.kind === "question" && i.question.id === q.id);
        if (asked >= 0) out.splice(asked, 1);
        out.push({ kind: "answer", id: e.id, question: q });
        break;
      }
      case "anastro.plan":
        out.push({ kind: "plan", id: e.id, plan: e.data as PlanData });
        break;
      case "anastro.todos":
        out.push({ kind: "todos", id: e.id, todos: e.data as TodosData });
        break;
      case "anastro.auto-review": {
        const review = e.data as AutoReviewData;
        const call = byCall.get(review.callId);
        if (call) call.review = review;
        break;
      }
      case "anastro.activity":
        out.push({ kind: "activity", id: e.id, activity: e.data as ActivityData, at: (e.data as ActivityData).at });
        break;
      case "pi.compaction": {
        const item = { kind: "note" as const, id: e.id, text: compacted(context), compaction: {} };
        summary = { item, before: context };
        context = 0;
        out.push(item);
        break;
      }
      case "pi.reset":
        out.push(
          text(m?.content).startsWith("Context handoff")
            ? { kind: "note", id: e.id, text: "Context handoff", session: true, handoff: {} }
            : { kind: "note", id: e.id, text: "New session", session: true },
        );
        break;
      default:
        break;
    }
  }
  for (const t of live?.tools ?? []) {
    const call = byCall.get(t.callId);
    if (call && !call.result) call.live = { status: t.status, output: t.output };
  }
  if (live?.compactions?.length) out.push({ kind: "note", id: Number.MAX_SAFE_INTEGER - 1, text: "Compacting context…", compaction: { active: true } });
  const partial = live?.generation?.message;
  if (live?.run !== undefined && partial) {
    const streaming = {
      kind: "assistant" as const,
      id: Number.MAX_SAFE_INTEGER,
      text: text(partial.content),
      thinking: thinking(partial.content),
      tools: calls(partial.content),
      streaming: true,
      at: partial.timestamp,
      ...(partial.model ? { model: partial.model, ...(partial.thinkingLevel ? { effort: partial.thinkingLevel } : {}) } : {}),
    };
    // A failed attempt leaves an empty partial: nothing to show until text arrives. Once the answer is in the
    // log (the same request, so the same timestamp) the partial is that answer, until the live state catches up.
    const logged = partial.timestamp !== undefined && out.some((i) => i.kind === "assistant" && i.at === partial.timestamp);
    if (!logged && (streaming.text || streaming.thinking || streaming.tools.length > 0)) out.push(streaming);
  }
  return out;
}

/** The machine and command a tool call acts on, for its one-line summary. */
export function describe(call: ToolCall): string {
  const a = call.args;
  const machine = typeof a.machine === "string" ? a.machine : typeof a.name === "string" ? a.name : "";
  if (call.name === "bash") return [machine, a.command].filter(Boolean).join("  ");
  return machine;
}

export function bashDetails(call: ToolCall): BashDetails | undefined {
  if (call.name !== "bash" || !call.result?.details || typeof call.result.details !== "object") return undefined;
  return call.result.details as BashDetails;
}
