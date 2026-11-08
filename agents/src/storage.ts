// Pi Durable storage in Postgres (schema `pi`, §6.6).
//
// A port of Pi Durable's SQLite storage (MIT, @earendil-works/pi-durable
// src/storage/sqlite/storage.ts) with every row keyed by session, so one
// table set holds every thread family's Session. Writes are fenced by the
// session's lease (§14.9): each commit re-reads the lease in its own
// transaction and fails unless this storage still holds it, so a sidecar that
// lost a thread can't write to it.
import { apply, type Op } from "@earendil-works/chord/delta";
import type { Context, JsonValue } from "@earendil-works/chord";
import {
  StorageRequestError,
  type CommitResult,
  type ConversationId,
  type ConversationQuery,
  type ConversationRecord,
  type Cursor,
  type DocumentAddress,
  type DocumentContent,
  type DocumentCreate,
  type DocumentId,
  type DocumentPoint,
  type DocumentQuery,
  type DocumentRecord,
  type EntryId,
  type EntryQuery,
  type EntryRecord,
  type Id,
  type Page,
  type ScanOrder,
  type Seq,
  type Storage,
  type StorageWrite,
  type StoredDocument,
  type SubmissionId,
  type SubmissionQuery,
  type SubmissionRecord,
  type TaskId,
  type TaskQuery,
  type TaskRecord,
} from "@earendil-works/pi-durable";
import type { Executor, Sql } from "./db";

type StoredTask = TaskRecord<JsonValue, JsonValue, JsonValue>;
type Table = "conversation" | "entry" | "task" | "submission" | "document";
type Row = Record<string, unknown>;

/** The lease a writing storage must hold; `undefined` opens read-only. */
export type Fence = { readonly holder: string; readonly epoch: number };

export class LeaseLost extends Error {
  constructor(session: string) {
    super(`lost the lease on session ${session}`);
  }
}

const parseJson = <T>(value: unknown): T => JSON.parse(value as string) as T;
const encodeJson = (value: unknown): string => JSON.stringify(value);
// Indexed strings are stored JSON-encoded, as in the SQLite storage, so lone surrogates stay lossless.
const encodeIndexed = (value: string): string => JSON.stringify(value);
const asId = <I extends Id<string>>(value: number): I => value as I;
const asSeq = (value: number): Seq => value as Seq;

function scanStart(
  requested: ScanOrder | undefined,
  cursor: Cursor | undefined,
  fallback: ScanOrder,
): { order: ScanOrder; after: number | undefined } {
  if (requested !== undefined && requested !== "ascending" && requested !== "descending") {
    throw new StorageRequestError(`Invalid scan order: ${String(requested)}`);
  }
  if (cursor === undefined) return { order: requested ?? fallback, after: undefined };
  const { after, order: stored } = cursor as { after: unknown; order?: unknown };
  if (typeof after !== "number" || !Number.isSafeInteger(after)) throw new StorageRequestError("Invalid storage cursor");
  if (stored !== undefined && stored !== "ascending" && stored !== "descending") {
    throw new StorageRequestError("Invalid storage cursor");
  }
  const order = (stored as ScanOrder | undefined) ?? fallback;
  if (requested !== undefined && requested !== order) {
    throw new StorageRequestError(`The cursor continues a ${order} scan; the query asks for ${requested}`);
  }
  return { order, after };
}

function cursorId(cursor: Cursor | undefined): number | undefined {
  const after = (cursor as { after?: unknown } | undefined)?.after;
  if (after === undefined) return undefined;
  if (typeof after !== "number" || !Number.isSafeInteger(after)) throw new StorageRequestError("Invalid storage cursor");
  return after;
}

function page<T extends { readonly id: Id<string> }>(values: T[], limit: number, order: ScanOrder = "ascending"): Page<T, Cursor> {
  const items = values.slice(0, limit);
  if (values.length <= limit) return { items };
  return { items, next: { after: items.at(-1)!.id, order } as Cursor };
}

function scanSql(start: { order: ScanOrder; after: number | undefined }) {
  return start.order === "ascending"
    ? { clause: "id > ?", param: start.after ?? -1, direction: "ASC" }
    : { clause: "id < ?", param: start.after ?? Number.MAX_SAFE_INTEGER, direction: "DESC" };
}

type Scope = DocumentRecord["scope"];
function scopeColumns(scope: Scope): { scopeKind: Scope["kind"]; ownerId: number } {
  switch (scope.kind) {
    case "session":
      return { scopeKind: "session", ownerId: 0 };
    case "conversation":
      return { scopeKind: "conversation", ownerId: scope.conversationId };
    case "task":
      return { scopeKind: "task", ownerId: scope.taskId };
  }
}

