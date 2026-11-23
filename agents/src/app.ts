// Internal API of the Pi Durable sidecar (§14.9), described by api/openapi/agents.json.
// Only apid calls it, on the same node, with a per-boot bearer credential.
import { timingSafeEqual } from "node:crypto";
import { OpenAPIHono, createRoute, z } from "@hono/zod-openapi";
import type { MiddlewareHandler } from "hono";
import { streamSSE } from "hono/streaming";
import type { Approval } from "./approvals";
import type { Question } from "./questions";
import { Antigravity, AntigravityError } from "./antigravity";
import { ClaudeRequest, claudeMessages } from "./claude";
import { run, type Commands } from "./commands";
import { HeldElsewhere, HostError, type Host, type HostEvent, type ThreadState } from "./host";

const Health = z.object({ status: z.enum(["ok"]) }).openapi("Health");

const Problem = z
  .object({ title: z.string(), status: z.number().int(), detail: z.string().optional() })
  .openapi("AgentsProblem");

const ThreadId = z.object({ id: z.string().uuid() });
const ApprovalPath = z.object({ id: z.string().uuid(), approval: z.string() });
const QuestionPath = z.object({ id: z.string().uuid(), question: z.string() });
const QueuedPath = z.object({ id: z.string().uuid(), queued: z.coerce.number().int() });

const Attachment = z
  .object({
    name: z.string().min(1),
    media_type: z.string().openapi({ description: "An image (png, jpeg, gif, webp) goes to the model as one; anything else is text" }),
    data: z.string().openapi({ description: "Base64; apid has checked the type and size" }),
  })
  .openapi("AgentsAttachment");

const AttachmentName = z.object({ name: z.string(), media_type: z.string() }).openapi("AgentsAttachmentName");

const QueuedMessage = z
  .object({
    id: z.number().int().openapi({ description: "The Pi submission" }),
    message: z.string(),
    attachments: z.array(AttachmentName),
    created_at: z.string().openapi({ description: "RFC 3339" }),
  })
  .openapi("AgentsQueuedMessage");

const ApprovalSchema = z
  .object({
    id: z.string(),
    call_id: z.string(),
    tool: z.string(),
    summary: z.string().openapi({ description: "What is being approved: the command, or the machine and action" }),
    args: z.record(z.string(), z.unknown()),
    status: z.enum(["pending", "approved", "denied"]),
    requested_at: z.number().int().openapi({ description: "Milliseconds since the epoch" }),
    decided_by: z.string().optional(),
    decided_at: z.number().int().optional(),
  })
  .openapi("AgentsApproval");

const QuestionOption = z.object({ label: z.string(), description: z.string().optional() }).openapi("AgentsQuestionOption");

const QuestionItem = z
  .object({
    header: z.string().openapi({ description: "A short label, e.g. Auth method" }),
    question: z.string(),
    options: z.array(QuestionOption),
    multi_select: z.boolean(),
  })
  .openapi("AgentsQuestionItem");

const QuestionSchema = z
  .object({
    id: z.string(),
    call_id: z.string(),
    questions: z.array(QuestionItem),
    status: z.enum(["pending", "answered", "dismissed"]),
    answers: z
      .array(z.array(z.string()))
      .optional()
      .openapi({ description: "Per question, the option labels picked and the person's own answer" }),
    requested_at: z.number().int().openapi({ description: "Milliseconds since the epoch" }),
    answered_by: z.string().optional(),
    answered_at: z.number().int().optional(),
  })
  .openapi("AgentsQuestion");

const TodosSchema = z
  .object({
    explanation: z.string().optional(),
    steps: z.array(z.object({ step: z.string(), status: z.enum(["pending", "in_progress", "completed"]) }).openapi("AgentsTodoStep")),
    updated_at: z.number().int().openapi({ description: "Milliseconds since the epoch" }),
  })
  .openapi("AgentsTodos");

const Branch = z
  .object({
    conversation_id: z.number().int(),
    left_at_entry: z.number().int().openapi({ description: "The entry the thread was rolled back to, leaving this branch" }),
  })
  .openapi("AgentsBranch");

