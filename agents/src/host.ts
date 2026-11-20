import { pruneRetention } from "./retention";
// Hosts threads on Pi Durable (§14.9).
//
// A thread is a Pi conversation. A thread and the threads forked from it share
// one Pi session (one Harness over one `PostgresStorage`), since Pi forks are
// conversations of the same session; rollbacks fork the thread's conversation
// at the entry and make the fork its current branch, so the abandoned entries
// stay a side branch (§14.7). One sidecar at a time drives a session, under a
// Postgres lease it renews; another takes over a session whose holder stopped
// renewing (§14.10). Requests for a session another sidecar holds are queued
// in `pi.commands` for it (see `commands.ts`).
import type { JsonValue } from "@earendil-works/chord";
import { BACKGROUND_CONTEXT as context, type Context } from "@earendil-works/chord/context";
import { createModels, type MutableModels, type Provider } from "@earendil-works/pi-ai/models";
import {
  createRegistry,
  configure as configureAgent,
  defineDoc,
  defineExtension,
  GenerationTask,
  ToolTask,
  Harness,
  hook,
  InboxDoc,
  LiveDoc,
  ResetEntry,
  section,
  type Conversation,
  type ConversationId,
  type EntryId,
  type EntryRecord,
  type InboxState,
  type LiveState,
  type Registry,
  type Report,
  type SubmissionId,
  type SubmissionDraft,
  type UserInput,
} from "@earendil-works/pi-durable";
import type { Cluster } from "./anastrod/client";
import { content, edited, messageText, type Attachment, type AttachmentName } from "./attachments";
import { ApprovalsDoc, decide, pending, UnknownApproval, type AllowRule, type Approval, type ApprovalsState } from "./approvals";
import type { Sql } from "./db";
import { claim, LEASE_TTL_MS, orphaned, release, renew } from "./leases";
import { gatewayProvider, providerId, threadPayload, type Dialect, type GatewayModel } from "./models";
import { PostgresStorage, type Fence } from "./storage";
import { listTools, MCP_TOOLS_TTL_MS, mcpTools, toolsKey } from "./mcp";
import { answer, BadAnswer, pendingQuestions, QuestionConflict, questionTools, QuestionsDoc, type Question, type QuestionsState } from "./questions";
import { machineTools, MACHINES_PROMPT, reposPrompt, type ThreadInfo, type ToolDeps } from "./tools";
import { BROWSER_PROMPT, Browsers, browserTools } from "./browser";
import { HTML_PROMPT, htmlTools } from "./html";
import type { Socket } from "./cdp";
import { pullRequestTools } from "./pulls";
import { boardsState, boardTools, type BoardsState } from "./boards";
import { notesState, notesTools, type NotesState } from "./notes";
import { subagentTools, SUBAGENTS_PROMPT } from "./subagents";
import { configureAssistant, type ThreadKind } from "./assistant";
import { todoTools, TodosDoc, type Todos, type TodosState } from "./todos";
import { handoffText } from "./handoff";

export type ThreadStatus = "idle" | "running" | "waiting" | "failed" | "archived";
export type Access = "supervised" | "full";
export type SteerMode = "next_round" | "interrupt" | "queue";
/** Pi's thinking levels (§17.3). */
export type Effort = "off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max";

/** What a thread runs with besides its access (§14.6): unset fields stay as they are. */
export type Settings = {
  /** apid requests a portable context when changing the model or provider. */
  handoff?: boolean;
  model?: string;
  effort?: Effort;
  fast?: boolean;
  /** The model's context window, when apid knows it: Pi compacts by it. */
  context_window?: number;
  /** The gateway endpoint the model's account takes, and the account, when apid knows them (§17.3). */
  dialect?: Dialect;
  account?: string;
};

export type ThreadState = {
  thread_id: string;
  session_id: string;
  conversation_id: number;
  status: ThreadStatus;
  run_failure?: string;
  pending_approvals: Approval[];
  pending_questions: Question[];
  branches: { conversation_id: number; left_at_entry: number }[];
  queued: QueuedMessage[];
  /** The agent's latest task list on this branch. */
  todos?: Todos;
  /** `/clear` waits for the next message, which starts a new context (§14.13). */
  clear_pending: boolean;
};

/** A message sent with `queue` while the thread works, waiting in Pi's inbox (§14.6). */
export type QueuedMessage = {
  id: number;
  message: string;
  attachments: { name: string; media_type: string }[];
  created_at: string;
};

export type Workflow = {
  plan_mode?: boolean; access?: Access; reset_context?: boolean;
  key?: string;
  cards?: { id: string; revision: number }[];
};

export type Submit = Settings & {
  workflow?: Workflow;
  message: string;
  mode: SteerMode;
  request_id?: string;
  attachments?: Attachment[];
  /** Compact the context first: the message waits for the summary. */
  compact?: boolean;
  /** Who sent it: a steer declines the pending approvals in their name. */
  sent_by?: string;
};

/**
 * A person's action on one of the thread's machines from outside it (§14.3, §14.5): `text` is what the agent reads,
 * `data` what the log shows (apid's `ThreadActivity`).
 */
export type Activity = {
  text: string;
  data: Record<string, unknown>;
  request_id: string;
};

/** An edit of a queued message (§14.6); what's left out stays. */
export type EditQueued = {
  message?: string;
  /** New attachments, after the kept ones. */
  attachments?: Attachment[];
  /** Which of its `attachments` it keeps, by index; all by default. */
  keep_attachments?: number[];
  /** Its place in the queue: 0 is next. */
  position?: number;
};

const MAX_ATTACHMENTS = 10;

/** What a steer's request ID starts with; a queued message sent as one has its submission's ID after it. */
const STEER = "steer:";

/**
 * The entry kinds of a person's action on a thread's machine: what the log shows, and what the agent is told; and
 * what their submissions' request IDs start with.
 */
export const ACTIVITY = "anastro.activity";
export const ACTIVITY_TOLD = "anastro.activity-told";
const ACTIVITY_REQUEST = "activity:";
const ACTIVITY_TOLD_REQUEST = "activity-told:";

const COLUMNS =
  "thread_id, session_id, conversation_id, project_id, access, model, effort, fast, context_window, dialect, account, status, clear_pending, plan_mode, " +
  "coalesce((select t.kind from threads.threads t where t.id = pi.threads.thread_id), 'thread') as kind";

export type HostOptions = {
  sql: Sql;
  /** Unique to this process: the lease holder. */
  holder: string;
  /** Base URL of the inference gateway (`…/v1/inference`). */
  gateway: string;
  defaultModel: string;
  /** A thread token (§17.4): for model calls and the machine tools. `fresh` after a 401. */
  token(thread: string, fresh: boolean): Promise<string>;
  cluster(thread: string): Cluster;
  /** A machine's browser's DevTools socket, as a thread (§15.3); without it the browser tools say they can't. */
  browser?(thread: string, machine: string): Promise<Socket>;
  /** Defaults to reading `threads.allow_rules`. */
  allowRules?(project: string): Promise<AllowRule[]>;
  /** The model provider for a thread; defaults to the inference gateway. Tests swap in a fake. */
  provider?(thread: string, model: string): Provider;
  leaseTtlMs?: number;
  rolledBackRetentionMs?: number;
  /** Close a session nothing runs in after this long. */
  idleMs?: number;
  now?(): number;
  onReport?(report: Report): void;
};

type Row = {
  thread_id: string;
  session_id: string;
  conversation_id: number;
  project_id: string;
  access: Access;
  plan_mode: boolean;
  model: string | null;
  effort: Effort | null;
  fast: boolean;
  context_window: number | null;
  dialect: Dialect | null;
  account: string | null;
  status: ThreadStatus;
  clear_pending: boolean;
  /** An assistant's threads get its tools instead of the machine tools. */
  kind: ThreadKind;
};

type Selection = Pick<Row, "model" | "effort" | "fast" | "context_window" | "dialect" | "account">;
type SelectionsState = {
  current?: Selection;
  workflow?: { plan_mode: boolean; access: Access };
  appliedWorkflow?: number;
  appliedWorkflows?: string[];
  workflowCards?: Workflow["cards"];
  queued: { id: number; selection: Selection; handoff: boolean; workflow?: Workflow }[];
};

// A queued message keeps its selection until it runs, including after lease
// takeover. A fork gets no pending messages from its source.
const SelectionsDoc = defineDoc<SelectionsState>({
  kind: "anastro.selections", version: 1, scope: "conversation", history: "latest", fork: "initial",
  initial: () => ({ queued: [] }), checkpointWhen: () => true,
});

export class HostError extends Error {
  constructor(
    readonly status: 400 | 404 | 409 | 503,
    message: string,
  ) {
    super(message);
  }
}

/** The session is driven by another sidecar; forward the request to it. */
export class HeldElsewhere extends Error {
  constructor(
    readonly session: string,
    readonly holder: string,
  ) {
    super(`session ${session} is held by ${holder}`);
  }
}

class OpenSession {
  readonly threads = new Map<string, Row>();
  readonly byConversation = new Map<number, string>();
  readonly observed = new Map<number, () => void>();
  renewTimer: ReturnType<typeof setInterval> | undefined;
  lastBusy = Date.now();
  closed = false;
  /** The MCP tools installed (§19.9), and when they were last asked for. */
  mcpKey = "";
  mcpAt = 0;
  /** Each project's GitHub repositories, refreshed with the MCP tools. */
  repos = new Map<string, { repo: string; write: boolean }[]>();
  notes = new Map<string, NotesState | undefined>();
  boards = new Map<string, BoardsState | undefined>();