function addressParts(address: DocumentAddress) {
  return {
    kind: encodeIndexed(address.kind),
    ...scopeColumns(address.scope),
    family: address.key === undefined ? 0 : 1,
    keyValue: encodeIndexed(address.key ?? ""),
  };
}

function addressKey(address: DocumentAddress): string {
  const p = addressParts(address);
  return JSON.stringify([p.kind, p.scopeKind, p.ownerId, p.family, p.keyValue]);
}

const isAliveAt = (record: DocumentRecord, at: DocumentPoint) =>
  at === "current"
    ? record.retiredAt === undefined
    : record.createdAt <= at && (record.retiredAt === undefined || at < record.retiredAt);

const isCurrentOnly = (record: DocumentCreate | DocumentRecord) =>
  record.scope.kind !== "conversation" || record.history === "latest";

function writeId(write: StorageWrite): number | undefined {
  switch (write.type) {
    case "conversation":
    case "entry":
    case "task":
    case "submission":
      return write.value.id;
    case "document.create":
    case "document.copy":
      return write.record.id;
    case "document.change":
    case "document.retire":
      return undefined;
  }
}

type DocumentAction = {
  create?: DocumentCreate;
  copy?: Extract<StorageWrite, { readonly type: "document.copy" }>["source"];
  content?: DocumentContent;
  retire: boolean;
};

/** `?` placeholders, in order, to `$1`, `$2`, ... */
function numbered(text: string): string {
  let n = 0;
  return text.replace(/\?/g, () => `$${++n}`);
}

class Calls {
  failed = false;
}

type Reader = {
  all(text: string, ...params: unknown[]): Promise<Row[]>;
  get(text: string, ...params: unknown[]): Promise<Row | undefined>;
};

/** One Pi Durable Session's storage, inside the shared `pi` tables. */
export class PostgresStorage implements Storage {
  private closed = false;
  private closing: Promise<void> | undefined;
  private inflight = 0;
  private drained: (() => void) | undefined;

  private constructor(
    private readonly sql: Sql,
    readonly session: string,
    private readonly fence: Fence | undefined,
    private nextId: number,
  ) {}

  /**
   * Open a session's storage, creating the session on first use. With `fence`, it writes while that lease holds;
   * without, every commit rejects (apid-side reads, and readers on other nodes).
   */
  static async open(sql: Sql, session: string, fence?: Fence): Promise<PostgresStorage> {
    await sql`insert into pi.sessions (id) values (${session}) on conflict do nothing`;
    const [meta] = await sql<{ next_id: number }[]>`select next_id from pi.sessions where id = ${session}`;
    return new PostgresStorage(sql, session, fence, Number(meta!.next_id));
  }

  private async all(ex: Executor, text: string, ...params: unknown[]): Promise<Row[]> {
    return (await ex.unsafe(numbered(text), params as never[], { prepare: true })) as unknown as Row[];
  }

  private async get(ex: Executor, text: string, ...params: unknown[]): Promise<Row | undefined> {
    return (await this.all(ex, text, ...params))[0];
  }

  private reader(ex: Executor): Reader {
    return {
      all: (text, ...params) => this.all(ex, text, ...params),
      get: (text, ...params) => this.get(ex, text, ...params),
    };
  }

  private watched(ex: Executor, calls: Calls): Reader {
    const wrap = async <T>(f: () => Promise<T>): Promise<T> => {
      try {
        return await f();
      } catch (error) {
        calls.failed = true;
        throw error;
      }
    };
    return {
      all: (text: string, ...params: unknown[]) => wrap(() => this.all(ex, text, ...params)),
      get: (text: string, ...params: unknown[]) => wrap(() => this.get(ex, text, ...params)),
    };
  }