const State = z
  .object({
    thread_id: z.string().uuid(),
    session_id: z.string().uuid(),
    conversation_id: z.number().int().openapi({ description: "The Pi conversation that is the thread's current branch" }),
    status: z.enum(["idle", "running", "waiting", "failed", "archived"]),
    run_failure: z.string().optional().openapi({ description: "Why the last run ended without an answer" }),
    pending_approvals: z.array(ApprovalSchema),
    pending_questions: z.array(QuestionSchema),
    branches: z.array(Branch).openapi({ description: "Side branches rollbacks left, oldest first" }),
    queued: z.array(QueuedMessage).openapi({ description: "Messages waiting for the current work to finish, oldest first" }),
    todos: TodosSchema.optional(),
    clear_pending: z.boolean().optional().openapi({ description: "`/clear` waits for the next message, which starts a new context (§14.13); absent from an older sidecar" }),
  })
  .openapi("AgentsThreadState");

const RollbackState = z
  .object({ ...State.shape, previous_conversation_id: z.number().int() })
  .openapi("AgentsRollbackState");

const ForkState = z
  .object({ ...State.shape, at_entry: z.number().int().optional().openapi({ description: "The entry the fork was made at; absent from an older sidecar" }) })
  .openapi("AgentsForkState");

const Effort = z.enum(["off", "minimal", "low", "medium", "high", "xhigh", "max"]).openapi("AgentsEffort");

const Dialect = z.enum(["responses", "chat_completions", "messages"]).openapi("AgentsDialect");

const settings = {
  handoff: z.boolean().optional().openapi({ description: "apid requests portable context before a model or provider switch" }),
  effort: Effort.optional().openapi({ description: "Pi's thinking level for the model's requests" }),
  fast: z.boolean().optional().openapi({ description: "Ask for the model's fast mode" }),
  context_window: z.number().int().positive().optional().openapi({ description: "The model's context window, when apid knows it" }),
  dialect: Dialect.optional().openapi({
    description: "The gateway endpoint the model's account takes (§17.3), when apid knows it; Chat Completions otherwise",
  }),
  account: z.string().uuid().optional().openapi({ description: "The org account that serves the model, when apid knows it" }),
};

const CreateThread = z
  .object({
    thread_id: z.string().uuid(),
    project_id: z.string().uuid(),
    access: z.enum(["supervised", "full"]),
    model: z.string().optional(),
    ...settings,
    message: z.string().optional().openapi({ description: "Start the thread on this message" }),
    attachments: z.array(Attachment).optional(),
    request_id: z.string().optional(),
  })
  .openapi("AgentsCreateThread");

const Submit = z
  .object({
    message: z.string(),
    mode: z.enum(["next_round", "interrupt", "queue"]),
    request_id: z.string().optional().openapi({ description: "Retries with the same ID are admitted once" }),
    model: z.string().optional().openapi({ description: "Switch the thread to this model first" }),
    ...settings,
    attachments: z.array(Attachment).optional(),
    workflow: z.object({
      key: z.string().optional(),
      cards: z.array(z.object({ id: z.string().uuid(), revision: z.number().int().nonnegative() })).optional(),
      plan_mode: z.boolean().optional(),
      access: z.enum(["supervised", "full"]).optional(),
      reset_context: z.boolean().optional(),
    }).optional().openapi({ description: "Board controls applied at this message's turn boundary" }),
    compact: z.boolean().optional().openapi({ description: "Compact the context first; the message waits for the summary" }),
    sent_by: z
      .string()
      .optional()
      .openapi({ description: "Who sent it: a steer declines the pending approvals in their name, with the message as the reason" }),
  })
  .openapi("AgentsSubmit");

const Retry = z
  .object({
    handoff: settings.handoff,
    request_id: z.string().optional(),
    expected_entry: z.number().int().optional(),
    expected_conversation: z.number().int().optional(),
    model: z.string().optional().openapi({ description: "Switch the thread to this model first" }),
    context_window: settings.context_window,
    dialect: settings.dialect,
    account: settings.account,
  })
  .openapi("AgentsRetry");

const Activity = z
  .object({
    text: z.string().min(1).openapi({ description: "What the agent reads, as a user message wrapped in `<activity>`" }),
    data: z.record(z.string(), z.unknown()).openapi({ description: "What the log shows: apid's `ThreadActivity`" }),
    request_id: z.string().min(1).openapi({ description: "Retries with the same ID are admitted once" }),
  })
  .openapi("AgentsActivity");

const ActivityRecorded = z
  .object({
    submission_id: z.number().int(),
    conversation_id: z.number().int().openapi({ description: "The thread's current branch" }),
    at: z.number().int().openapi({
      description: "The change's place in the log, for its checkpoint link: the entry when placed at once, else the submission (§14.5)",
    }),
  })
  .openapi("AgentsActivityRecorded");