  constructor(
    readonly id: string,
    readonly harness: Harness,
    readonly models: MutableModels,
    readonly fence: Fence,
    readonly registry: Registry,
    readonly deps: ToolDeps,
  ) {}

  add(row: Row) {
    this.threads.set(row.thread_id, row);
    this.byConversation.set(row.conversation_id, row.thread_id);
  }
}

export class Host {
  private readonly sessions = new Map<string, Promise<OpenSession>>();
  private readonly listeners = new Map<string, Set<(event: HostEvent) => void>>();
  private readonly statusWrites = new Map<string, string>();
  private readonly queues = new Map<string, string>();
  private recoveryTimer: ReturnType<typeof setInterval> | undefined;
  private stopped = false;
  private readonly browsers: Browsers;

  constructor(private readonly opts: HostOptions) {
    this.browsers = new Browsers((thread, machine) =>
      opts.browser ? opts.browser(thread, machine) : Promise.reject(new Error("this sidecar can't reach machines")),
    );
  }

  private now() {
    return this.opts.now?.() ?? Date.now();
  }

  /** Look for sessions a dead sidecar left with work in them, and take them over (§14.10). */
  startRecovery(intervalMs = 5_000) {
    const tick = async () => {
      if (this.stopped) return;
      try {
        for (const session of await orphaned(this.opts.sql)) {
          if (!this.sessions.has(session)) await this.open(session).catch(() => undefined);
        }
        const retention = this.opts.rolledBackRetentionMs ?? 30 * 86400_000;
        const expired = await this.opts.sql<{session_id:string}[]>`
          select distinct p.session_id from pi.branches b join pi.threads p on p.thread_id=b.thread_id
          left join pi.leases l on l.session_id=p.session_id
          where b.created_at < now()-${retention} * interval '1 millisecond'
            and (l.session_id is null or l.expires_at<now()) limit 16`;
        for (const {session_id} of expired) if (!this.sessions.has(session_id)) await this.open(session_id).catch(()=>undefined);
        await this.pauseRevoked();
        for (const open of this.sessions.values()) {
          const session = await open;
          await pruneRetention(this.opts.sql, session.id, session.fence.holder, session.fence.epoch, this.opts.rolledBackRetentionMs ?? 30 * 86400_000);
        }
        await this.closeIdle();
      } catch (error) {
        console.error("recovery:", error);
      }
    };
    this.recoveryTimer = setInterval(tick, intervalMs);
    void tick();
  }

  /** A revocation is durable in Postgres, so every session holder catches it after failover too. */
  async pauseRevoked() {
    for (const open of this.sessions.values()) await this.pauseRevokedSession(await open);
  }

  private async pauseRevokedSession(session: OpenSession) {
    const revoked = await this.opts.sql<{ id: string }[]>`
      select id from threads.threads where id = any(${[...session.threads.keys()]}) and access_revoked_at is not null`;
    for (const { id } of revoked) {
      const row = session.threads.get(id);
      if (!row) continue;
      await (await this.conversation(session, row)).abort(context, { background: true });
      await this.refresh(session, id);
    }
  }

  async stop() {
    this.stopped = true;
    if (this.recoveryTimer) clearInterval(this.recoveryTimer);
    for (const id of [...this.sessions.keys()]) await this.closeSession(id, true);
    this.browsers.closeAll();
  }

  // Sessions

  private async row(thread: string): Promise<Row> {
    const rows = await this.opts.sql<Row[]>`
      select ${this.opts.sql.unsafe(COLUMNS)} from pi.threads where thread_id = ${thread}`;
    if (rows[0] === undefined) throw new HostError(404, `no thread ${thread}`);
    return rows[0];
  }

  /** The open session a thread lives in, claiming it if nobody holds it. */
  private async sessionOf(thread: string): Promise<{ session: OpenSession; row: Row }> {
    const row = await this.row(thread);
    const session = await this.open(row.session_id);
    const current = session.threads.get(thread);
    if (current === undefined) {
      // Created by another sidecar since this one opened the session.
      session.add(row);
      this.register(session, row);
    }
    return { session, row: session.threads.get(thread)! };
  }

  /** Whether this process drives the thread's session now. */
  async holds(thread: string): Promise<boolean> {
    const row = await this.row(thread);
    return this.sessions.has(row.session_id);
  }

  private open(id: string): Promise<OpenSession> {
    let opening = this.sessions.get(id);
    if (opening === undefined) {
      opening = this.openSession(id);
      this.sessions.set(id, opening);
      opening.catch(() => this.sessions.delete(id));
    }
    return opening;
  }

  private async openSession(id: string): Promise<OpenSession> {
    const sql = this.opts.sql;
    await sql`insert into pi.sessions (id) values (${id}) on conflict do nothing`;
    const ttl = this.opts.leaseTtlMs ?? LEASE_TTL_MS;
    const fence = await claim(sql, id, this.opts.holder, ttl);
    if (fence === undefined) {
      const [h] = await sql<{ holder: string }[]>`select holder from pi.leases where session_id = ${id}`;
      throw new HeldElsewhere(id, h?.holder ?? "another sidecar");
    }
    // Fence unfinished tasks before the Harness can schedule recovered work.
    await sql.begin(async (tx) => {
      await tx`select 1 from pi.leases where session_id=${id} and holder=${fence.holder} and epoch=${fence.epoch} for update`;
      await tx`with recursive revoked(id) as (
        select p.conversation_id from pi.threads p join threads.threads t on t.id=p.thread_id where p.session_id=${id} and t.access_revoked_at is not null
        union select c.id from pi.conversations c join revoked r on c.owner_conversation_id=r.id where c.session_id=${id}
      ) update pi.tasks set abort_requested=true, record=(record::jsonb || '{"abortRequested":true}'::jsonb)::text
        where session_id=${id} and status <> 'terminal' and conversation_id in (select id from revoked)`;
    });
    const storage = await PostgresStorage.open(sql, id, fence);
    const models = createModels();
    let session!: OpenSession;
    const registry = createRegistry();
    const deps: ToolDeps = {
      thread: (conversationId) => {
        const thread = session.byConversation.get(conversationId);
        const row = thread === undefined ? undefined : session.threads.get(thread);
        return row && ({ thread: row.thread_id, project: row.project_id, access: row.access, plan_mode: row.plan_mode, kind: row.kind } satisfies ThreadInfo);
      },
      cluster: (thread) => this.opts.cluster(thread),
      allowRules: (project) => (this.opts.allowRules ?? ((p) => allowRules(sql, p)))(project),
    };
    registry.install(machineTools(deps));
    registry.install(browserTools(deps, this.browsers));
    registry.install(htmlTools(deps, this.browsers));
    registry.install(questionTools());
    registry.install(todoTools());
    registry.install(pullRequestTools(deps));
    registry.install(subagentTools(deps));
    registry.install(notesTools(deps, (project) => session.notes.get(project)));
    registry.install(boardTools(deps, (project) => session.boards.get(project)));
    registry.install(
      defineExtension({
        name: "anastro",
        hooks: [hook(ToolTask, {
          beforeTool: (call, api) => {
            if (!deps.thread(api.conversationId)?.plan_mode) return;
            // Shell commands are individually approved by the normal gate.
            // MCP tools enforce their read-only annotation in that gate.
            if (call.name.startsWith("mcp__") || ["bash", "machine_list", "fs_diff", "board_list", "board_get", "board_read", "board_step_done", "user_ask", "todo_update"].includes(call.name)) return;
            return { block: "Plan mode: investigate and propose a plan. Move the card to an implementation step before using this tool." };
          },
        })],
        sections: [
          section("anastro-workflow", (input) => deps.thread(input.conversationId)?.plan_mode
            ? "You are in plan mode. Investigate, ask questions, and write a plan. Do not implement changes. Shell commands require approval; use them only to inspect. Finish by presenting the plan."
            : undefined, { tag: false }),
          section("anastro", () => `${MACHINES_PROMPT}\n\n${BROWSER_PROMPT}\n\n${HTML_PROMPT}\n\n${SUBAGENTS_PROMPT}`, { tag: false }),
          section("anastro-repos", (input) => {
            const project = deps.thread(input.conversationId)?.project;
            return project === undefined ? undefined : reposPrompt(session.repos.get(project));
          }, { tag: false }),
        ],
      }),
    );
    // A thread in fast mode asks for priority processing, and a Claude thread for its effort; the gateway puts
    // them as the provider takes them (§17.3).
    registry.install(
      defineExtension({
        name: "anastro-fast",
        hooks: [
          hook(GenerationTask, {
            afterRun: async (_run, api) => {
              const thread = session.byConversation.get(api.conversationId);
              const row = thread === undefined ? undefined : session.threads.get(thread);
              if (row) await this.applyQueuedSelection(session, row);
            },
            beforeProviderRequest: async ({ model, payload }, api) => {
              const thread = session.byConversation.get(api.conversationId);
              const row = thread === undefined ? undefined : session.threads.get(thread);
              // A cached or local response can finish before the 50 ms observer
              // refresh. Persist the running state before sending the request
              // so board steps always see both sides of the turn.
              if (thread) await this.refresh(session, thread);
              const next = row && threadPayload(model.api, payload, row);
              return next === undefined ? undefined : { payload: next };
            },
          }),
        ],
      }),
    );
    const harness = await Harness.open(
      storage,
      {
        models,
        registry,
        ...(this.opts.now ? { now: this.opts.now } : {}),
        settings: { progress: { partialIntervalMs: 250, outputIntervalMs: 250 } },
        onReport: (report) => {
          this.opts.onReport?.(report);
          if (report.kind === "storage_failed") void this.closeSession(id, false);
        },
      },
      context,
    );
    session = new OpenSession(id, harness, models, fence, registry, deps);
    for (const row of await sql<Row[]>`
      select ${sql.unsafe(COLUMNS)} from pi.threads where session_id = ${id}`) {
      const selected = (await harness.snapshot(SelectionsDoc, row.conversation_id as ConversationId, context)) as SelectionsState | undefined;
      if (selected?.workflow) {
        Object.assign(row, selected.workflow);
        await this.persistWorkflow(row, selected.workflowCards);
      }
      const restore = selected?.current && this.selectionChanged(row, selected.current);
      if (restore) Object.assign(row, selected.current);
      session.add(row);
      this.register(session, row);
      if (restore) await this.persistSelection(row);
    }
    session.renewTimer = setInterval(
      () =>
        void renew(sql, id, fence, ttl)
          .then((held) => {
            if (!held) void this.closeSession(id, false);
          })
          .catch((error) => console.error(`renewing ${id}:`, error)),
      Math.max(1_000, Math.floor(ttl / 4)),
    );
    void harness.closed.then(() => void this.closeSession(id, false));
    await this.refreshMcp(session, true);
    await this.pauseRevokedSession(session);
    harness.resume();
    return session;
  }