  async commit(
    batches: readonly (readonly StorageWrite[])[],
    receive: (index: number, seq: Seq) => void,
    _context: Context,
  ): Promise<CommitResult> {
    return this.admit(async () => {
      if (this.fence === undefined) throw new Error(`session ${this.session} is open read-only`);
      const fence = this.fence;
      const seqs: Seq[] = [];
      let refused: { error: unknown } | undefined;
      let candidateNextId = this.nextId;
      await this.sql.begin(async (tx) => {
        const lease = await this.get(
          tx,
          "SELECT 1 AS held FROM pi.leases WHERE session_id = ? AND holder = ? AND epoch = ? AND expires_at > now() FOR SHARE",
          this.session,
          fence.holder,
          fence.epoch,
        );
        if (lease === undefined) throw new LeaseLost(this.session);
        const meta = await this.get(tx, "SELECT next_id, next_seq FROM pi.sessions WHERE id = ? FOR UPDATE", this.session);
        if (meta === undefined) throw new Error(`Pi session ${this.session} is missing`);
        let next = Number(meta.next_seq);
        const calls = new Calls();
        const checked = this.watched(tx, calls);
        for (const writes of batches) {
          let actions: Map<number, DocumentAction>;
          calls.failed = false;
          try {
            actions = this.prepareDocumentActions(writes);
            await this.checkGlobalIds(checked, writes);
            await this.checkDocumentActions(checked, actions);
            await this.resolveCopies(checked, actions);
          } catch (error) {
            if (calls.failed) throw error;
            refused = { error };
            break;
          }
          const seq = asSeq(next++);
          for (const write of writes) await this.applyTableWrite(tx, write, seq);
          await this.applyDocumentActions(tx, actions, seq);
          seqs.push(seq);
          for (const write of writes) {
            const id = writeId(write);
            if (id !== undefined) candidateNextId = Math.max(candidateNextId, id + 1);
          }
        }
        if (seqs.length > 0) {
          await this.all(
            tx,
            "UPDATE pi.sessions SET next_id = ?, next_seq = ? WHERE id = ?",
            Math.max(Number(meta.next_id), candidateNextId),
            next,
            this.session,
          );
        }
      });
      this.nextId = Math.max(this.nextId, candidateNextId);
      for (const [index, seq] of seqs.entries()) receive(index, seq);
      return refused === undefined ? { stored: seqs.length } : { stored: seqs.length, refused: refused.error };
    });
  }

  async mintId<I extends Id<string>>(): Promise<I> {
    this.assertOpen();
    if (!Number.isSafeInteger(this.nextId)) throw new Error("ID space is exhausted");
    return asId<I>(this.nextId++);
  }

  conversation(id: ConversationId, _context: Context): Promise<ConversationRecord | undefined> {
    return this.admit(() => this.readConversation(id));
  }

  scanConversations(
    query: ConversationQuery,
    limit: number,
    cursor: Cursor | undefined,
    _context: Context,
  ): Promise<Page<ConversationRecord, Cursor>> {
    return this.admit(async () => {
      const start = scanStart(query.order, cursor, "ascending");
      const scan = scanSql(start);
      const clauses = ["session_id = ?", scan.clause];
      const params: unknown[] = [this.session, scan.param];
      if (query.ownerConversationId !== undefined) {
        clauses.push("owner_conversation_id = ?");
        params.push(query.ownerConversationId);
      }
      if (query.ownerTaskId !== undefined) {
        clauses.push("owner_task_id = ?");
        params.push(query.ownerTaskId);
      }
      params.push(limit + 1);
      const rows = await this.all(
        this.sql,
        `SELECT record FROM pi.conversations WHERE ${clauses.join(" AND ")} ORDER BY id ${scan.direction} LIMIT ?`,
        ...params,
      );
      return page(rows.map((r) => parseJson<ConversationRecord>(r.record)), limit, start.order);
    });
  }

  entry(id: EntryId, context: Context): Promise<{ readonly entry: EntryRecord; readonly commitSeq: Seq } | undefined>;
  entry(
    conversationId: ConversationId,
    id: EntryId,
    context: Context,
  ): Promise<{ readonly entry: EntryRecord; readonly commitSeq: Seq } | undefined>;
  entry(a: number, b: unknown, c?: Context) {
    return this.admit(() => this.readEntry(a, b, c));
  }

  findLatestHeadMarker(
    conversationId: ConversationId,
    atOrBeforeEntryId: EntryId | undefined,
    _context: Context,
  ): Promise<(EntryRecord & { readonly head: EntryId }) | undefined> {
    return this.admit(async () => {
      let conversation = await this.readConversation(conversationId);
      if (conversation === undefined) throw new StorageRequestError(`Unknown conversation: ${conversationId}`);
      let upper: number | undefined = atOrBeforeEntryId;
      while (true) {
        const row =
          upper === undefined
            ? await this.get(
                this.sql,
                "SELECT record FROM pi.entries WHERE session_id = ? AND conversation_id = ? AND head IS NOT NULL ORDER BY id DESC LIMIT 1",
                this.session,
                conversation.id,
              )
            : await this.get(
                this.sql,
                "SELECT record FROM pi.entries WHERE session_id = ? AND conversation_id = ? AND head IS NOT NULL AND id <= ? ORDER BY id DESC LIMIT 1",
                this.session,
                conversation.id,
                upper,
              );
        if (row !== undefined) return parseJson<EntryRecord & { readonly head: EntryId }>(row.record);
        if (conversation.parent === undefined) return undefined;
        upper = upper === undefined ? conversation.parent.at : Math.min(upper, conversation.parent.at);
        conversation = (await this.readConversation(conversation.parent.conversationId))!;
      }
    });
  }

  scanEntries(query: EntryQuery, limit: number, cursor: Cursor | undefined, _context: Context): Promise<Page<EntryRecord, Cursor>> {
    return this.admit(() => this.readEntries(query, limit, cursor));
  }