const Submitted = z.object({ submission_id: z.number().int() }).openapi("AgentsSubmitted");

const Decision = z
  .object({ decision: z.enum(["approved", "denied"]), decided_by: z.string() })
  .openapi("AgentsDecision");

const AnswerQuestion = z
  .object({
    answers: z
      .array(z.array(z.string()))
      .optional()
      .openapi({ description: "Per question, in order: the option labels picked and the person's own answer" }),
    dismiss: z.boolean().optional().openapi({ description: "Answer it with `dismissed` instead" }),
    answered_by: z.string(),
  })
  .openapi("AgentsAnswerQuestion");

const Rollback = z
  .object({
    to_entry: z.number().int(),
    conversation_id: z.number().int().optional().openapi({ description: "A side branch to roll forward onto" }),
  })
  .openapi("AgentsRollback");

const Fork = z
  .object({
    at_entry: z.number().int().optional().openapi({ description: "Without one, the latest stable point: every tool call before it answered" }),
    thread_id: z.string().uuid(),
    model: z.string().optional(),
  })
  .openapi("AgentsFork");

const Compact = z
  .object({ instructions: z.string().optional().openapi({ description: "What the summary should keep" }) })
  .openapi("AgentsCompact");

const SetAccess = z.object({ access: z.enum(["supervised", "full"]) }).openapi("AgentsSetAccess");

const EditQueued = z
  .object({
    message: z.string().optional(),
    attachments: z.array(Attachment).optional().openapi({ description: "New ones, after those it keeps" }),
    keep_attachments: z
      .array(z.number().int())
      .optional()
      .openapi({ description: "Which of its `attachments` it keeps, by index; all by default" }),
    position: z.number().int().min(0).optional().openapi({ description: "Its place in the queue: 0 is next" }),
  })
  .openapi("AgentsEditQueued");

const Entry = z
  .object({
    conversation_id: z.number().int(),
    entry: z.record(z.string(), z.unknown()).openapi({
      description:
        "Pi Durable's entry record, as stored; a `pi.user` that steered the running work also has `steer`: `steer`, or `promoted` for a queued message sent as one",
    }),
  })
  .openapi("AgentsEntry");

const EntriesPage = z
  .object({
    entries: z.array(Entry),
    next_before: z.number().int().optional(),
    next_after: z.number().int().optional(),
  })
  .openapi("AgentsEntriesPage");

const EntriesQuery = z.object({
  before: z.coerce.number().int().optional(),
  after: z.coerce.number().int().optional(),
  limit: z.coerce.number().int().min(1).max(500).default(50),
  conversation_id: z.coerce.number().int().optional(),
});

const errors = {
  400: { description: "Bad request", content: { "application/problem+json": { schema: Problem } } },
  404: { description: "No such thread", content: { "application/problem+json": { schema: Problem } } },
  409: { description: "Conflicts with the thread's state", content: { "application/problem+json": { schema: Problem } } },
  503: { description: "Unavailable", content: { "application/problem+json": { schema: Problem } } },
} as const;

const json = <T extends z.ZodType>(schema: T, description: string) => ({
  description,
  content: { "application/json": { schema } },
});
const body = <T extends z.ZodType>(schema: T) => ({
  body: { content: { "application/json": { schema } }, required: true },
});

/** A POST on a thread, with an optional JSON body. */
function post<P extends typeof ThreadId | typeof ApprovalPath | typeof QuestionPath, R extends z.ZodType>(
  path: string,
  operationId: string,
  summary: string,
  params: P,
  res: R,
) {
  return createRoute({
    method: "post",
    path,
    operationId,
    summary,
    tags: ["threads"],
    request: { params },
    responses: { 200: json(res, "OK"), ...errors },
  });
}

function postWith<P extends typeof ThreadId | typeof ApprovalPath | typeof QuestionPath, B extends z.ZodType, R extends z.ZodType>(
  path: string,
  operationId: string,
  summary: string,
  params: P,
  req: B,
  res: R,
) {
  return createRoute({
    method: "post",
    path,
    operationId,
    summary,
    tags: ["threads"],
    request: { params, ...body(req) },
    responses: { 200: json(res, "OK"), ...errors },
  });
}