  /**
   * Install the MCP tools the session's threads can use now (§19.9), asking apid at most once a minute unless `force`.
   * A call the model makes meanwhile to a tool that went away gets an error result.
   */
  private async refreshMcp(session: OpenSession, force = false) {
    if (!force && Date.now() - session.mcpAt < MCP_TOOLS_TTL_MS) return;
    session.mcpAt = Date.now();
    const threads = [...session.threads.values()].filter((r) => r.status !== "archived");
    const projects = [...new Set(threads.map((r) => r.project_id))];
    const repos = await this.opts.sql<{ project_id: string; repo: string; write: boolean }[]>`
      select r.project_id, r.repo, r.write from integrations.project_repos r
        join integrations.github_installations i on i.id = r.installation_id
        where r.project_id = any(${projects}::uuid[]) and i.removed_at is null and i.suspended_at is null
        order by r.repo`;
    session.repos = new Map(projects.map((p) => [p, repos.filter((r) => r.project_id === p).map(({ repo, write }) => ({ repo, write }))]));
    // Read as one of the project's threads: a thread's token is what notes turned off for agents refuse.
    const first = (p: string) => threads.find((r) => r.project_id === p)!.thread_id;
    const [notes, boards, list] = await Promise.all([
      Promise.all(projects.map(async (p) => [p, await notesState(session.deps, first(p), p)] as const)),
      Promise.all(projects.map(async (p) => [p, await boardsState(session.deps, first(p))] as const)),
      listTools(threads.map((r) => ({ thread: r.thread_id, cluster: this.opts.cluster(r.thread_id) }))),
    ]);
    session.notes = new Map(notes);
    session.boards = new Map(boards);
    const key = toolsKey(list);
    if (key === session.mcpKey) return;
    session.mcpKey = key;
    session.registry.install(mcpTools(list, session.deps));
  }

  /** A thread's model provider, and a watch that keeps its status current. */
  private register(session: OpenSession, row: Row) {
    configureAssistant(session.registry, session.deps, row.kind);
    session.models.setProvider(this.providerFor(row));
    this.observe(session, row.conversation_id);
  }

  private observe(session: OpenSession, conversationId: number) {
    if (session.observed.has(conversationId)) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const changed = () => {
      timer ??= setTimeout(() => {
        timer = undefined;
        const thread = session.byConversation.get(conversationId);
        if (thread !== undefined) void this.refresh(session, thread).catch(() => undefined);
      }, 50);
    };
    session.observed.set(conversationId, () => {});
    void session.harness
      .observeConversation(
        conversationId as ConversationId,
        {
          advance: (call) => {
            if (call.kind !== "value") return;
            const thread = session.byConversation.get(conversationId);
            if (thread !== undefined) this.emitEntries(session, thread, conversationId, call.value.entries);
            changed();
          },
          end: () => {},
        },
        context,
      )
      .then((observation) => {
        session.observed.set(conversationId, () => observation.detach());
        const thread = session.byConversation.get(conversationId);
        if (thread !== undefined) this.emitEntries(session, thread, conversationId, observation.value.entries);
        changed();
      })
      .catch(() => session.observed.delete(conversationId));
  }

  private lastEntry = new Map<string, number>();
  /** Each thread's entries go out in order, each batch once it knows which of them are steers. */
  private emitting = new Map<string, Promise<void>>();

  private emitEntries(session: OpenSession, thread: string, conversationId: number, entries: readonly EntryRecord[]) {
    const emit = async () => {
      const last = this.lastEntry.get(thread) ?? 0;
      const fresh = entries.filter((e) => e.id > last);
      if (fresh.length === 0) return;
      this.lastEntry.set(thread, Math.max(...fresh.map((e) => e.id as number)));
      const row = session.threads.get(thread);
      const steers = row ? await this.steersIn(row, conversationId, fresh).catch(() => new Map()) : new Map();
      for (const entry of fresh) {
        const steer = steers.get(entry.id as number);
        this.emit(thread, { type: "entry", data: { conversation_id: conversationId, entry: steer ? { ...entry, steer } : entry } });
      }
    };
    this.emitting.set(thread, (this.emitting.get(thread) ?? Promise.resolve()).then(emit, emit));
  }

  /** Recompute a thread's status, publish it, and store it for apid's lists. */
  private async refresh(session: OpenSession, thread: string): Promise<ThreadState> {
    const row = session.threads.get(thread)!;
    const conversationId = row.conversation_id as ConversationId;
    const live = (await session.harness.snapshot(LiveDoc, conversationId, context)) as LiveState | undefined;
    const approvals = (await session.harness.snapshot(ApprovalsDoc, conversationId, context)) as ApprovalsState | undefined;
    const questions = (await session.harness.snapshot(QuestionsDoc, conversationId, context)) as QuestionsState | undefined;
    const inbox = (await session.harness.snapshot(InboxDoc, conversationId, context)) as InboxState | undefined;
    const todos = (await session.harness.snapshot(TodosDoc, conversationId, context)) as TodosState | undefined;
    if (live?.run !== undefined) session.lastBusy = Date.now();
    const state = await this.stateOf(row, live, approvals, questions, inbox, todos);
    // What a waiting thread waits on, for apid's lists' labels.
    const waitingOn = state.status !== "waiting" ? null : state.pending_approvals.length > 0 ? "approval" : "question";
    if (this.statusWrites.get(thread) !== `${state.status}:${waitingOn}`) {
      this.statusWrites.set(thread, `${state.status}:${waitingOn}`);
      row.status = state.status;
      // The cache above starts empty when this process does, so only a real
      // change may touch `updated_at`: apid's lists show it as the thread's
      // last activity.
      await this.opts.sql`
        update pi.threads set status = ${state.status}, waiting_on = ${waitingOn}, updated_at = now()
        where thread_id = ${thread} and status <> 'archived'
          and (status, waiting_on) is distinct from (${state.status}::text, ${waitingOn}::text)`;
    }
    const queue = JSON.stringify(state.queued);
    if (this.queues.get(thread) !== queue) {
      this.queues.set(thread, queue);
      this.emit(thread, { type: "queue", data: { conversation_id: row.conversation_id, queued: state.queued } });
      await this.sweepQueued(thread);
    }
    this.emit(thread, { type: "status", data: state });
    if (live !== undefined) this.emit(thread, { type: "live", data: { conversation_id: row.conversation_id, live } });
    return state;
  }

  private async stateOf(
    row: Row,
    live: LiveState | undefined,
    approvals: ApprovalsState | undefined,
    questions: QuestionsState | undefined,
    inbox: InboxState | undefined,
    todos: TodosState | undefined,
  ): Promise<ThreadState> {
    const running = new Set((live?.tools ?? []).filter((t) => t.status !== "done").map((t) => t.callId));
    // An approval or question whose call no longer runs (a restart interrupted it) isn't waiting for anyone.
    const waiting = pending(approvals).filter((a) => running.has(a.callId));
    const asking = pendingQuestions(questions).filter((q) => running.has(q.callId));
    const revoked = await this.opts.sql`select 1 from threads.threads where id=${row.thread_id} and access_revoked_at is not null`;
    const status: ThreadStatus =
      revoked.length ? "failed" : row.status === "archived"
        ? "archived"
        : waiting.length > 0 || asking.length > 0
          ? "waiting"
          : live?.run !== undefined
            ? "running"
            : live?.runFailure !== undefined
              ? "failed"
              : "idle";
    const branches = await this.opts.sql<{ conversation_id: number; left_at_entry: number }[]>`
      select conversation_id, left_at_entry from pi.branches where thread_id = ${row.thread_id} order by created_at`;
    return {
      thread_id: row.thread_id,
      session_id: row.session_id,
      conversation_id: row.conversation_id,
      status,
      ...(revoked.length ? {run_failure:"Paused because the acting-as user's access was revoked. An editor must take over this thread to continue."} : live?.runFailure ? { run_failure: live.runFailure.reason } : {}),
      pending_approvals: waiting,
      pending_questions: asking,
      branches: [...branches],
      queued: await this.queuedOf(row, inbox),
      ...(todos?.todos ? { todos: todos.todos } : {}),
      clear_pending: row.clear_pending,
    };
  }