  private async readEntry(a: number, b: unknown, context: Context | undefined) {
    const id = context === undefined ? a : typeof b === "number" ? b : undefined;
    if (id === undefined) throw new StorageRequestError("Storage.entry() requires an entry ID");
    let conversation: ConversationRecord | undefined;
    if (context !== undefined) {
      conversation = await this.readConversation(asId<ConversationId>(a));
      if (conversation === undefined) throw new StorageRequestError(`Unknown conversation: ${a}`);
    }
    const row = await this.get(this.sql, "SELECT record, commit_seq FROM pi.entries WHERE session_id = ? AND id = ?", this.session, id);
    if (row === undefined) return undefined;
    const entry = parseJson<EntryRecord>(row.record);
    if (conversation !== undefined) {
      let upper = Number.POSITIVE_INFINITY;
      while (conversation.id !== entry.conversationId) {
        if (conversation.parent === undefined) return undefined;
        upper = Math.min(upper, conversation.parent.at);
        conversation = (await this.readConversation(conversation.parent.conversationId))!;
      }
      if (entry.id > upper) return undefined;
    }
    return { entry, commitSeq: asSeq(Number(row.commit_seq)) };
  }

  private async readEntries(query: EntryQuery, limit: number, cursor: Cursor | undefined): Promise<Page<EntryRecord, Cursor>> {
    const { order, after } = scanStart(query.order, cursor, "descending");
    if (order === "ascending") return this.readEntriesAscending(query, limit, after);
    let conversation = await this.readConversation(query.conversationId);
    if (conversation === undefined) throw new StorageRequestError(`Unknown conversation: ${query.conversationId}`);
    let upper: number | undefined = query.maxEntryId;
    if (after !== undefined) upper = Math.min(upper ?? Number.MAX_SAFE_INTEGER, after - 1);
    const values: EntryRecord[] = [];
    while (true) {
      const clauses = ["session_id = ?", "conversation_id = ?"];
      const params: unknown[] = [this.session, conversation.id];
      if (query.minEntryId !== undefined) {
        clauses.push("id >= ?");
        params.push(query.minEntryId);
      }
      if (upper !== undefined) {
        clauses.push("id <= ?");
        params.push(upper);
      }
      params.push(limit + 1 - values.length);
      const rows = await this.all(
        this.sql,
        `SELECT record FROM pi.entries WHERE ${clauses.join(" AND ")} ORDER BY id DESC LIMIT ?`,
        ...params,
      );
      values.push(...rows.map((r) => parseJson<EntryRecord>(r.record)));
      if (values.length > limit || conversation.parent === undefined) break;
      upper = upper === undefined ? conversation.parent.at : Math.min(upper, conversation.parent.at);
      if (query.minEntryId !== undefined && upper < query.minEntryId) break;
      conversation = (await this.readConversation(conversation.parent.conversationId))!;
    }
    return page(values, limit, "descending");
  }

  /** Oldest first: the fork chain's segments from the root conversation forward, each up to its fork point. */
  private async readEntriesAscending(query: EntryQuery, limit: number, after: number | undefined): Promise<Page<EntryRecord, Cursor>> {
    const segments: { conversationId: number; upper: number | undefined }[] = [];
    let conversation = await this.readConversation(query.conversationId);
    if (conversation === undefined) throw new StorageRequestError(`Unknown conversation: ${query.conversationId}`);
    let upper: number | undefined = query.maxEntryId;
    while (true) {
      segments.push({ conversationId: conversation.id, upper });
      if (conversation.parent === undefined) break;
      upper = upper === undefined ? conversation.parent.at : Math.min(upper, conversation.parent.at);
      if (query.minEntryId !== undefined && upper < query.minEntryId) break;
      conversation = (await this.readConversation(conversation.parent.conversationId))!;
    }
    let lower: number | undefined = query.minEntryId;
    if (after !== undefined) lower = Math.max(lower ?? after + 1, after + 1);
    const values: EntryRecord[] = [];
    for (const segment of segments.reverse()) {
      const clauses = ["session_id = ?", "conversation_id = ?"];
      const params: unknown[] = [this.session, segment.conversationId];
      if (lower !== undefined) {
        clauses.push("id >= ?");
        params.push(lower);
      }
      if (segment.upper !== undefined) {
        clauses.push("id <= ?");
        params.push(segment.upper);
      }
      params.push(limit + 1 - values.length);
      const rows = await this.all(
        this.sql,
        `SELECT record FROM pi.entries WHERE ${clauses.join(" AND ")} ORDER BY id ASC LIMIT ?`,
        ...params,
      );
      values.push(...rows.map((r) => parseJson<EntryRecord>(r.record)));
      if (values.length > limit) break;
    }
    return page(values, limit, "ascending");
  }