const routes = {
  health: createRoute({
    method: "get",
    path: "/healthz",
    operationId: "health",
    tags: ["system"],
    responses: { 200: json(Health, "Healthy") },
  }),
  create: createRoute({
    method: "post",
    path: "/threads",
    operationId: "create_thread",
    summary: "Create a thread in a new Pi session; idempotent per thread ID",
    tags: ["threads"],
    request: body(CreateThread),
    responses: { 200: json(State, "Created, or already there"), ...errors },
  }),
  state: createRoute({
    method: "get",
    path: "/threads/{id}",
    operationId: "thread_state",
    tags: ["threads"],
    request: { params: ThreadId },
    responses: { 200: json(State, "The thread's state"), ...errors },
  }),
  submit: postWith("/threads/{id}/submit", "submit", "Send or steer with a message (§14.6)", ThreadId, Submit, Submitted),
  activity: postWith(
    "/threads/{id}/activity",
    "record_activity",
    "Record a person's action on one of the thread's machines, for the agent and the log (§14.3, §14.5)",
    ThreadId,
    Activity,
    ActivityRecorded,
  ),
  retry: postWith(
    "/threads/{id}/retry",
    "retry",
    "Continue a run that ended without an answer, with the thread's current settings",
    ThreadId,
    Retry,
    Submitted,
  ),
  abort: post("/threads/{id}/abort", "abort", "Stop the current work and withdraw queued input", ThreadId, State),
  archive: post("/threads/{id}/archive", "archive", "Stop the thread for good", ThreadId, State),
  unarchive: post("/threads/{id}/unarchive", "unarchive", "Take the thread out of the archive", ThreadId, State),
  delete: createRoute({
    method: "delete",
    path: "/threads/{id}",
    operationId: "delete_thread",
    summary: "Stop the thread's work and forget it; its session goes with its last thread",
    tags: ["threads"],
    request: { params: ThreadId },
    responses: { 204: { description: "Deleted, or never here" }, ...errors },
  }),
  compact: postWith(
    "/threads/{id}/compact",
    "compact",
    "Summarize the older context; placed at once when idle, else at the next turn boundary",
    ThreadId,
    Compact,
    State,
  ),
  decide: postWith(
    "/threads/{id}/approvals/{approval}",
    "decide",
    "Record a person's decision on a pending approval",
    ApprovalPath,
    Decision,
    ApprovalSchema,
  ),
  answer: postWith(
    "/threads/{id}/questions/{question}",
    "answer",
    "Record a person's answers to a pending question, or its dismissal",
    QuestionPath,
    AnswerQuestion,
    QuestionSchema,
  ),
  rollback: postWith("/threads/{id}/rollback", "rollback", "Roll the log back to an entry (§14.7)", ThreadId, Rollback, RollbackState),
  fork: postWith("/threads/{id}/fork", "fork", "A new thread from this one's log up to an entry (§14.7)", ThreadId, Fork, ForkState),
  clear: post("/threads/{id}/clear", "clear", "Start a new context with the next message (§14.13); only while idle", ThreadId, State),
  undoClear: post("/threads/{id}/clear/undo", "undo_clear", "Withdraw a pending clear; 409 once a message took it", ThreadId, State),
  setAccess: postWith(
    "/threads/{id}/access",
    "set_access",
    "Switch between supervised and full access; the next tool call goes by it",
    ThreadId,
    SetAccess,
    State,
  ),
  withdraw: createRoute({
    method: "delete",
    path: "/threads/{id}/queue/{queued}",
    operationId: "withdraw",
    summary: "Withdraw a queued message; 409 once it has started",
    tags: ["threads"],
    request: { params: QueuedPath },
    responses: { 200: json(State, "Withdrawn"), ...errors },
  }),
  editQueued: createRoute({
    method: "patch",
    path: "/threads/{id}/queue/{queued}",
    operationId: "edit_queued",
    summary: "Edit a queued message, or move it in the queue; 409 once it has started",
    tags: ["threads"],
    request: { params: QueuedPath, ...body(EditQueued) },
    responses: { 200: json(State, "Edited"), ...errors },
  }),
  steerQueued: createRoute({
    method: "post",
    path: "/threads/{id}/queue/{queued}/steer",
    operationId: "steer_queued",
    summary: "Send a queued message now, as a steer; 409 once it has started",
    tags: ["threads"],
    request: { params: QueuedPath },
    responses: { 200: json(Submitted, "Steered"), ...errors },
  }),
  entries: createRoute({
    method: "get",
    path: "/threads/{id}/entries",
    operationId: "entries",
    summary: "A page of the log: newest first before `before`, or oldest first after `after`",
    tags: ["threads"],
    request: { params: ThreadId, query: EntriesQuery },
    responses: { 200: json(EntriesPage, "A page of entries"), ...errors },
  }),
  events: createRoute({
    method: "get",
    path: "/threads/{id}/events",
    operationId: "events",
    summary: "Server-sent events: `entry` (new log entries), `live` (streaming progress), `queue` (the queued messages changed), `status`",
    tags: ["threads"],
    request: { params: ThreadId, query: z.object({ after: z.coerce.number().int().optional() }) },
    responses: {
      200: { description: "An event stream", content: { "text/event-stream": { schema: z.string() } } },
      ...errors,
    },
  }),
};