  /** The follow-ups waiting in the inbox, oldest first, with what `pi.queued` noted of them. */
  private async queuedOf(row: Row, inbox: InboxState | undefined): Promise<QueuedMessage[]> {
    const items = (inbox?.items ?? []).flatMap((i) => (i.mode === "followUp" ? [i] : []));
    if (items.length === 0) return [];
    const ids = items.map((i) => i.id as number);
    // `pi.submissions` keeps request IDs JSON-encoded, as Pi's SQLite storage does.
    const notes =await this.opts.sql<{ id: number; attachments: string; created_at: Date }[]>`
      select s.id, q.attachments::text as attachments, q.created_at
      from pi.submissions s join pi.queued q on q.thread_id = ${row.thread_id} and q.request_id = s.request_id::jsonb #>> '{}'
      where s.session_id = ${row.session_id} and s.conversation_id = ${row.conversation_id} and s.id in ${this.opts.sql(ids)}`;
    const byId = new Map(notes.map((n) => [n.id, n]));
    return items.map((i) => {
      const input = i.content as UserInput;
      const note = byId.get(i.id as number);
      return {
        id: i.id as number,
        message: messageText(input),
        // Without a note, the names the content keeps: its text files'.
        attachments: note ? (JSON.parse(note.attachments) as QueuedMessage["attachments"]) : namesIn(input),
        created_at: (note?.created_at ?? new Date(0)).toISOString(),
      };
    });
  }

  /** Forget the notes of messages no longer queued; one younger than a minute may be for a message being admitted. */
  private async sweepQueued(thread: string) {
    await this.opts.sql`
      delete from pi.queued q where q.thread_id = ${thread} and q.created_at < now() - interval '1 minute'
      and not exists (
        select 1 from pi.submissions s join pi.threads t on t.session_id = s.session_id
        where t.thread_id = q.thread_id and s.request_id::jsonb #>> '{}' = q.request_id and s.status = 'queued')`;
  }

  private async closeSession(id: string, releaseLease: boolean) {
    const opening = this.sessions.get(id);
    if (opening === undefined) return;
    this.sessions.delete(id);
    const session = await opening.catch(() => undefined);
    if (session === undefined || session.closed) return;
    session.closed = true;
    if (session.renewTimer) clearInterval(session.renewTimer);
    for (const detach of session.observed.values()) detach();
    await session.harness.close(context).catch(() => undefined);
    if (releaseLease) await release(this.opts.sql, id, session.fence).catch(() => undefined);
    for (const thread of session.threads.keys()) {
      this.statusWrites.delete(thread);
      this.queues.delete(thread);
    }
  }

  /** Close sessions nothing has run in for `idleMs`, so memory follows the active threads. */
  private async closeIdle() {
    const idleMs = this.opts.idleMs ?? 10 * 60_000;
    for (const [id, opening] of this.sessions) {
      const session = await opening.catch(() => undefined);
      if (session === undefined) continue;
      const busy = [...session.threads.values()].some((r) => r.status === "running" || r.status === "waiting");
      if (!busy && Date.now() - session.lastBusy > idleMs) await this.closeSession(id, true);
    }
  }

  // Threads

  /** Create a thread in a new session, and start it on `message` if given. Idempotent per thread ID. */
  async create(req: Settings & {
    thread_id: string;
    project_id: string;
    access: Access;
    message?: string;
    attachments?: Attachment[];
    request_id?: string;
  }): Promise<ThreadState> {
    const existing = await this.opts.sql<{ n: number }[]>`select 1 as n from pi.threads where thread_id = ${req.thread_id}`;
    if (existing.length === 0) {
      const sessionId = crypto.randomUUID();
      await this.opts.sql`insert into pi.sessions (id) values (${sessionId})`;
      const session = await this.open(sessionId);
      const model = req.model ?? this.opts.defaultModel;
      const row: Row = {
        thread_id: req.thread_id,
        session_id: sessionId,
        conversation_id: 0,
        project_id: req.project_id,
        access: req.access,
        plan_mode: false,
        model,
        effort: req.effort ?? null,
        fast: req.fast ?? false,
        context_window: req.context_window ?? null,
        dialect: req.dialect ?? null,
        account: req.account ?? null,
        status: "idle",
        clear_pending: false,
        kind: await this.kindOf(req.thread_id),
      };
      session.models.setProvider(this.providerFor(row));
      const root = await session.harness.root(context, { agent: this.agentOf(row) });
      row.conversation_id = root.id;
      await this.opts.sql`
        insert into pi.threads (thread_id, session_id, conversation_id, project_id, access, model, effort, fast, context_window,
                                dialect, account)
        values (${row.thread_id}, ${sessionId}, ${root.id}, ${row.project_id}, ${row.access}, ${model},
                ${row.effort}, ${row.fast}, ${row.context_window}, ${row.dialect}, ${row.account})`;
      session.add(row);
      this.register(session, row);
      await this.refreshMcp(session, true);
    }
    if (req.message !== undefined || req.attachments !== undefined) {
      await this.submit(req.thread_id, {
        message: req.message ?? "",
        mode: "queue",
        request_id: req.request_id ?? `create:${req.thread_id}`,
        ...(req.attachments ? { attachments: req.attachments } : {}),
      });
    }
    return this.state(req.thread_id);
  }

  /** `previous`: the model the thread is switching from, which a call under way may still resolve. */
  private providerFor(row: Row, previous?: GatewayModel): Provider {
    const model = this.gatewayModel(row);
    const models = previous !== undefined && previous.id !== model.id ? [model, previous] : [model];
    return (
      this.opts.provider?.(row.thread_id, model.id) ??
      gatewayProvider({
        thread: row.thread_id,
        gateway: this.opts.gateway,
        models,
        token: (t) => this.opts.token(t, false),
        ...(row.effort ? { effort: row.effort } : {}),
      })
    );
  }

  private gatewayModel(row: Row): GatewayModel {
    return {
      id: row.model ?? this.opts.defaultModel,
      ...(row.dialect ? { dialect: row.dialect } : {}),
      ...(row.account ? { account: row.account } : {}),
      ...(row.context_window ? { contextWindow: row.context_window } : {}),
    };
  }

  private async kindOf(thread: string): Promise<ThreadKind> {
    const [t] = await this.opts.sql<{ kind: ThreadKind }[]>`select kind from threads.threads where id = ${thread}`;
    return t?.kind ?? "thread";
  }

  /** What the thread's conversation runs with: its model and effort. */
  private agentOf(row: Row) {
    return {
      model: { provider: providerId(row.thread_id), modelId: row.model ?? this.opts.defaultModel },
      thinkingLevel: row.effort,
    };
  }

  private selection(row: Row, change: Settings = {}): Selection {
    const model = change.model ?? row.model ?? this.opts.defaultModel;
    const same = model === (row.model ?? this.opts.defaultModel);
    return {
      model, effort: change.effort ?? row.effort, fast: change.fast ?? row.fast,
      context_window: change.context_window ?? (same ? row.context_window : null),
      dialect: change.dialect ?? (same ? row.dialect : null),
      account: change.account ?? (same ? row.account : null),
    };
  }

  private selectionChanged(row: Row, next: Selection): boolean {
    return Object.entries(next).some(([key, value]) => row[key as keyof Selection] !== value);
  }

  private needsHandoff(row: Row, next: Selection): boolean {
    const sameAccount = row.account !== null && row.account === next.account;
    const sameDialect = (row.dialect ?? "chat_completions") === (next.dialect ?? "chat_completions");
    return row.account !== next.account || !sameDialect || (!sameAccount && row.model !== next.model);
  }

  private async persistSelection(row: Row) {
    await this.opts.sql`
      update pi.threads set model = ${row.model}, effort = ${row.effort}, fast = ${row.fast}, context_window = ${row.context_window},
                            dialect = ${row.dialect}, account = ${row.account}, updated_at = now()
      where thread_id = ${row.thread_id}`;
  }

  /** Only at an idle or completed-turn boundary. This doesn't drain the inbox. */
  private async applySelection(session: OpenSession, row: Row, next: Selection, handoff: boolean, queuedId?: number, workflow?: Workflow): Promise<boolean> {
    const changed = this.selectionChanged(row, next);
    if (!changed && queuedId === undefined && !workflow) return true;
    const conversation = await this.conversation(session, row);
    const view = !workflow?.reset_context && changed && handoff && this.needsHandoff(row, next) && !row.clear_pending ? await conversation.context(context) : undefined;
    const applied = await conversation.commit(async (tx) => {
      if (queuedId !== undefined) {
        const inbox = await tx.doc(InboxDoc, conversation.id);
        const first = inbox.items.find((i) => i.mode === "steer") ?? inbox.items.find((i) => i.mode === "followUp");
        if (first?.id !== queuedId) return false;
      }
      const selected = await tx.doc(SelectionsDoc, conversation.id);
      if (workflow && (queuedId === undefined || selected.appliedWorkflow !== queuedId)
          && (!workflow.key || !selected.appliedWorkflows?.includes(workflow.key))) {
        selected.workflow = {
          plan_mode: workflow.plan_mode ?? row.plan_mode,
          access: workflow.access ?? row.access,
        };
        if (workflow.reset_context) await tx.appendEntry(ResetEntry, conversation.id, { head: "self", model: [] });
        if (queuedId !== undefined) selected.appliedWorkflow = queuedId;
        else delete selected.appliedWorkflow;
        if (workflow.key) selected.appliedWorkflows = [...(selected.appliedWorkflows ?? []), workflow.key];
        if (workflow.cards) selected.workflowCards = workflow.cards;
        else delete selected.workflowCards;
      }
      if (!changed) return true;
      const live = await tx.doc(LiveDoc, conversation.id);
      if (view?.messages.length && live.run && !live.run.afterRun) throw new HostError(409, "the thread started another turn; retry the message");
      selected.current = next;
      await configureAgent(tx, conversation.id, this.agentOf({ ...row, ...next }));
      if (view?.messages.length) {
        await tx.appendEntry(ResetEntry, conversation.id, {
          head: "self", model: [{ role: "user", content: handoffText(view.messages, next.context_window ?? undefined), timestamp: this.now() }],
        });
      }
      return true;
    }, context);
    if (applied && workflow) {
      const selected = (await session.harness.snapshot(SelectionsDoc, conversation.id, context)) as SelectionsState;
      if (selected.workflow) {
        Object.assign(row, selected.workflow);
        await this.persistWorkflow(row, selected.workflowCards);
      }
    }
    if (!applied || !changed) return applied;
    const previous = this.gatewayModel(row);
    Object.assign(row, next);
    session.models.setProvider(this.providerFor(row, previous));
    await this.persistSelection(row);
    return true;
  }