  task(id: TaskId, _context: Context): Promise<StoredTask | undefined> {
    return this.admit(async () => {
      const row = await this.get(this.sql, "SELECT record FROM pi.tasks WHERE session_id = ? AND id = ?", this.session, id);
      return row === undefined ? undefined : parseJson<StoredTask>(row.record);
    });
  }

  scanTasks(query: TaskQuery, limit: number, cursor: Cursor | undefined, _context: Context): Promise<Page<StoredTask, Cursor>> {
    return this.admit(async () => {
      const start = scanStart(query.order, cursor, "ascending");
      const scan = scanSql(start);
      const clauses = ["session_id = ?", scan.clause];
      const params: unknown[] = [this.session, scan.param];
      if (query.conversationId !== undefined) {
        clauses.push("conversation_id = ?");
        params.push(query.conversationId);
      }
      if (query.kind !== undefined) {
        clauses.push("kind = ?");
        params.push(encodeIndexed(query.kind));
      }
      if (query.status !== undefined) {
        clauses.push("status = ?");
        params.push(query.status);
      }
      if (query.abortRequested !== undefined) {
        clauses.push("abort_requested = ?");
        params.push(query.abortRequested);
      }
      if (query.background !== undefined) {
        clauses.push("background = ?");
        params.push(query.background);
      }
      params.push(limit + 1);
      const rows = await this.all(
        this.sql,
        `SELECT record FROM pi.tasks WHERE ${clauses.join(" AND ")} ORDER BY id ${scan.direction} LIMIT ?`,
        ...params,
      );
      return page(rows.map((r) => parseJson<StoredTask>(r.record)), limit, start.order);
    });
  }

  submission(id: SubmissionId, _context: Context): Promise<SubmissionRecord | undefined> {
    return this.admit(async () => {
      const row = await this.get(this.sql, "SELECT record FROM pi.submissions WHERE session_id = ? AND id = ?", this.session, id);
      return row === undefined ? undefined : parseJson<SubmissionRecord>(row.record);
    });
  }

  scanSubmissions(
    query: SubmissionQuery,
    limit: number,
    cursor: Cursor | undefined,
    _context: Context,
  ): Promise<Page<SubmissionRecord, Cursor>> {
    return this.admit(async () => {
      const start = scanStart(query.order, cursor, "ascending");
      const scan = scanSql(start);
      const clauses = ["session_id = ?", scan.clause];
      const params: unknown[] = [this.session, scan.param];
      if (query.conversationId !== undefined) {
        clauses.push("conversation_id = ?");
        params.push(query.conversationId);
      }
      if (query.status !== undefined) {
        clauses.push("status = ?");
        params.push(query.status);
      }
      params.push(limit + 1);
      const rows = await this.all(
        this.sql,
        `SELECT record FROM pi.submissions WHERE ${clauses.join(" AND ")} ORDER BY id ${scan.direction} LIMIT ?`,
        ...params,
      );
      return page(rows.map((r) => parseJson<SubmissionRecord>(r.record)), limit, start.order);
    });
  }

  submissionByRequest(conversationId: ConversationId, requestId: string, _context: Context): Promise<SubmissionRecord | undefined> {
    return this.admit(async () => {
      const row = await this.get(
        this.sql,
        "SELECT record FROM pi.submissions WHERE session_id = ? AND conversation_id = ? AND request_id = ?",
        this.session,
        conversationId,
        encodeIndexed(requestId),
      );
      return row === undefined ? undefined : parseJson<SubmissionRecord>(row.record);
    });
  }

  findDocument(address: DocumentAddress, at: DocumentPoint, _context: Context): Promise<DocumentRecord | undefined> {
    return this.admit(async () => {
      const p = addressParts(address);
      const base =
        "SELECT record FROM pi.documents WHERE session_id = ? AND kind = ? AND scope_kind = ? AND owner_id = ? AND family = ? AND key_value = ?";
      const params: unknown[] = [this.session, p.kind, p.scopeKind, p.ownerId, p.family, p.keyValue];
      const text =
        at === "current"
          ? `${base} AND retired_at IS NULL ORDER BY created_at DESC LIMIT 1`
          : `${base} AND created_at <= ? AND (retired_at IS NULL OR retired_at > ?) ORDER BY created_at DESC LIMIT 1`;
      if (at !== "current") params.push(at, at);
      const row = await this.get(this.sql, text, ...params);
      return row === undefined ? undefined : parseJson<DocumentRecord>(row.record);
    });
  }

  document(id: DocumentId, at: DocumentPoint, _context: Context): Promise<StoredDocument | undefined> {
    // The record and revision queries must see one committed state: a commit between them can replace the base.
    return this.admit(
      () =>
        this.sql.begin("isolation level repeatable read read only", (tx) =>
          this.materializeDocument(this.reader(tx), id, at),
        ) as Promise<StoredDocument | undefined>,
    );
  }

