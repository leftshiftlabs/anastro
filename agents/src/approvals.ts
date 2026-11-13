// Approvals in supervised mode (§14.6, §18.6). A gated tool call records a
// pending approval in the conversation's `anastro.approvals` document, with an
// `anastro.approval` entry in the log, and waits; a person's decision, through
// apid, lands in the same document with an `anastro.approval-decision` entry.
// Everything is in Pi's log, so forks and replays see it.
import type { Context, JsonValue } from "@earendil-works/chord";
import {
  defineDoc,
  type Conversation,
  type ConversationId,
  type JsonObject,
  type ToolExecutionApi,
} from "@earendil-works/pi-durable";

export type Approval = {
  id: string;
  callId: string;
  tool: string;
  /** What is being approved, for people: the command, or the machine and action. */
  summary: string;
  args: JsonObject;
  status: "pending" | "approved" | "denied";
  requestedAt: number;
  decidedBy?: string;
  decidedAt?: number;
  /** Why it was denied: the message a person sent instead (§14.6). */
  reason?: string;
};

export type ApprovalsState = { items: Record<string, Approval> };

export const ApprovalsDoc = defineDoc<ApprovalsState>({
  kind: "anastro.approvals",
  version: 1,
  scope: "conversation",
  history: "latest",
  // A fork starts without the parent's pending approvals: their calls don't run there.
  fork: "initial",
  initial: () => ({ items: {} }),
  checkpointWhen: () => true,
});

/** Remembered rules are data, never shell-pattern syntax. */
export type AllowRule = { tool: string; pattern: string; kind: "exact" | "tool" };
type LegacyAllowRule = Omit<AllowRule, "kind"> & { kind?: AllowRule["kind"] };

/** Old MCP rules used a bare `*` sentinel. Only MCP tools may safely retain that legacy meaning. */
export function normalizeAllowRule(rule: LegacyAllowRule): AllowRule {
  if (rule.kind !== undefined) return { ...rule, kind: rule.kind };
  if (rule.tool.startsWith("mcp__") && rule.pattern === "*") return { ...rule, pattern: "", kind: "tool" };
  return { ...rule, kind: "exact" };
}

/** Match the exact remembered command, or a typed rule for every call to one tool. */
export function allowed(rules: readonly LegacyAllowRule[], tool: string, subject: string): boolean {
  return rules.some((raw) => {
    const r = normalizeAllowRule(raw);
    return r.tool === tool && (r.kind === "tool" ? r.tool.startsWith("mcp__") : subject === r.pattern);
  });
}

/**
 * Ask for approval and wait for a decision. A rerun after a restart finds the same approval (`memo`), so a decision
 * made meanwhile still counts.
 */
export async function requestApproval(
  api: ToolExecutionApi,
  context: Context,
  request: { tool: string; summary: string; args: JsonObject },
): Promise<Approval> {
  const id = await api.memo<string>("approval", crypto.randomUUID(), context);
  const conversationId = api.conversationId;
  await api.commit(async (tx) => {
    const doc = await tx.doc(ApprovalsDoc, conversationId);
    if (doc.items[id] !== undefined) return;
    const approval: Approval = {
      id,
      callId: api.callId,
      tool: request.tool,
      summary: request.summary,
      args: request.args,
      status: "pending",
      requestedAt: api.now(),
    };
    doc.items[id] = approval;
    await tx.appendEntry(conversationId, { kind: "anastro.approval", data: approval as unknown as JsonValue });
  }, context);
  return waitForDecision(api, conversationId, id, context);
}

async function waitForDecision(
  api: ToolExecutionApi,
  conversationId: ConversationId,
  id: string,
  context: Context,
): Promise<Approval> {
  const watch = await api.watchDoc(ApprovalsDoc, conversationId, context);
  if (watch === undefined) throw new Error("approvals document is gone");
  return new Promise<Approval>((resolve, reject) => {
    const settle = (value: ApprovalsState | undefined) => {
      const item = value?.items[id];
      if (item !== undefined && item.status !== "pending") {
        void watch.stop();
        resolve(item);
        return true;
      }
      return false;
    };
    if (settle(watch.value as ApprovalsState | undefined)) return;
    context.abortSignal?.addEventListener("abort", () => {
      void watch.stop();
      reject(context.abortSignal?.reason ?? new Error("aborted"));
    });
    watch.start(async (call) => {
      if (call.kind === "value") settle(call.value as ApprovalsState);
    });
    void watch.closed.then((end) => {
      if (end.kind !== "stopped") reject(new Error(`approval watch ended: ${end.kind}`));
    });
  });
}

export class UnknownApproval extends Error {}

/** Record a person's decision. Idempotent for the same decision; a different one after the first is refused. */
export async function decide(
  conversation: Conversation,
  id: string,
  decision: "approved" | "denied",
  by: string,
  now: number,
  context: Context,
  reason?: string,
): Promise<Approval> {
  return conversation.commit(async (tx) => {
    const doc = await tx.doc(ApprovalsDoc, conversation.id);
    const item = doc.items[id];
    if (item === undefined) throw new UnknownApproval(`no approval ${id}`);
    if (item.status !== "pending") {
      if (item.status !== decision) throw new UnknownApproval(`approval ${id} is already ${item.status}`);
      return plain(item);
    }
    item.status = decision;
    item.decidedBy = by;
    item.decidedAt = now;
    if (reason !== undefined) item.reason = reason;
    const decided = plain(item);
    await tx.appendEntry(conversation.id, {
      kind: "anastro.approval-decision",
      data: { id, decision, by, ...(reason !== undefined ? { reason } : {}) } as JsonValue,
    });
    return decided;
  }, context);
}

/** A copy that outlives the commit: `{ ...item }` would keep `args` a view into the settled document. */
function plain(item: Approval): Approval {
  return JSON.parse(JSON.stringify(item)) as Approval;
}

/** Pending approvals, oldest first. */
export function pending(state: ApprovalsState | undefined): Approval[] {
  return Object.values(state?.items ?? {})
    .filter((a) => a.status === "pending")
    .sort((a, b) => a.requestedAt - b.requestedAt);
}