  /** Repeatable after takeover: clear only the entry revision this turn consumed. */
  private async persistWorkflow(row: Row, cards: Workflow["cards"]) {
    await this.opts.sql.begin(async (tx) => {
      await tx`update pi.threads set plan_mode=${row.plan_mode}, access=${row.access} where thread_id=${row.thread_id}`;
      await tx`update threads.threads set access=${row.access} where id=${row.thread_id}`;
      for (const card of cards ?? []) {
        await tx`update boards.cards set workflow='{}' where id=${card.id} and thread_id=${row.thread_id} and workflow_revision=${card.revision}`;
      }
    });
  }

  private async configure(session: OpenSession, row: Row, change: Settings) {
    await this.applySelection(session, row, this.selection(row, change), change.handoff === true);
  }

  /** The native final boundary places these messages after the handoff. */
  private async applyQueuedSelection(session: OpenSession, row: Row): Promise<boolean> {
    const conversation = await this.conversation(session, row);
    for (;;) {
      const inbox = (await session.harness.snapshot(InboxDoc, conversation.id, context)) as InboxState | undefined;
      const selections = (await session.harness.snapshot(SelectionsDoc, conversation.id, context)) as SelectionsState | undefined;
      const first = inbox?.items.find((i) => i.mode === "steer") ?? inbox?.items.find((i) => i.mode === "followUp");
      const selected = selections?.queued.find((q) => q.id === first?.id);
      if (!selected) return false;
      // Keep the selection until placement so takeover can repeat it. Recheck
      // its position in the commit, since the person can reorder or withdraw it.
      if (await this.applySelection(session, row, selected.selection, selected.handoff, selected.id, selected.workflow)) return true;
    }
  }

  /** Stop this turn, preserving queued input and independent background work. */
  private async stopRun(session: OpenSession, conversation: Conversation): Promise<boolean> {
    let stopped = false;
    for (;;) {
      const live = (await session.harness.snapshot(LiveDoc, conversation.id, context)) as LiveState | undefined;
      if (!live?.run) return stopped;
      const task = live.run.taskId;
      await session.harness.abortTask(task, context);
      await session.harness.waitForTask(task, context);
      stopped = true;
    }
  }

  /** A restarted steer runs first; existing follow-ups keep their place. */
  private async admit(conversation: Conversation, draft: SubmissionDraft, restart = false): Promise<number> {
    return conversation.commit(async (tx) => {
      const inbox = await tx.doc(InboxDoc, conversation.id);
      const saved = restart ? JSON.parse(JSON.stringify(inbox.items)) as InboxState["items"] : [];
      if (restart) inbox.items = [];
      const id = await conversation.submit(tx, draft);
      if (restart) inbox.items.push(...saved);
      return id;
    }, context);
  }

  private async conversation(session: OpenSession, row: Row): Promise<Conversation> {
    const conversation = await session.harness.conversation(row.conversation_id as ConversationId, context);
    if (conversation === undefined) throw new HostError(404, `thread ${row.thread_id} has no conversation`);
    return conversation;
  }

  private async requireAccess(thread: string) {
    const rows = await this.opts.sql`select 1 from threads.threads where id = ${thread} and access_revoked_at is not null`;
    if (rows.length) throw new HostError(409, "thread paused because its acting-as user's access was revoked; an editor must take it over");
  }

  private notArchived(row: Row) {
    if (row.status === "archived") throw new HostError(409, `thread ${row.thread_id} is archived`);
  }

  /**
   * Send a message (§14.6). `queue` runs after the current work (or now, when idle); `next_round` joins the running
   * work after the current tool round; `interrupt` also aborts the tool calls running now, so a running `bash` is
   * interrupted and recorded as such, then delivers the message. Queued selections apply at their own turn;
   * a provider-changing steer cancels the active turn and hands its context to the replacement.
   */
  async submit(thread: string, req: Submit): Promise<{ submission_id: number }> {
    const { session, row } = await this.sessionOf(thread);
    this.notArchived(row);
    await this.requireAccess(row.thread_id);
    const conversation = await this.conversation(session, row);
    if (req.workflow && req.mode !== "queue") throw new HostError(400, "workflow controls require a queued turn");
    const requestId = req.mode === "queue" ? (req.request_id ?? crypto.randomUUID()) : `${STEER}${req.request_id ?? crypto.randomUUID()}`;
    const draft: SubmissionDraft = {
      type: "input", content: content(req.message, req.attachments),
      whenBusy: req.mode === "queue" ? "followUp" : "steer", requestId,
    };
    const existing = await conversation.commit((tx) => tx.submissionByRequest(conversation.id, requestId), context);
    if (existing) return { submission_id: existing.id };
    let compacted = false;
    if (req.mode === "queue" && req.compact && !row.clear_pending) {
      const live = (await session.harness.snapshot(LiveDoc, conversation.id, context)) as LiveState | undefined;
      if (live?.run) { await this.compacted(session, conversation); compacted = true; }
    }
    if (req.mode === "queue") {
      const names = (req.attachments ?? []).map((a) => ({ name: a.name, media_type: a.media_type }));
      await this.opts.sql`
        insert into pi.queued (thread_id, request_id, attachments)
        values (${thread}, ${requestId}, ${JSON.stringify(names)}::text::jsonb) on conflict do nothing`;
      for (;;) {
        const admitted = await conversation.commit(async (tx) => {
          const live = await tx.doc(LiveDoc, conversation.id);
          if (!live.run) return { status: "idle" as const };
          // afterRun may have already inspected the inbox. Wait for that final
          // boundary instead of admitting a selection too late for it to apply.
          if (live.run.afterRun) return { status: "finishing" as const };
          const id = await conversation.submit(tx, draft);
          const selected = await tx.doc(SelectionsDoc, conversation.id);
          const inbox = await tx.doc(InboxDoc, conversation.id);
          const ids = new Set(inbox.items.map((i) => i.id as number));
          selected.queued = selected.queued.filter((q) => ids.has(q.id) && q.id !== id);
          selected.queued.push({ id, selection: this.selection(row, req), handoff: req.handoff === true, ...(req.workflow ? { workflow: req.workflow } : {}) });
          return { status: "queued" as const, id };
        }, context);
        if (admitted.status === "idle") break;
        if (admitted.status === "finishing") {
          await conversation.waitForIdle(context);
          continue;
        }
        session.lastBusy = Date.now();
        return { submission_id: admitted.id };
      }
    }
    // T3 restarts an active turn for a provider-changing steer. Native task
    // cancellation records partial output and tool results before the handoff.
    const restart = req.mode !== "queue" && req.handoff === true && this.needsHandoff(row, this.selection(row, req))
      ? await this.stopRun(session, conversation) : false;
    await this.applySelection(session, row, this.selection(row, req), req.handoff === true, undefined, req.workflow);
    const fresh = await this.takeClear(row);
    if (fresh) await conversation.reset(undefined, context);
    else if (req.compact && !compacted) await this.compacted(session, conversation);
    void this.refreshMcp(session).catch(() => undefined);
    const submission = await this.admit(conversation, draft, restart);
    if (req.mode === "interrupt" && !restart) await this.interruptTools(session, row);
    if (req.mode !== "queue" && !restart) await this.declinePending(session, row, conversation, req.message, req.sent_by);
    session.lastBusy = Date.now();
    return { submission_id: submission };
  }

  /**
   * Record what a person did to one of the thread's machines from outside it (§14.3, §14.5), as two entries. The
   * `anastro.activity` entry, `data` with `text` and `at` (ms), is what the log shows: a write of data alone changes nothing the
   * model sees, so Pi places it at once, even mid-run, at the moment of the change. `anastro.activity-told` carries
   * `text` as a user message, so the agent reads it at its next turn: placed at once when idle, else at the next turn
   * boundary, as a steer is; the log doesn't show it. Nothing runs because of either.
   *
   * `at` is the change's place in the session's one ordered space, where apid links its snapshot: the activity entry,
   * or, the rare time it waits (behind a queued reset), its submission, whose ID was minted at the change. Retries
   * with the same `request_id` are admitted once.
   */
  async activity(thread: string, req: Activity): Promise<{ submission_id: number; conversation_id: number; at: number }> {
    const { session, row } = await this.sessionOf(thread);
    this.notArchived(row);
    await this.requireAccess(row.thread_id);
    const conversation = await this.conversation(session, row);
    const shown = await conversation.submit(
      {
        type: "write",
        entry: { kind: ACTIVITY, data: { ...req.data, text: req.text, at: this.now() } as unknown as JsonValue },
        requestId: `${ACTIVITY_REQUEST}${req.request_id}`,
      },
      context,
    );
    const placed = await shown.status(context);
    await conversation.submit(
      {
        type: "write",
        entry: {
          kind: ACTIVITY_TOLD,
          data: { request_id: req.request_id },
          model: [{ role: "user", content: `<activity>${req.text}</activity>`, timestamp: this.now() }],
        },
        requestId: `${ACTIVITY_TOLD_REQUEST}${req.request_id}`,
      },
      context,
    );
    return {
      submission_id: shown.id,
      conversation_id: row.conversation_id,
      at: placed.status === "done" ? (placed.entry as number) : shown.id,
    };
  }