  scanDocuments(query: DocumentQuery, limit: number, cursor: Cursor | undefined, _context: Context): Promise<Page<DocumentRecord, Cursor>> {
    return this.admit(async () => {
      const scope = scopeColumns(query.scope);
      const clauses = ["session_id = ?", "scope_kind = ?", "owner_id = ?", "id > ?"];
      const params: unknown[] = [this.session, scope.scopeKind, scope.ownerId, cursorId(cursor) ?? -1];
      if (query.kind !== undefined) {
        clauses.push("kind = ?");
        params.push(encodeIndexed(query.kind));
      }
      if (query.at === "current") {
        clauses.push("retired_at IS NULL");
      } else {
        clauses.push("created_at <= ?", "(retired_at IS NULL OR retired_at > ?)");
        params.push(query.at, query.at);
      }
      params.push(limit + 1);
      const rows = await this.all(
        this.sql,
        `SELECT record FROM pi.documents WHERE ${clauses.join(" AND ")} ORDER BY id LIMIT ?`,
        ...params,
      );
      return page(rows.map((r) => parseJson<DocumentRecord>(r.record)), limit);
    });
  }

  /** Waits for admitted calls; the shared connection pool stays open. */
  close(_context: Context): Promise<void> {
    if (this.closing === undefined) {
      this.closed = true;
      this.closing =
        this.inflight === 0
          ? Promise.resolve()
          : new Promise<void>((resolve) => {
              this.drained = resolve;
            });
    }
    return this.closing;
  }

  private async admit<T>(op: () => Promise<T>): Promise<T> {
    this.assertOpen();
    this.inflight++;
    try {
      return await op();
    } finally {
      if (--this.inflight === 0) this.drained?.();
    }
  }

  private async readConversation(id: number): Promise<ConversationRecord | undefined> {
    const row = await this.get(this.sql, "SELECT record FROM pi.conversations WHERE session_id = ? AND id = ?", this.session, id);
    return row === undefined ? undefined : parseJson<ConversationRecord>(row.record);
  }

  private async materializeDocument(ex: Reader, id: number, at: DocumentPoint): Promise<StoredDocument | undefined> {
    const row = await ex.get("SELECT record FROM pi.documents WHERE session_id = ? AND id = ?", this.session, id);
    if (row === undefined) return undefined;
    const record = parseJson<DocumentRecord>(row.record);
    if (at !== "current" && isCurrentOnly(record)) {
      throw new StorageRequestError(`Document ${id} does not retain historical content`);
    }
    if (!isAliveAt(record, at)) return undefined;
    const upper = at === "current" ? Number.MAX_SAFE_INTEGER : at;
    const base = await ex.get(
      "SELECT seq, kind, version, content FROM pi.document_revisions WHERE session_id = ? AND document_id = ? AND kind = 'base' AND seq <= ? ORDER BY seq DESC LIMIT 1",
      this.session,
      id,
      upper,
    );
    if (base === undefined) throw new Error(`Document ${id} is missing a required base`);
    let value = parseJson<JsonValue>(base.content);
    const tail = await ex.all(
      "SELECT seq, kind, version, content FROM pi.document_revisions WHERE session_id = ? AND document_id = ? AND seq > ? AND seq <= ? ORDER BY seq",
      this.session,
      id,
      base.seq,
      upper,
    );
    for (const revision of tail) {
      if (revision.kind !== "delta" || revision.version !== base.version) {
        throw new Error(`Document ${id} crosses a stored version boundary without a base`);
      }
      value = apply(value, parseJson<Op[]>(revision.content));
    }
    return { record, version: Number(base.version), value, deltasSinceBase: tail.length } as StoredDocument;
  }

  private async checkGlobalIds(ex: Reader, writes: readonly StorageWrite[]) {
    const claimed = new Map<number, Table>();
    for (const write of writes) {
      if (write.type === "document.change" || write.type === "document.retire") continue;
      const document = write.type === "document.create" || write.type === "document.copy";
      const table: Table = document ? "document" : (write.type as Table);
      const id = document ? write.record.id : (write as { value: { id: number } }).value.id;
      const existing = (await ex.get("SELECT record_type FROM pi.record_ids WHERE session_id = ? AND id = ?", this.session, id))
        ?.record_type as Table | undefined;
      const earlier = claimed.get(id);
      if (table === "conversation" || table === "entry" || table === "document") {
        if (existing !== undefined) throw new Error(`ID ${id} already belongs to ${existing}`);
        if (earlier !== undefined) throw new Error(`ID ${id} is written more than once`);
      } else {
        if (existing !== undefined && existing !== table) throw new Error(`ID ${id} already belongs to ${existing}`);
        if (earlier !== undefined && earlier !== table) throw new Error(`ID ${id} is written as two record types`);
      }
      claimed.set(id, table);
    }
  }