const approvalOut = (a: Approval) => ({
  id: a.id,
  call_id: a.callId,
  tool: a.tool,
  summary: a.summary,
  args: a.args as Record<string, unknown>,
  status: a.status,
  requested_at: a.requestedAt,
  ...(a.decidedBy !== undefined ? { decided_by: a.decidedBy } : {}),
  ...(a.decidedAt !== undefined ? { decided_at: a.decidedAt } : {}),
});

const questionOut = (q: Question) => ({
  id: q.id,
  call_id: q.callId,
  questions: q.questions,
  status: q.status,
  ...(q.answers !== undefined ? { answers: q.answers } : {}),
  requested_at: q.requestedAt,
  ...(q.answeredBy !== undefined ? { answered_by: q.answeredBy } : {}),
  ...(q.answeredAt !== undefined ? { answered_at: q.answeredAt } : {}),
});

const stateOut = (s: ThreadState) => {
  const { todos, ...rest } = s;
  return {
    ...rest,
    pending_approvals: s.pending_approvals.map(approvalOut),
    pending_questions: s.pending_questions.map(questionOut),
    ...(todos
      ? {
          todos: {
            ...(todos.explanation !== undefined ? { explanation: todos.explanation } : {}),
            steps: todos.steps,
            updated_at: todos.updatedAt,
          },
        }
      : {}),
  };
};

function problem(status: number, detail: string) {
  const titles: Record<number, string> = {
    401: "Unauthorized",
    400: "Bad Request",
    404: "Not Found",
    409: "Conflict",
    503: "Service Unavailable",
  };
  return new Response(JSON.stringify({ title: titles[status] ?? "Error", status, detail }), {
    status,
    headers: { "content-type": "application/problem+json" },
  });
}

function credentialMatches(header: string | undefined, credential: string) {
  const presented = header?.match(/^Bearer ([^\s]+)$/i)?.[1];
  if (presented === undefined) return false;
  const actual = Buffer.from(presented);
  const expected = Buffer.from(credential);
  return actual.length === expected.length && timingSafeEqual(actual, expected);
}