  private async declinePending(session: OpenSession, row: Row, conversation: Conversation, reason: string, by = "a person") {
    const conversationId = row.conversation_id as ConversationId;
    const approvals = (await session.harness.snapshot(ApprovalsDoc, conversationId, context)) as ApprovalsState | undefined;
    for (const a of pending(approvals)) {
      try {
        await decide(conversation, a.id, "denied", by, this.now(), context, reason);
      } catch (error) {
        // Decided meanwhile.
        if (!(error instanceof UnknownApproval)) throw error;
      }
    }
  }

  /**
   * Compact the thread's context (§14.6): Pi summarizes the older entries while the thread goes on, and places the
   * summary at once when idle, else at the next turn boundary.
   */
  async compact(thread: string, req: { instructions?: string }): Promise<ThreadState> {
    const { session, row } = await this.sessionOf(thread);
    this.notArchived(row);
    await this.requireAccess(row.thread_id);
    await (await this.conversation(session, row)).compact(req.instructions, context);
    session.lastBusy = Date.now();
    return this.refresh(session, thread);
  }

  /** Compact now and wait until the summary is in place (or there was nothing to summarize, or it failed). */
  private async compacted(session: OpenSession, conversation: Conversation) {
    const task = await conversation.compact(undefined, context);
    const { outcome } = (await session.harness.waitForTask(task, context)).state;
    if (outcome.status !== "completed" || outcome.result.submissionId === undefined) return;
    await (await session.harness.submission(outcome.result.submissionId, context))?.wait(context);
  }

  /**
   * `/clear` (§14.13): the thread's next message starts a new context, as Pi's reset does; the earlier entries stay in
   * the log, out of the model's sight. Only while the thread is idle, so nothing running is cut off. Until a message
   * takes it, `undoClear` withdraws it.
   */
  async clear(thread: string): Promise<ThreadState> {
    const { session, row } = await this.sessionOf(thread);
    this.notArchived(row);
    await this.requireAccess(row.thread_id);
    const conversation = await this.conversation(session, row);
    const live = (await session.harness.snapshot(LiveDoc, row.conversation_id as ConversationId, context)) as LiveState | undefined;
    if (live?.run !== undefined) throw new HostError(409, "the thread is working: stop it, or wait for it to finish");
    const newest = await conversation.entries({}, 1, undefined, context);
    if (newest.items.length === 0) throw new HostError(409, "the thread has nothing to clear yet");
    row.clear_pending = true;
    await this.opts.sql`update pi.threads set clear_pending = true, updated_at = now() where thread_id = ${thread}`;
    return this.refresh(session, thread);
  }

  /** Withdraw a pending `/clear`: the next message goes on in the context the thread has. Once one took it, a conflict. */
  async undoClear(thread: string): Promise<ThreadState> {
    const { session, row } = await this.sessionOf(thread);
    if (!(await this.takeClear(row))) throw new HostError(409, "no clear is pending: a message has started the new context");
    return this.refresh(session, thread);
  }

  /** Take the thread's pending clear, once: whether there was one. */
  private async takeClear(row: Row): Promise<boolean> {
    const taken = await this.opts.sql`
      update pi.threads set clear_pending = false, updated_at = now()
      where thread_id = ${row.thread_id} and clear_pending returning thread_id`;
    row.clear_pending = false;
    return taken.length > 0;
  }

  /** Switch between supervised and full access: the thread's next tool call goes by it. Calls waiting on an approval still wait. */
  async setAccess(thread: string, access: Access): Promise<ThreadState> {
    const { session, row } = await this.sessionOf(thread);
    this.notArchived(row);
    await this.requireAccess(row.thread_id);
    row.access = access;
    const conversation = await this.conversation(session, row);
    await conversation.commit(async (tx) => {
      const selected = await tx.doc(SelectionsDoc, conversation.id);
      if (selected.workflow) selected.workflow.access = access;
    }, context);
    await this.opts.sql`update pi.threads set access = ${access}, updated_at = now() where thread_id = ${thread}`;
    return this.refresh(session, thread);
  }

  /** Withdraw a queued message; one that has started is a conflict. */
  async withdraw(thread: string, id: number): Promise<ThreadState> {
    const { session, row } = await this.sessionOf(thread);
    await this.unqueue(session, row, id);
    return this.refresh(session, thread);
  }

  /**
   * Edit a queued message before it starts: its text, which of its attachments it keeps (indexes into its
   * `attachments`) and new ones, and its place in the queue (0 is next). One that has started is a conflict.
   */
  async editQueued(thread: string, id: number, req: EditQueued): Promise<ThreadState> {
    const { session, row } = await this.sessionOf(thread);
    this.notArchived(row);
    await this.requireAccess(row.thread_id);
    const conversationId = row.conversation_id as ConversationId;
    const inbox = (await session.harness.snapshot(InboxDoc, conversationId, context)) as InboxState | undefined;
    const names = (await this.queuedOf(row, inbox)).find((q) => q.id === id)?.attachments ?? [];
    if (req.keep_attachments?.some((i) => i < 0 || i >= names.length)) throw new HostError(400, "keep_attachments names an attachment it hasn't");
    const count = (req.keep_attachments?.length ?? names.length) + (req.attachments?.length ?? 0);
    if (count > MAX_ATTACHMENTS) throw new HostError(400, `at most ${MAX_ATTACHMENTS} attachments a message`);
    const conversation = await this.conversation(session, row);
    const changed = req.message !== undefined || req.keep_attachments !== undefined || (req.attachments?.length ?? 0) > 0;
    const result = await conversation.commit(async (tx) => {
      const items = (await tx.doc(InboxDoc, conversationId)).items;
      const at = items.findIndex((i) => i.id === id);
      const item = items[at];
      if (item === undefined) return "gone" as const;
      if (item.mode !== "followUp") return "not_queued" as const;
      let shown: AttachmentName[] | undefined;
      if (changed) {
        const next = edited(item.content as UserInput, names, {
          ...(req.message !== undefined ? { message: req.message } : {}),
          ...(req.keep_attachments !== undefined ? { keep: req.keep_attachments } : {}),
          ...(req.attachments ? { add: req.attachments } : {}),
        });
        item.content = next.content as typeof item.content;
        shown = next.names;
      }
      if (req.position !== undefined) {
        items.splice(at, 1);
        const others = items.flatMap((i, index) => (i.mode === "followUp" ? [index] : []));
        const before = others[req.position];
        items.splice(before ?? (others.length > 0 ? others.at(-1)! + 1 : items.length), 0, item);
      }
      return shown;
    }, context);
    if (result === "gone") {
      const known = await this.opts.sql`
        select 1 from pi.submissions where session_id = ${row.session_id} and conversation_id = ${row.conversation_id} and id = ${id}`;
      if (known.length === 0) throw new HostError(404, `thread ${thread} has no message ${id}`);
      throw new HostError(409, `message ${id} isn't queued any more: it has started`);
    }
    if (result === "not_queued") throw new HostError(409, `${id} isn't a queued message`);
    if (result !== undefined) {
      await this.opts.sql`
        update pi.queued q set attachments = ${JSON.stringify(result)}::text::jsonb
        from pi.submissions s
        where q.thread_id = ${thread} and s.session_id = ${row.session_id} and s.id = ${id}
          and q.request_id = s.request_id::jsonb #>> '{}'`;
    }
    session.lastBusy = Date.now();
    return this.refresh(session, thread);
  }

  /** Send a queued message now, as a steer (`next_round`), instead of after the current work. */
  async steerQueued(thread: string, id: number): Promise<{ submission_id: number }> {
    const { session, row } = await this.sessionOf(thread);
    this.notArchived(row);
    await this.requireAccess(row.thread_id);
    const inbox = (await session.harness.snapshot(InboxDoc, row.conversation_id as ConversationId, context)) as InboxState | undefined;
    // Items only leave the inbox from here on: one not there now is refused below, as it isn't queued.
    const item = inbox?.items.find((i) => i.id === id);
    const selections = (await session.harness.snapshot(SelectionsDoc, row.conversation_id as ConversationId, context)) as SelectionsState | undefined;
    const selected = selections?.queued.find((q) => q.id === id);
    if (selected?.workflow) throw new HostError(409, "a workflow turn must wait for the current turn to finish");
    if (item?.mode === "write") throw new HostError(409, `${id} isn't a message`);
    await this.unqueue(session, row, id);
    if (item === undefined) throw new HostError(409, `message ${id} isn't queued any more`);
    const conversation = await this.conversation(session, row);
    const restart = selected?.handoff && this.needsHandoff(row, selected.selection) ? await this.stopRun(session, conversation) : false;
    if (selected) await this.applySelection(session, row, selected.selection, selected.handoff);
    const submission = await this.admit(conversation,
      { type: "input", content: item.content as UserInput, whenBusy: "steer", requestId: `${STEER}${id}` }, restart);
    session.lastBusy = Date.now();
    await this.refresh(session, thread);
    return { submission_id: submission };
  }