  private prepareDocumentActions(writes: readonly StorageWrite[]): Map<number, DocumentAction> {
    const actions = new Map<number, DocumentAction>();
    for (const write of writes) {
      if (
        write.type !== "document.create" &&
        write.type !== "document.copy" &&
        write.type !== "document.change" &&
        write.type !== "document.retire"
      ) {
        continue;
      }
      const id = write.type === "document.create" || write.type === "document.copy" ? write.record.id : write.id;
      let action = actions.get(id);
      if (action === undefined) {
        action = { retire: false };
        actions.set(id, action);
      }
      switch (write.type) {
        case "document.create":
          if (action.create !== undefined || action.content !== undefined || action.copy !== undefined) {
            throw new Error(`Document ${id} has more than one content command`);
          }
          action.create = write.record;
          action.content = write.content;
          break;
        case "document.copy":
          if (action.create !== undefined || action.content !== undefined || action.copy !== undefined) {
            throw new Error(`Document ${id} has more than one content command`);
          }
          action.create = write.record;
          action.copy = write.source;
          break;
        case "document.change":
          if (action.content !== undefined || action.copy !== undefined) {
            throw new Error(`Document ${id} has more than one content command`);
          }
          action.content = write.content;
          break;
        case "document.retire":
          if (action.retire) throw new Error(`Document ${id} is retired more than once`);
          action.retire = true;
          break;
      }
    }
    return actions;
  }

  private async checkDocumentActions(ex: Reader, actions: Map<number, DocumentAction>) {
    const liveCounts = new Map<string, number>();
    for (const [id, action] of actions) {
      if (action.copy !== undefined && actions.has(action.copy.id)) {
        throw new Error(`Document copy ${id} source is changed in the copy batch`);
      }
      const row = await ex.get("SELECT record FROM pi.documents WHERE session_id = ? AND id = ?", this.session, id);
      const existing = row === undefined ? undefined : parseJson<DocumentRecord>(row.record);
      if (action.create === undefined && existing === undefined) throw new Error(`Unknown document: ${id}`);
      if (action.create !== undefined && existing !== undefined) throw new Error(`Document ${id} already exists`);
      if (existing?.retiredAt !== undefined) throw new Error(`Document ${id} is retired`);
      if (action.content?.kind === "delta") {
        const previous = await ex.get(
          "SELECT version FROM pi.document_revisions WHERE session_id = ? AND document_id = ? ORDER BY seq DESC LIMIT 1",
          this.session,
          id,
        );
        if (previous === undefined) throw new Error(`Document ${id} delta has no base`);
        if (previous.version !== action.content.version) throw new Error(`Document ${id} version transition requires a base`);
      }
      const record = (action.create ?? existing)!;
      const key = addressKey(record);
      let live = liveCounts.get(key);
      if (live === undefined) {
        const p = addressParts(record);
        const current = await ex.get(
          "SELECT id FROM pi.documents WHERE session_id = ? AND kind = ? AND scope_kind = ? AND owner_id = ? AND family = ? AND key_value = ? AND retired_at IS NULL LIMIT 1",
          this.session,
          p.kind,
          p.scopeKind,
          p.ownerId,
          p.family,
          p.keyValue,
        );
        live = current === undefined ? 0 : 1;
      }
      if (action.retire && existing !== undefined) live--;
      if (action.create !== undefined && !action.retire) live++;
      liveCounts.set(key, live);
    }
    for (const live of liveCounts.values()) {
      if (live > 1) throw new Error("Document address already has a current incarnation");
    }
  }

  /** Resolve each copy to a base of its source's state before this batch, which may not change the source. */
  private async resolveCopies(ex: Reader, actions: Map<number, DocumentAction>) {
    for (const [id, action] of actions) {
      if (action.copy === undefined) continue;
      try {
        const stored = await this.materializeDocument(ex, action.copy.id, action.copy.at);
        if (stored === undefined) throw new Error(`Fork source document ${action.copy.id} cannot be read`);
        const create = action.create!;
        if (
          stored.record.scope.kind !== "conversation" ||
          create.scope.kind !== "conversation" ||
          stored.record.kind !== create.kind ||
          stored.record.key !== create.key ||
          stored.record.history !== create.history ||
          stored.record.fork !== create.fork
        ) {
          throw new Error(`Fork source document ${action.copy.id} does not match the copied record`);
        }
        action.content = { kind: "base", version: stored.version, value: stored.value } as DocumentContent;
      } catch (error) {
        throw new Error(`Document copy ${id} was rejected`, { cause: error });
      }
    }
  }

