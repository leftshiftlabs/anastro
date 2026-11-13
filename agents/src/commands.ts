// Requests for a thread whose session another sidecar holds (§14.9). apid
// calls the sidecar on its own node; when that sidecar doesn't hold the
// session, it queues the request in `pi.commands` and rings the holder with
// `pg_notify`. The holder runs it and writes the result back, so any node
// serves any thread.
import { HeldElsewhere, HostError, type Host } from "./host";
import type { Sql } from "./db";

export type Command =
  | { op: "submit"; thread: string; args: Parameters<Host["submit"]>[1] }
  | { op: "activity"; thread: string; args: Parameters<Host["activity"]>[1] }
  | { op: "retry"; thread: string; args?: Parameters<Host["retry"]>[1] }
  | { op: "abort"; thread: string }
  | { op: "compact"; thread: string; args: Parameters<Host["compact"]>[1] }
  | { op: "archive"; thread: string }
  | { op: "unarchive"; thread: string }
  | { op: "delete"; thread: string }
  | { op: "decide"; thread: string; approval: string; args: Parameters<Host["decide"]>[2] }
  | { op: "answer"; thread: string; question: string; args: Parameters<Host["answer"]>[2] }
  | { op: "rollback"; thread: string; args: Parameters<Host["rollback"]>[1] }
  | { op: "withdraw"; thread: string; queued: number }
  | { op: "steer_queued"; thread: string; queued: number }
  | { op: "set_access"; thread: string; access: Parameters<Host["setAccess"]>[1] }
  | { op: "edit_queued"; thread: string; queued: number; args: Parameters<Host["editQueued"]>[2] }
  | { op: "fork"; thread: string; args: Parameters<Host["fork"]>[1] }
  | { op: "clear"; thread: string }
  | { op: "undo_clear"; thread: string };

const CHANNEL = "anastro_agents";
const DONE = "anastro_agents_done";

export function run(host: Host, c: Command): Promise<unknown> {
  switch (c.op) {
    case "submit":
      return host.submit(c.thread, c.args);
    case "activity":
      return host.activity(c.thread, c.args);
    case "retry":
      return host.retry(c.thread, c.args);
    case "compact":
      return host.compact(c.thread, c.args);
    case "abort":
      return host.abort(c.thread);
    case "archive":
      return host.archive(c.thread);
    case "unarchive":
      return host.unarchive(c.thread);
    case "delete":
      return host.delete(c.thread);
    case "decide":
      return host.decide(c.thread, c.approval, c.args);
    case "answer":
      return host.answer(c.thread, c.question, c.args);
    case "rollback":
      return host.rollback(c.thread, c.args);
    case "withdraw":
      return host.withdraw(c.thread, c.queued);
    case "steer_queued":
      return host.steerQueued(c.thread, c.queued);
    case "set_access":
      return host.setAccess(c.thread, c.access);
    case "edit_queued":
      return host.editQueued(c.thread, c.queued, c.args);
    case "fork":
      return host.fork(c.thread, c.args);
    case "clear":
      return host.clear(c.thread);
    case "undo_clear":
      return host.undoClear(c.thread);
  }
}

type Failure = { status: number; message: string };

export class Commands {
  private stopped = false;
  private sweepTimer: ReturnType<typeof setInterval> | undefined;
  private readonly waiting = new Map<number, () => void>();
  private unlisten: (() => Promise<void>)[] = [];

  constructor(
    private readonly sql: Sql,
    private readonly host: Host,
    private readonly timeoutMs = 30_000,
  ) {}

  async start() {
    const a = await this.sql.listen(CHANNEL, () => void this.sweep());
    const b = await this.sql.listen(DONE, (id) => this.waiting.get(Number(id))?.());
    this.unlisten = [a.unlisten, b.unlisten];
    // The doorbell can be missed (a reconnect); the sweep is the fallback.
    this.sweepTimer = setInterval(() => void this.sweep(), 2_000);
  }

  async stop() {
    this.stopped = true;
    if (this.sweepTimer) clearInterval(this.sweepTimer);
    for (const u of this.unlisten) await u().catch(() => undefined);
  }

  /** Run `c` here, or on the sidecar that holds its session. */
  async dispatch(c: Command): Promise<unknown> {
    try {
      return await run(this.host, c);
    } catch (error) {
      if (!(error instanceof HeldElsewhere)) throw error;
      return this.forward(error.session, c);
    }
  }

  private async forward(session: string, c: Command): Promise<unknown> {
    const [row] = await this.sql<{ id: number }[]>`
      insert into pi.commands (session_id, body) values (${session}, ${JSON.stringify(c)}) returning id`;
    const id = row!.id;
    await this.sql`select pg_notify(${CHANNEL}, ${session})`;
    let deadline = Date.now() + this.timeoutMs;
    for (;;) {
      const [done] = await this.sql<{ result: string | null; error: string | null }[]>`
        select result, error from pi.commands where id = ${id}`;
      // Gone with its session: the holder deleted the session's last thread.
      if (done === undefined) return null;
      if (done.result !== null || done.error !== null) {
        await this.sql`delete from pi.commands where id = ${id}`;
        if (done.error !== null) {
          const f = JSON.parse(done.error) as Failure;
          throw new HostError(f.status as HostError["status"], f.message);
        }
        return JSON.parse(done.result ?? "null");
      }
      if (Date.now() > deadline) {
        // Nobody took it in time: withdraw it. Once taken, it runs to the end; keep waiting.
        const withdrawn = await this.sql`delete from pi.commands where id = ${id} and done_at is null returning 1`;
        if (withdrawn.length > 0) throw new HostError(503, "the sidecar holding this thread didn't answer");
        deadline = Date.now() + this.timeoutMs;
      }
      await new Promise<void>((resolve) => {
        const t = setTimeout(resolve, 500);
        this.waiting.set(id, () => {
          clearTimeout(t);
          resolve();
        });
      });
      this.waiting.delete(id);
    }
  }

  /** Run what other sidecars queued for the sessions this one holds. */
  private async sweep() {
    if (this.stopped) return;
    try {
      const pending = await this.sql<{ id: number; session_id: string; body: string }[]>`
        select id, session_id, body from pi.commands where done_at is null order by id limit 64`;
      for (const p of pending) {
        const c = JSON.parse(p.body) as Command;
        if (!(await this.host.holds(c.thread).catch(() => false))) continue;
        const claimed = await this.sql`
          update pi.commands set done_at = now() where id = ${p.id} and done_at is null returning 1`;
        if (claimed.length === 0) continue;
        let result: string | null = null;
        let error: string | null = null;
        try {
          result = JSON.stringify((await run(this.host, c)) ?? null);
        } catch (e) {
          // The caller sees only the message: what went wrong unexpectedly is told here.
          if (!(e instanceof HostError)) console.error(`commands: ${c.op} ${c.thread}:`, e);
          const status = e instanceof HostError ? e.status : 500;
          error = JSON.stringify({ status, message: (e as Error).message } satisfies Failure);
        }
        await this.sql`update pi.commands set result = ${result}, error = ${error} where id = ${p.id}`;
        await this.sql`select pg_notify(${DONE}, ${String(p.id)})`;
      }
    } catch (error) {
      console.error("commands:", error);
    }
  }
}