  private async unqueue(session: OpenSession, row: Row, id: number) {
    const r = await session.harness.abortSubmission(id as SubmissionId, context, row.conversation_id as ConversationId);
    if (r === "not_found") throw new HostError(404, `thread ${row.thread_id} has no message ${id}`);
    if (r !== "aborted") throw new HostError(409, `message ${id} isn't queued any more: it has started`);
  }

  private async interruptTools(session: OpenSession, row: Row) {
    const live = (await session.harness.snapshot(LiveDoc, row.conversation_id as ConversationId, context)) as LiveState | undefined;
    for (const tool of live?.tools ?? []) {
      if (tool.taskId !== undefined && tool.status !== "done") await session.harness.abortTask(tool.taskId, context);
    }
  }

  /** Continue a run that ended without an answer (`/retry`), first taking what apid configures it with now. */
  async retry(thread: string, settings: Settings & { request_id?: string; expected_entry?: number; expected_conversation?: number } = {}): Promise<{ submission_id: number }> {
    const { session, row } = await this.sessionOf(thread);
    this.notArchived(row);
    await this.requireAccess(row.thread_id);
    const conversation = await this.conversation(session, row);
    const live = (await session.harness.snapshot(LiveDoc, conversation.id, context)) as LiveState | undefined;
    if (live?.run) throw new HostError(409, "the thread is busy");
    if (settings.expected_entry !== undefined) {
      const latest = (await conversation.entries({}, 1, undefined, context)).items[0]?.id;
      const live = (await session.harness.snapshot(LiveDoc, conversation.id, context)) as LiveState | undefined;
      if (row.conversation_id !== settings.expected_conversation || latest !== settings.expected_entry || !live?.runFailure || live.run !== undefined || row.clear_pending)
        throw new HostError(409, "the failed conversation has changed");
    }
    if (!(await this.applyQueuedSelection(session, row))) await this.configure(session, row, settings);
    try {
      const submission = await conversation.submit({ type: "continue", requestId: settings.request_id }, context);
      return { submission_id: submission.id };
    } catch (error) {
      if ((error as Error).name === "ConversationBusy") throw new HostError(409, "the thread is busy");
      throw error;
    }
  }

  /** Stop the thread's current work and withdraw what was queued. */
  async abort(thread: string): Promise<ThreadState> {
    const { session, row } = await this.sessionOf(thread);
    await (await this.conversation(session, row)).abort(context);
    return this.refresh(session, thread);
  }

  async archive(thread: string): Promise<ThreadState> {
    const { session, row } = await this.sessionOf(thread);
    await (await this.conversation(session, row)).abort(context);
    row.status = "archived";
    await this.opts.sql`update pi.threads set status = 'archived', updated_at = now() where thread_id = ${thread}`;
    return this.refresh(session, thread);
  }

  /** Take a thread out of the archive: idle, for its next message. */
  async unarchive(thread: string): Promise<ThreadState> {
    const { session, row } = await this.sessionOf(thread);
    if (row.status === "archived") {
      row.status = "idle";
      this.statusWrites.delete(thread);
      await this.opts.sql`update pi.threads set status = 'idle', updated_at = now() where thread_id = ${thread}`;
    }
    return this.refresh(session, thread);
  }

  /**
   * Delete a thread: stop its work and forget it. Its conversations stay in the session while another thread there
   * (a fork, or the thread it was forked from) may reach their entries; the session goes with its last thread.
   * Deleting a thread that isn't here is a no-op.
   */
  async delete(thread: string): Promise<void> {
    const [known] = await this.opts.sql`select 1 from pi.threads where thread_id = ${thread}`;
    if (known === undefined) return;
    const { session, row } = await this.sessionOf(thread);
    const conversation = await session.harness.conversation(row.conversation_id as ConversationId, context);
    await conversation?.abort(context);
    const sql = this.opts.sql;
    const left = await sql.begin(async (tx) => {
      await tx`delete from pi.threads where thread_id = ${thread}`;
      return tx<{ n: number }[]>`select count(*)::int as n from pi.threads where session_id = ${row.session_id}`;
    });
    session.threads.delete(thread);
    for (const [id, t] of session.byConversation) {
      if (t !== thread) continue;
      session.byConversation.delete(id);
      session.observed.get(id)?.();
      session.observed.delete(id);
    }
    this.statusWrites.delete(thread);
    this.queues.delete(thread);
    this.lastEntry.delete(thread);
    if (left[0]!.n === 0) {
      await this.closeSession(row.session_id, true);
      await sql`delete from pi.sessions where id = ${row.session_id}`;
    } else {
      await pruneRetention(sql, session.id, session.fence.holder, session.fence.epoch, this.opts.rolledBackRetentionMs ?? 30 * 86400_000);
    }
  }

  async decide(
    thread: string,
    approval: string,
    req: { decision: "approved" | "denied"; decided_by: string },
  ): Promise<Approval> {
    const { session, row } = await this.sessionOf(thread);
    const conversation = await this.conversation(session, row);
    try {
      const decided = await decide(conversation, approval, req.decision, req.decided_by, this.now(), context);
      await this.refresh(session, thread);
      return decided;
    } catch (error) {
      if (error instanceof UnknownApproval) throw new HostError(409, error.message);
      throw error;
    }
  }

  /** Answer a pending question, an answer per question, or dismiss it; the call hands them to the model. */
  async answer(
    thread: string,
    question: string,
    req: { answers?: string[][]; dismiss?: boolean; answered_by: string },
  ): Promise<Question> {
    if (!req.dismiss && req.answers === undefined) throw new HostError(400, "answers, or dismiss");
    const { session, row } = await this.sessionOf(thread);
    const conversation = await this.conversation(session, row);
    try {
      const given = req.dismiss ? "dismissed" : req.answers!;
      const answered = await answer(conversation, question, given, req.answered_by, this.now(), context);
      await this.refresh(session, thread);
      return answered;
    } catch (error) {
      if (error instanceof QuestionConflict) throw new HostError(409, error.message);
      if (error instanceof BadAnswer) throw new HostError(400, error.message);
      throw error;
    }
  }

  /**
   * Roll the thread's log back to `to_entry` (§14.7): stop its work, fork its branch (or the side branch
   * `conversation_id` names, to roll forward) at the entry, and make the fork current. The abandoned entries stay
   * a side branch.
   */
  async rollback(thread: string, req: { to_entry: number; conversation_id?: number }): Promise<ThreadState & { previous_conversation_id: number }> {
    const { session, row } = await this.sessionOf(thread);
    this.notArchived(row);
    await this.requireAccess(row.thread_id);
    const current = await this.conversation(session, row);
    const sourceId = req.conversation_id ?? row.conversation_id;
    if (sourceId !== row.conversation_id) {
      const known = await this.opts.sql`
        select 1 from pi.branches where thread_id = ${thread} and conversation_id = ${sourceId}`;
      if (known.length === 0) throw new HostError(404, `conversation ${sourceId} isn't a branch of thread ${thread}`);
    }
    const source = await session.harness.conversation(sourceId as ConversationId, context);
    if (source === undefined) throw new HostError(404, `no conversation ${sourceId}`);
    const visible = await source.entries({ minEntryId: req.to_entry as EntryId, maxEntryId: req.to_entry as EntryId }, 1, undefined, context);
    if (visible.items.length === 0) throw new HostError(400, `entry ${req.to_entry} isn't in that branch`);
    await current.abort(context);
    // The model and effort are the thread's, whichever branch it is on.
    const fork = await source.fork(req.to_entry as EntryId, { ownership: { kind: "ownerless" }, agent: this.agentOf(row) }, context);
    const previous = row.conversation_id;
    await this.opts.sql.begin(async (tx) => {
      await tx`update pi.threads set conversation_id = ${fork.id}, updated_at = now() where thread_id = ${thread}`;
      await tx`
        insert into pi.branches (thread_id, conversation_id, left_at_entry)
        values (${thread}, ${previous}, ${req.to_entry}) on conflict (thread_id, conversation_id) do update set created_at = now(), left_at_entry = excluded.left_at_entry`;
      await tx`delete from pi.branches where thread_id = ${thread} and conversation_id = ${fork.id}`;
    });
    session.byConversation.delete(previous);
    row.conversation_id = fork.id;
    session.byConversation.set(fork.id, thread);
    this.lastEntry.delete(thread);
    this.observe(session, fork.id);
    return { ...(await this.refresh(session, thread)), previous_conversation_id: previous };
  }