  private async applyTableWrite(ex: Executor, write: StorageWrite, seq: Seq) {
    switch (write.type) {
      case "conversation":
        await this.claimId(ex, write.value.id, "conversation");
        await this.all(
          ex,
          "INSERT INTO pi.conversations (session_id, id, owner_conversation_id, owner_task_id, record) VALUES (?, ?, ?, ?, ?)",
          this.session,
          write.value.id,
          write.value.owner?.conversationId ?? null,
          write.value.owner?.taskId ?? null,
          encodeJson(write.value),
        );
        break;
      case "entry":
        await this.claimId(ex, write.value.id, "entry");
        await this.all(
          ex,
          "INSERT INTO pi.entries (session_id, id, conversation_id, head, commit_seq, record) VALUES (?, ?, ?, ?, ?, ?)",
          this.session,
          write.value.id,
          write.value.conversationId,
          write.value.head ?? null,
          seq,
          encodeJson(write.value),
        );
        break;
      case "task":
        await this.claimId(ex, write.value.id, "task");
        await this.all(
          ex,
          `INSERT INTO pi.tasks (session_id, id, conversation_id, kind, status, abort_requested, background, record)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?)
           ON CONFLICT (session_id, id) DO UPDATE SET conversation_id = excluded.conversation_id, kind = excluded.kind,
             status = excluded.status, abort_requested = excluded.abort_requested,
             background = excluded.background, record = excluded.record`,
          this.session,
          write.value.id,
          write.value.conversationId,
          encodeIndexed(write.value.kind),
          write.value.state.status,
          write.value.abortRequested,
          write.value.background,
          encodeJson(write.value),
        );
        break;
      case "submission":
        await this.claimId(ex, write.value.id, "submission");
        await this.all(
          ex,
          `INSERT INTO pi.submissions (session_id, id, conversation_id, request_id, status, record) VALUES (?, ?, ?, ?, ?, ?)
           ON CONFLICT (session_id, id) DO UPDATE SET conversation_id = excluded.conversation_id,
             request_id = excluded.request_id, status = excluded.status, record = excluded.record`,
          this.session,
          write.value.id,
          write.value.conversationId,
          write.value.requestId === undefined ? null : encodeIndexed(write.value.requestId),
          write.value.status,
          encodeJson(write.value),
        );
        break;
      default:
        break;
    }
  }

  private async claimId(ex: Executor, id: number, table: Table) {
    await this.all(
      ex,
      "INSERT INTO pi.record_ids (session_id, id, record_type) VALUES (?, ?, ?) ON CONFLICT DO NOTHING",
      this.session,
      id,
      table,
    );
  }

  private async applyDocumentActions(ex: Executor, actions: Map<number, DocumentAction>, seq: Seq) {
    for (const [id, action] of actions) {
      const content = action.content;
      let record: DocumentRecord;
      if (action.create !== undefined) {
        record = { ...action.create, createdAt: seq, ...(action.retire ? { retiredAt: seq } : {}) } as DocumentRecord;
        const p = addressParts(record);
        await this.claimId(ex, id, "document");
        await this.all(
          ex,
          `INSERT INTO pi.documents (session_id, id, kind, family, key_value, scope_kind, owner_id, created_at, retired_at, record)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
          this.session,
          id,
          p.kind,
          p.family,
          p.keyValue,
          p.scopeKind,
          p.ownerId,
          seq,
          action.retire ? seq : null,
          encodeJson(record),
        );
      } else {
        const row = await this.get(ex, "SELECT record FROM pi.documents WHERE session_id = ? AND id = ?", this.session, id);
        record = parseJson<DocumentRecord>(row!.record);
      }
      if (content !== undefined) {
        if (content.kind === "base" && isCurrentOnly(record)) {
          await this.all(ex, "DELETE FROM pi.document_revisions WHERE session_id = ? AND document_id = ?", this.session, id);
        }
        const encoded = content.kind === "base" ? encodeJson(content.value) : encodeJson(content.ops);
        await this.all(
          ex,
          "INSERT INTO pi.document_revisions (session_id, document_id, seq, kind, version, content) VALUES (?, ?, ?, ?, ?, ?)",
          this.session,
          id,
          seq,
          content.kind,
          content.version,
          encoded,
        );
      }
      if (action.retire) {
        if (action.create === undefined) {
          record = { ...record, retiredAt: seq };
          await this.all(
            ex,
            "UPDATE pi.documents SET retired_at = ?, record = ? WHERE session_id = ? AND id = ?",
            seq,
            encodeJson(record),
            this.session,
            id,
          );
        }
        if (isCurrentOnly(record)) {
          await this.all(ex, "DELETE FROM pi.document_revisions WHERE session_id = ? AND document_id = ?", this.session, id);
        }
      }
    }
  }

  private assertOpen() {
    if (this.closed) throw new Error("PostgresStorage is closed");
  }
}