export function createApp(host?: Host, commands?: Commands, credential?: string, antigravity = new Antigravity()) {
  const app = new OpenAPIHono({
    defaultHook: (result) => {
      if (!result.success) return problem(400, result.error.issues.map((i) => `${i.path.join(".")}: ${i.message}`).join("; "));
      return undefined;
    },
  });
  app.onError((error) => {
    if (error instanceof HostError) return problem(error.status, error.message);
    if (error instanceof HeldElsewhere) return problem(409, error.message);
    console.error(error);
    return problem(503, (error as Error).message);
  });

  app.openapi(routes.health, (c) => c.json({ status: "ok" as const }, 200));
  if (host === undefined) return app;
  if (credential === undefined || credential.length < 32 || !/^[\x21-\x7e]+$/.test(credential)) {
    throw new Error("the agents sidecar needs a strong API credential");
  }
  const authenticate: MiddlewareHandler = async (c, next) => {
    if (!credentialMatches(c.req.header("authorization"), credential)) return problem(401, "missing or invalid sidecar credential");
    await next();
  };
  app.use("/threads", authenticate);
  app.use("/threads/*", authenticate);
  app.use("/claude/*", authenticate);
  app.post("/claude/messages", async (c) => {
    const token = c.req.header("anastro-claude-token");
    if (!token?.startsWith("sk-ant-oat01-")) return problem(400, "missing Claude Code subscription token");
    const body = ClaudeRequest.safeParse(await c.req.json());
    if (!body.success) return problem(400, "invalid Claude Code Messages request");
    return claudeMessages(body.data, token, c.req.raw.signal);
  });
  app.use("/antigravity/*", authenticate);
  const agyProblem = (e: unknown) => e instanceof AntigravityError
    ? problem(e.type === "invalid_request_error" ? 400 : e.type === "authentication_error" ? 401 : 503, e.message)
    : problem(503, e instanceof Error ? e.message : String(e));
  const agyAccount = (c: { req: { header(name: string): string | undefined } }) => {
    const credential = c.req.header("anastro-antigravity-credential");
    const account = c.req.header("anastro-antigravity-account");
    return credential && account && /^[0-9a-f-]{36}$/.test(account) ? { credential, account } : undefined;
  };
  app.post("/antigravity/messages", async (c) => {
    const who = agyAccount(c);
    if (!who) return problem(400, "missing Antigravity account or credential");
    const body = ClaudeRequest.safeParse(await c.req.json());
    if (!body.success) return problem(400, "invalid Antigravity Messages request");
    const session = c.req.header("anastro-antigravity-session");
    return antigravity.messages(body.data, who.account, who.credential, session, c.req.raw.signal);
  });
  app.post("/antigravity/models", async (c) => {
    const who = agyAccount(c);
    if (!who) return problem(400, "missing Antigravity account or credential");
    return antigravity.models(who.account, who.credential).then((m) => c.json(m), agyProblem);
  });
  app.post("/antigravity/logins", async (c) => antigravity.login().then((l) => c.json(l), agyProblem));
  app.post("/antigravity/logins/:id", async (c) => {
    const { code } = await c.req.json().catch(() => ({}));
    if (typeof code !== "string") return problem(400, "missing code");
    return antigravity.loginCode(c.req.param("id"), code).then((l) => c.json(l), agyProblem);
  });
  app.delete("/antigravity/logins/:id", async (c) => {
    await antigravity.cancelLogin(c.req.param("id"));
    return c.body(null, 204);
  });
  const dispatch = commands ?? { dispatch: (c: Parameters<typeof run>[1]) => run(host, c) };

  app.openapi(routes.create, async (c) => c.json(stateOut(await host.create(c.req.valid("json"))), 200));
  app.openapi(routes.state, async (c) => c.json(stateOut(await host.state(c.req.valid("param").id)), 200));
  app.openapi(routes.submit, async (c) => {
    const r = (await dispatch.dispatch({ op: "submit", thread: c.req.valid("param").id, args: c.req.valid("json") })) as {
      submission_id: number;
    };
    return c.json(r, 200);
  });
  app.openapi(routes.activity, async (c) =>
    c.json(
      (await dispatch.dispatch({ op: "activity", thread: c.req.valid("param").id, args: c.req.valid("json") })) as {
        submission_id: number;
        conversation_id: number;
        at: number;
      },
      200,
    ),
  );
  app.openapi(routes.retry, async (c) =>
    c.json(
      (await dispatch.dispatch({ op: "retry", thread: c.req.valid("param").id, args: c.req.valid("json") })) as {
        submission_id: number;
      },
      200,
    ),
  );
  app.openapi(routes.abort, async (c) =>
    c.json(stateOut((await dispatch.dispatch({ op: "abort", thread: c.req.valid("param").id })) as ThreadState), 200),
  );
  app.openapi(routes.compact, async (c) =>
    c.json(
      stateOut((await dispatch.dispatch({ op: "compact", thread: c.req.valid("param").id, args: c.req.valid("json") })) as ThreadState),
      200,
    ),
  );
  app.openapi(routes.archive, async (c) =>
    c.json(stateOut((await dispatch.dispatch({ op: "archive", thread: c.req.valid("param").id })) as ThreadState), 200),
  );
  app.openapi(routes.unarchive, async (c) =>
    c.json(stateOut((await dispatch.dispatch({ op: "unarchive", thread: c.req.valid("param").id })) as ThreadState), 200),
  );
  app.openapi(routes.delete, async (c) => {
    await dispatch.dispatch({ op: "delete", thread: c.req.valid("param").id });
    return c.body(null, 204);
  });
  app.openapi(routes.decide, async (c) => {
    const { id, approval } = c.req.valid("param");
    const r = (await dispatch.dispatch({ op: "decide", thread: id, approval, args: c.req.valid("json") })) as Approval;
    return c.json(approvalOut(r), 200);
  });
  app.openapi(routes.answer, async (c) => {
    const { id, question } = c.req.valid("param");
    const r = (await dispatch.dispatch({ op: "answer", thread: id, question, args: c.req.valid("json") })) as Question;
    return c.json(questionOut(r), 200);
  });
  app.openapi(routes.rollback, async (c) => {
    const r = (await dispatch.dispatch({ op: "rollback", thread: c.req.valid("param").id, args: c.req.valid("json") })) as ThreadState & {
      previous_conversation_id: number;
    };
    return c.json({ ...stateOut(r), previous_conversation_id: r.previous_conversation_id }, 200);
  });
  app.openapi(routes.fork, async (c) => {
    const r = (await dispatch.dispatch({ op: "fork", thread: c.req.valid("param").id, args: c.req.valid("json") })) as ThreadState & {
      at_entry: number;
    };
    return c.json({ ...stateOut(r), at_entry: r.at_entry }, 200);
  });
  app.openapi(routes.clear, async (c) =>
    c.json(stateOut((await dispatch.dispatch({ op: "clear", thread: c.req.valid("param").id })) as ThreadState), 200),
  );
  app.openapi(routes.undoClear, async (c) =>
    c.json(stateOut((await dispatch.dispatch({ op: "undo_clear", thread: c.req.valid("param").id })) as ThreadState), 200),
  );
  app.openapi(routes.setAccess, async (c) => {
    const { access } = c.req.valid("json");
    return c.json(stateOut((await dispatch.dispatch({ op: "set_access", thread: c.req.valid("param").id, access })) as ThreadState), 200);
  });
  app.openapi(routes.withdraw, async (c) => {
    const { id, queued } = c.req.valid("param");
    return c.json(stateOut((await dispatch.dispatch({ op: "withdraw", thread: id, queued })) as ThreadState), 200);
  });
  app.openapi(routes.editQueued, async (c) => {
    const { id, queued } = c.req.valid("param");
    return c.json(stateOut((await dispatch.dispatch({ op: "edit_queued", thread: id, queued, args: c.req.valid("json") })) as ThreadState), 200);
  });
  app.openapi(routes.steerQueued, async (c) => {
    const { id, queued } = c.req.valid("param");
    return c.json((await dispatch.dispatch({ op: "steer_queued", thread: id, queued })) as { submission_id: number }, 200);
  });
  app.openapi(routes.entries, async (c) => {
    const page = await host.entries(c.req.valid("param").id, c.req.valid("query"));
    return c.json(page as z.infer<typeof EntriesPage>, 200);
  });
  app.openapi(routes.events, async (c) => {
    const thread = c.req.valid("param").id;
    const after = c.req.valid("query").after;
    // Subscribe before streaming, so an unknown thread is a 404, and hold live events back until the backlog
    // after `after` is out, so nothing falls between the two.
    const held: HostEvent[] = [];
    let deliver = (e: HostEvent) => void held.push(e);
    const unsubscribe = await host.subscribe(thread, (e) => deliver(e));
    return streamSSE(c, async (stream) => {
      stream.onAbort(unsubscribe);
      let sent = after ?? 0;
      const send = async (e: HostEvent) => {
        if (e.type === "entry") {
          if (e.data.entry.id <= sent) return;
          sent = e.data.entry.id;
        }
        await stream.writeSSE({ event: e.type, data: JSON.stringify(e.type === "status" ? stateOut(e.data) : e.data) });
      };
      let cursor = after;
      while (cursor !== undefined) {
        const page = await host.entries(thread, { after: cursor, limit: 200 });
        for (const e of page.entries) await send({ type: "entry", data: e });
        cursor = page.next_after;
      }
      while (held.length > 0) await send(held.shift()!);
      // One write at a time, in order.
      let chain = Promise.resolve();
      deliver = (e) => {
        chain = chain.then(() => send(e)).catch(() => undefined);
      };
      while (!stream.aborted) {
        await stream.sleep(15_000);
        if (!stream.aborted) await stream.write(": keepalive\n\n");
      }
      unsubscribe();
    });
  });
  return app;
}

export function openapiDocument() {
  return createApp({} as Host, undefined, "openapi-generation-only-credential").getOpenAPI31Document({
    openapi: "3.1.0",
    info: { title: "Anastro agents (internal)", version: "0.1.0" },
  });
}