  /**
   * A new thread from this one's log up to `at_entry` (§14.7), in the same session; without one, up to its latest
   * stable point (§14.14), so a side chat can start while the thread works.
   */
  async fork(thread: string, req: { at_entry?: number; thread_id: string; model?: string }): Promise<ThreadState & { at_entry: number }> {
    const { session, row } = await this.sessionOf(thread);
    // Asked again: where the fork was made is its conversation's parent point.
    const [existing] = await this.opts.sql<{ record: string }[]>`
      select c.record from pi.threads p join pi.conversations c on c.session_id = p.session_id and c.id = p.conversation_id
      where p.thread_id = ${req.thread_id}`;
    if (existing !== undefined) {
      const parent = (JSON.parse(existing.record) as { parent?: { at?: number } }).parent;
      return { ...(await this.state(req.thread_id)), at_entry: parent?.at ?? req.at_entry ?? 0 };
    }
    const source = await this.conversation(session, row);
    const at = req.at_entry ?? (await stablePoint(source));
    if (at === undefined) throw new HostError(409, `thread ${thread} has nothing to fork yet`);
    const visible = await source.entries({ minEntryId: at as EntryId, maxEntryId: at as EntryId }, 1, undefined, context);
    if (visible.items.length === 0) throw new HostError(400, `entry ${at} isn't in thread ${thread}`);
    const model = req.model ?? row.model ?? this.opts.defaultModel;
    const child: Row = { ...row, thread_id: req.thread_id, model, status: "idle", conversation_id: 0, clear_pending: false };
    if (model !== (row.model ?? this.opts.defaultModel)) Object.assign(child, { context_window: null, dialect: null, account: null });
    session.models.setProvider(this.providerFor(child));
    const fork = await source.fork(at as EntryId, { ownership: { kind: "ownerless" }, agent: this.agentOf(child) }, context);
    child.conversation_id = fork.id;
    await this.opts.sql`
      insert into pi.threads (thread_id, session_id, conversation_id, project_id, access, model, effort, fast, context_window,
                              dialect, account, plan_mode)
      values (${child.thread_id}, ${row.session_id}, ${fork.id}, ${child.project_id}, ${child.access}, ${model},
              ${child.effort}, ${child.fast}, ${child.context_window}, ${child.dialect}, ${child.account}, ${child.plan_mode})`;
    session.add(child);
    this.register(session, child);
    return { ...(await this.state(req.thread_id)), at_entry: at };
  }

  /** The thread's state, from the open session when this sidecar holds it, else from Postgres. */
  async state(thread: string): Promise<ThreadState> {
    const row = await this.row(thread);
    const opening = this.sessions.get(row.session_id);
    if (opening !== undefined) {
      const session = await opening;
      if (!session.threads.has(thread)) {
        session.add(row);
        this.register(session, row);
      }
      return this.refresh(session, thread);
    }
    const storage = await PostgresStorage.open(this.opts.sql, row.session_id);
    const live = await readDoc<LiveState>(storage, "pi.live", row.conversation_id);
    const approvals = await readDoc<ApprovalsState>(storage, "anastro.approvals", row.conversation_id);
    const questions = await readDoc<QuestionsState>(storage, "anastro.questions", row.conversation_id);
    const inbox = await readDoc<InboxState>(storage, "pi.inbox", row.conversation_id);
    const todos = await readDoc<TodosState>(storage, "anastro.plan", row.conversation_id);
    await storage.close(context);
    return this.stateOf(row, live, approvals, questions, inbox, todos);
  }

  /**
   * A page of the thread's log read from Postgres: newest first before `before`, or oldest first after `after`.
   * `conversation_id` picks a side branch.
   */
  async entries(
    thread: string,
    req: { before?: number; after?: number; limit: number; conversation_id?: number },
  ): Promise<{ entries: { conversation_id: number; entry: LogEntry }[]; next_before?: number; next_after?: number }> {
    const row = await this.row(thread);
    const conversationId = req.conversation_id ?? row.conversation_id;
    if (conversationId !== row.conversation_id) {
      const known = await this.opts.sql`
        select 1 from pi.branches where thread_id = ${thread} and conversation_id = ${conversationId}`;
      if (known.length === 0) throw new HostError(404, `conversation ${conversationId} isn't a branch of thread ${thread}`);
    }
    const storage = await PostgresStorage.open(this.opts.sql, row.session_id);
    try {
      const ascending = req.after !== undefined;
      const page = await storage.scanEntries(
        {
          conversationId: conversationId as ConversationId,
          order: ascending ? "ascending" : "descending",
          ...(req.before !== undefined ? { maxEntryId: (req.before - 1) as EntryId } : {}),
          ...(req.after !== undefined ? { minEntryId: (req.after + 1) as EntryId } : {}),
        },
        req.limit,
        undefined,
        context,
      );
      const steers = await this.steersIn(row, conversationId, page.items);
      const entries = page.items.map((entry) => {
        const steer = steers.get(entry.id as number);
        return { conversation_id: conversationId, entry: steer ? { ...entry, steer } : entry };
      });
      const last = page.items.at(-1);
      if (page.next === undefined || last === undefined) return { entries };
      return ascending ? { entries, next_after: last.id } : { entries, next_before: last.id };
    } finally {
      await storage.close(context);
    }
  }

  /**
   * Your messages among `entries` that steered the running work (§14.6), by entry: `steer`, or `promoted` for a
   * queued one sent as a steer. Their submissions' request IDs say so.
   */
  private async steersIn(row: Row, conversationId: number, entries: readonly EntryRecord[]): Promise<Map<number, "steer" | "promoted">> {
    const ids = entries.flatMap((e) => (e.kind === "pi.user" ? [e.id as number] : []));
    if (ids.length === 0) return new Map();
    const placed = await this.opts.sql<{ entry: number; request: string }[]>`
      select (record::jsonb ->> 'entry')::bigint as entry, request_id::jsonb #>> '{}' as request
      from pi.submissions
      where session_id = ${row.session_id} and conversation_id = ${conversationId}
        and request_id::jsonb #>> '{}' like ${`${STEER}%`} and (record::jsonb ->> 'entry')::bigint in ${this.opts.sql(ids)}`;
    return new Map(placed.map((p) => [Number(p.entry), /^\d+$/.test(p.request.slice(STEER.length)) ? "promoted" : "steer"]));
  }

  // Events

  /** Subscribe to a thread's events: new entries, live progress, status. Opens its session when nobody holds it. */
  async subscribe(thread: string, listener: (event: HostEvent) => void): Promise<() => void> {
    let set = this.listeners.get(thread);
    if (set === undefined) {
      set = new Set();
      this.listeners.set(thread, set);
    }
    set.add(listener);
    const unsubscribe = () => {
      set.delete(listener);
      if (set.size === 0) this.listeners.delete(thread);
    };
    try {
      const { session } = await this.sessionOf(thread);
      listener({ type: "status", data: await this.refresh(session, thread) });
    } catch (error) {
      if (!(error instanceof HeldElsewhere)) {
        unsubscribe();
        throw error;
      }
      // Another sidecar drives it: follow what it stores.
      return this.follow(thread, listener, unsubscribe);
    }
    return unsubscribe;
  }

  private async follow(thread: string, listener: (event: HostEvent) => void, unsubscribe: () => void) {
    let status = await this.state(thread);
    listener({ type: "status", data: status });
    let after: number = (await this.entries(thread, { limit: 1 })).entries[0]?.entry.id ?? 0;
    let stopped = false;
    const poll = async () => {
      while (!stopped) {
        await new Promise((r) => setTimeout(r, 1_000));
        if (stopped) return;
        try {
          const page = await this.entries(thread, { after, limit: 100 });
          for (const e of page.entries) {
            after = Math.max(after, e.entry.id);
            listener({ type: "entry", data: e });
          }
          const next = await this.state(thread);
          if (JSON.stringify(next.queued) !== JSON.stringify(status.queued)) {
            listener({ type: "queue", data: { conversation_id: next.conversation_id, queued: next.queued } });
          }
          if (JSON.stringify(next) !== JSON.stringify(status)) listener({ type: "status", data: (status = next) });
        } catch {
          // Try again on the next tick.
        }
      }
    };
    void poll();
    return () => {
      stopped = true;
      unsubscribe();
    };
  }

  private emit(thread: string, event: HostEvent) {
    for (const listener of this.listeners.get(thread) ?? []) {
      try {
        listener(event);
      } catch {
        // A listener's failure is its own.
      }
    }
  }
}

/** An entry as the log shows it: Pi's record, and for one of your messages that steered the running work, how (§14.6). */
export type LogEntry = EntryRecord & { steer?: "steer" | "promoted" };

export type HostEvent =
  | { type: "entry"; data: { conversation_id: number; entry: LogEntry } }
  | { type: "live"; data: { conversation_id: number; live: LiveState } }
  | { type: "queue"; data: { conversation_id: number; queued: QueuedMessage[] } }
  | { type: "status"; data: ThreadState };

/** The attachments a message's content names: its text files (§14.6); images keep no name. */
function namesIn(input: UserInput): QueuedMessage["attachments"] {
  if (typeof input === "string") return [];
  return input.slice(1).map((part) =>
    part.type === "image"
      ? { name: "", media_type: part.mimeType }
      : { name: part.text.slice(0, Math.max(0, part.text.indexOf("\n"))), media_type: "text/plain" },
  );
}

/**
 * The newest entry the conversation's context can stop at: every tool call before it has its result, so a fork there
 * is a conversation the model can go on with. Looked for among the newest entries; none when there are no entries.
 */
export async function stablePoint(conversation: Conversation): Promise<number | undefined> {
  const page = await conversation.entries({}, 200, undefined, context);
  const open = new Set<string>();
  let stable: number | undefined;
  for (const entry of [...page.items].reverse()) {
    for (const m of entry.model ?? []) {
      if (m.role === "assistant" && Array.isArray(m.content)) {
        for (const part of m.content) if (part.type === "toolCall") open.add(part.id);
      } else if (m.role === "toolResult") open.delete(m.toolCallId);
    }
    if (open.size === 0) stable = entry.id;
  }
  return stable ?? page.items.at(-1)?.id;
}

async function readDoc<T>(storage: PostgresStorage, kind: string, conversationId: number): Promise<T | undefined> {
  const record = await storage.findDocument(
    { kind, scope: { kind: "conversation", conversationId: conversationId as ConversationId } },
    "current",
    context as Context,
  );
  if (record === undefined) return undefined;
  return (await storage.document(record.id, "current", context))?.value as T | undefined;
}

async function allowRules(sql: Sql, project: string): Promise<AllowRule[]> {
  return [...(await sql<AllowRule[]>`select tool, pattern, kind from threads.allow_rules where project_id = ${project}`)];
}

