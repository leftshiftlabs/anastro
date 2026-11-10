// Pi Durable's log as the conversation shows it (§14.5, §15.3). Entries are Pi's
// records as stored: `pi.user`, `pi.assistant` and `pi.tool-result` carry their
// message in `model`; Anastro's approvals are `anastro.approval` and
// `anastro.approval-decision` with the approval in `data`.

export type RawEntry = {
  id: number;
  kind: string;
  model?: Message[];
  data?: unknown;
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
};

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
  result?: { entry: number; isError: boolean; text: string; details?: unknown };
  /** Output so far, while it runs. */
  live?: { status: string; output?: string };
};

export type ApprovalData = {
  id: string;
  tool: string;
  summary: string;
  status: "pending" | "approved" | "denied";
  decidedBy?: string;
};

export type Item =
  | { kind: "user"; id: number; text: string; images?: string[]; files?: string[]; at?: number }
  /** `at`: when its request started; `done`: when it ended. */
  | { kind: "assistant"; id: number; text: string; thinking: string; tools: ToolCall[]; streaming?: boolean; at?: number; done?: number }
  | { kind: "approval"; id: number; approval: ApprovalData }
  | { kind: "decision"; id: number; approval: ApprovalData }
  | { kind: "note"; id: number; text: string };

/** Live state of the conversation, as the `live` event carries it (Pi's `LiveState`). */
export type Live = {
  run?: unknown;
  generation?: { message?: Message; retry?: { at: number; error: string } };
  tools?: { callId: string; name: string; status: string; output?: string }[];
  runFailure?: { reason: string; detail?: string };
};

function text(content: Message["content"] | undefined): string {
  if (content === undefined) return "";
  if (typeof content === "string") return content;
  return content
    .filter((c): c is { type: "text"; text: string } => c.type === "text")
    .map((c) => c.text)
    .join("");
}

/**
 * Your message and what it attached: the text first, then a text part per
 * file (its name on the first line, then the file fenced), then the images.
 */
function user(content: Message["content"] | undefined): { text: string; images: string[]; files: string[] } {
  if (content === undefined || typeof content === "string") return { text: content ?? "", images: [], files: [] };
  const texts = content.filter((c): c is { type: "text"; text: string } => c.type === "text");
  return {
    text: texts[0]?.text ?? "",
    files: texts.slice(1).map((c) => c.text.split("\n", 1)[0]),
    images: content.flatMap((c) => (c.type === "image" && c.data ? [`data:${c.mimeType ?? "image/png"};base64,${c.data}`] : [])),
  };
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

function approval(data: unknown): ApprovalData {
  return data as ApprovalData;
}

/** The log, oldest first, as conversation items: tool results join their calls. */
export function items(entries: RawEntry[], live?: Live): Item[] {
  const out: Item[] = [];
  const byCall = new Map<string, ToolCall>();
  for (const e of [...entries].sort((a, b) => a.id - b.id)) {
    const m = e.model?.[0];
    switch (e.kind) {
      case "pi.user":
        out.push({ kind: "user", id: e.id, ...user(m?.content), at: m?.timestamp });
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
        });
        break;
      }
      case "pi.tool-result": {
        const result = { entry: e.id, isError: !!m?.isError, text: text(m?.content), details: m?.details };
        const call = m?.toolCallId ? byCall.get(m.toolCallId) : undefined;
        if (call) call.result = result;
        else out.push({ kind: "note", id: e.id, text: `${m?.toolName ?? "tool"}: ${result.text}` });
        break;
      }
      case "anastro.approval":
        out.push({ kind: "approval", id: e.id, approval: approval(e.data) });
        break;
      case "anastro.approval-decision":
        out.push({ kind: "decision", id: e.id, approval: approval(e.data) });
        break;
      case "pi.compaction":
        out.push({ kind: "note", id: e.id, text: "Earlier messages were summarized" });
        break;
      case "pi.reset":
        out.push({ kind: "note", id: e.id, text: "New context" });
        break;
      default:
        break;
    }
  }
  for (const t of live?.tools ?? []) {
    const call = byCall.get(t.callId);
    if (call && !call.result) call.live = { status: t.status, output: t.output };
  }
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
    };
    // A failed attempt leaves an empty partial: nothing to show until text arrives.
    if (streaming.text || streaming.thinking || streaming.tools.length > 0) out.push(streaming);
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
