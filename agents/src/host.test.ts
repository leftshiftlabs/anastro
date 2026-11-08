import { fauxAssistantMessage, fauxProvider, fauxToolCall, type FauxResponseStep } from "@earendil-works/pi-ai";
import { afterAll, afterEach, beforeAll, describe, expect, it } from "vitest";
import { HeldElsewhere, Host, type HostOptions, type ThreadState } from "./host";
import { providerId } from "./models";
import { FakeAnastrod } from "./testing/fake-anastrod";
import { DATABASE_URL, type Scratch, scratchDatabase } from "./testing/pg";

const PROJECT = "00000000-0000-7000-8000-000000000001";

async function until<T>(f: () => Promise<T | undefined>, what: string, timeoutMs = 10_000): Promise<T> {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    const v = await f();
    if (v !== undefined) return v;
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${what}`);
    await new Promise((r) => setTimeout(r, 25));
  }
}

describe.skipIf(DATABASE_URL === undefined)("Host", () => {
  let db: Scratch;
  const hosts: Host[] = [];
  beforeAll(async () => {
    db = await scratchDatabase();
  });
  afterEach(async () => {
    for (const h of hosts.splice(0)) await h.stop();
  });
  afterAll(async () => {
    await db?.drop();
  });

  /** A host whose threads answer from `script`, per thread. */
  function host(fake: FakeAnastrod, script: Map<string, FauxResponseStep[]>, extra: Partial<HostOptions> = {}) {
    const h = new Host({
      sql: db.sql,
      holder: `test-${crypto.randomUUID()}`,
      gateway: "http://gateway.test/v1/inference",
      defaultModel: "test-model",
      token: async (t) => `token-${t}`,
      cluster: (t) => fake.client(t),
      allowRules: async () => [],
      provider: (thread, model) => {
        const faux = fauxProvider({ provider: providerId(thread), models: [{ id: model }] });
        faux.setResponses(script.get(thread) ?? [fauxAssistantMessage("ok")]);
        return faux.provider;
      },
      ...extra,
    });
    hosts.push(h);
    return h;
  }

  const settled = (h: Host, thread: string) =>
    until(async () => {
      const s = await h.state(thread);
      return s.status === "idle" || s.status === "failed" ? s : undefined;
    }, `thread ${thread} to settle`);

  /** The thread's log, oldest first, without the system prompt entries Pi writes when the prompt changes. */
  const log = async (h: Host, thread: string, conversation_id?: number) =>
    (await h.entries(thread, { limit: 100, ...(conversation_id ? { conversation_id } : {}) })).entries
      .map((e) => e.entry)
      .filter((e) => e.kind !== "pi.system")
      .reverse();
  const kinds = async (h: Host, thread: string) => (await log(h, thread)).map((e) => e.kind);

  it("answers a message and keeps the log in Postgres", async () => {
    const thread = crypto.randomUUID();
    const h = host(new FakeAnastrod(), new Map([[thread, [fauxAssistantMessage("hello there")]]]));
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "hi" });
    await settled(h, thread);
    expect(await kinds(h, thread)).toEqual(["pi.user", "pi.assistant"]);
    const [status] = await db.sql<{ status: string }[]>`select status from pi.threads where thread_id = ${thread}`;
    expect(status!.status).toBe("idle");
  });

  it("runs machine tools as the thread, keyed by its tool call", async () => {
    const thread = crypto.randomUUID();
    const fake = new FakeAnastrod();
    const h = host(
      fake,
      new Map([
        [
          thread,
          [
            fauxAssistantMessage(fauxToolCall("machine_create", { name: "box", cpus: 1, memory_mib: 512 }), { stopReason: "toolUse" }),
            fauxAssistantMessage(fauxToolCall("bash", { machine: "box", command: "pnpm test" }), { stopReason: "toolUse" }),
            fauxAssistantMessage("done"),
          ],
        ],
      ]),
    );
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "test it" });
    await settled(h, thread);
    const [box] = [...fake.machines.values()];
    expect(box).toMatchObject({ name: "box", thread, project: PROJECT });
    const create = fake.calls.find((c) => c.method === "POST" && c.path === "/v1/machines")!;
    expect(create.body).toMatchObject({ cpus: 1, memory_bytes: 512 * 2 ** 20 });
    expect(create.body).not.toHaveProperty("disk_bytes");
    const bash = fake.calls.find((c) => c.path.endsWith("/bash"))!;
    expect(bash.body).toEqual({ cmd: "pnpm test", commit: true });
    expect(bash.headers.authorization).toBe(`Bearer token-${thread}`);
    expect(bash.headers["idempotency-key"]).toMatch(new RegExp(`^${thread}/\\d+$`));
    expect(bash.headers["x-anastro-thread-entry"]).toMatch(/^\d+\/\d+$/);
    const results = (await log(h, thread)).filter((e) => e.kind === "pi.tool-result");
    expect(JSON.stringify(results[1])).toContain("ran pnpm test");
  });

  it("asks again for a bash result apid lost, with the same key, and runs it once", async () => {
    const thread = crypto.randomUUID();
    const fake = new FakeAnastrod();
    const box = { id: crypto.randomUUID(), name: "box", project: PROJECT, state: "running", thread };
    fake.machines.set(box.id, box);
    fake.dropBashResponses = 1;
    const h = host(
      fake,
      new Map([
        [
          thread,
          [
            fauxAssistantMessage(fauxToolCall("bash", { machine: "box", command: "make" }), { stopReason: "toolUse" }),
            fauxAssistantMessage("built"),
          ],
        ],
      ]),
    );
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "build" });
    await settled(h, thread);
    expect(fake.executions).toBe(1);
    const calls = fake.calls.filter((c) => c.path.endsWith("/bash"));
    expect(calls).toHaveLength(2);
    expect(new Set(calls.map((c) => c.headers["idempotency-key"])).size).toBe(1);
    const result = (await log(h, thread)).find((e) => e.kind === "pi.tool-result")!;
    expect(JSON.stringify(result)).toContain("ran make");
  });

  it("waits for approval in supervised mode", async () => {
    const thread = crypto.randomUUID();
    const fake = new FakeAnastrod();
    const box = { id: crypto.randomUUID(), name: "box", project: PROJECT, state: "running", thread };
    fake.machines.set(box.id, box);
    const h = host(
      fake,
      new Map([
        [
          thread,
          [
            fauxAssistantMessage(fauxToolCall("bash", { machine: box.id, command: "rm -rf build" }), { stopReason: "toolUse" }),
            fauxAssistantMessage("cleaned"),
          ],
        ],
      ]),
    );
    await h.create({ thread_id: thread, project_id: PROJECT, access: "supervised", message: "clean up" });
    const waiting = await until(async () => {
      const s = await h.state(thread);
      return s.status === "waiting" ? s : undefined;
    }, "an approval");
    expect(fake.executions).toBe(0);
    const approval = waiting.pending_approvals[0]!;
    expect(approval).toMatchObject({ tool: "bash", summary: `${box.id}$ rm -rf build`, status: "pending" });
    const [stored] = await db.sql<{ status: string }[]>`select status from pi.threads where thread_id = ${thread}`;
    expect(stored!.status).toBe("waiting");

    await h.decide(thread, approval.id, { decision: "approved", decided_by: "user:alice" });
    await settled(h, thread);
    expect(fake.executions).toBe(1);
    expect(await kinds(h, thread)).toEqual([
      "pi.user",
      "pi.assistant",
      "anastro.approval",
      "anastro.approval-decision",
      "pi.tool-result",
      "pi.assistant",
    ]);
  });

  it("rolls back to an entry, keeping the rest as a side branch, and rolls forward", async () => {
    const thread = crypto.randomUUID();
    const h = host(new FakeAnastrod(), new Map([[thread, [fauxAssistantMessage("one"), fauxAssistantMessage("two"), fauxAssistantMessage("three")]]]));
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "first" });
    await settled(h, thread);
    await h.submit(thread, { message: "second", mode: "queue" });
    await until(async () => ((await kinds(h, thread)).length === 4 ? true : undefined), "the second answer");
    await settled(h, thread);
    const before = await log(h, thread);
    const firstAnswer = before[1]!.id;

    const rolled = await h.rollback(thread, { to_entry: firstAnswer });
    expect(rolled.branches).toEqual([{ conversation_id: rolled.previous_conversation_id, left_at_entry: firstAnswer }]);
    expect(await kinds(h, thread)).toEqual(["pi.user", "pi.assistant"]);
    expect(await log(h, thread, rolled.previous_conversation_id)).toEqual(before);

    // The thread goes on from the rolled-back point.
    await h.submit(thread, { message: "again", mode: "queue" });
    await until(async () => ((await kinds(h, thread)).length === 4 ? true : undefined), "an answer after the rollback");

    // Undo: roll forward onto the side branch's last entry.
    const forward = await h.rollback(thread, { to_entry: before[3]!.id, conversation_id: rolled.previous_conversation_id });
    expect(await log(h, thread)).toEqual(before);
    expect(forward.branches.map((b) => b.conversation_id)).toEqual([rolled.previous_conversation_id, rolled.conversation_id]);
  });

  it("forks a thread at an entry into a new one", async () => {
    const thread = crypto.randomUUID();
    const child = crypto.randomUUID();
    const h = host(
      new FakeAnastrod(),
      new Map([
        [thread, [fauxAssistantMessage("parent answer")]],
        [child, [fauxAssistantMessage("child answer")]],
      ]),
    );
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "start" });
    await settled(h, thread);
    const [user] = await log(h, thread);
    const forked = await h.fork(thread, { at_entry: user!.id, thread_id: child });
    expect(forked.session_id).toBe((await h.state(thread)).session_id);
    await h.submit(child, { message: "branch off", mode: "queue" });
    await until(async () => ((await kinds(h, child)).length === 3 ? true : undefined), "the child's answer");
    expect(await kinds(h, child)).toEqual(["pi.user", "pi.user", "pi.assistant"]);
    expect(await kinds(h, thread)).toEqual(["pi.user", "pi.assistant"]);
  });

  it("hands a session to another sidecar only once its lease lapses, and never reruns bash", async () => {
    const thread = crypto.randomUUID();
    const fake = new FakeAnastrod();
    const box = { id: crypto.randomUUID(), name: "box", project: PROJECT, state: "running", thread };
    fake.machines.set(box.id, box);
    let started!: () => void;
    const running = new Promise<void>((r) => (started = r));
    fake.bash = (_cmd, signal) =>
      new Promise((_resolve, reject) => {
        started();
        signal?.addEventListener("abort", () => reject(new Error("aborted")));
      });
    const a = host(
      fake,
      new Map([
        [thread, [fauxAssistantMessage(fauxToolCall("bash", { machine: box.id, command: "sleep 1000" }), { stopReason: "toolUse" })]],
      ]),
      { leaseTtlMs: 1_500 },
    );
    await a.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "go" });
    await running;

    const b = host(fake, new Map([[thread, [fauxAssistantMessage("recovered")]]]), { leaseTtlMs: 1_500 });
    await expect(b.submit(thread, { message: "hi", mode: "queue" })).rejects.toBeInstanceOf(HeldElsewhere);

    // A stalls past its lease (a partition, a frozen process): B takes the session over, and A's
    // storage refuses A's writes from then on.
    const session = (await a.state(thread)).session_id;
    await db.sql`update pi.leases set expires_at = now() - interval '1 second' where session_id = ${session}`;
    b.startRecovery(200);
    const state: ThreadState = await until(async () => {
      if (!(await b.holds(thread))) return undefined;
      const s = await b.state(thread);
      return s.status === "idle" ? s : undefined;
    }, "b to take over and finish");
    expect(state.status).toBe("idle");
    expect(fake.executions).toBe(1);
    const result = (await log(b, thread)).find((e) => e.kind === "pi.tool-result")!;
    expect(JSON.stringify(result)).toMatch(/interrupt/i);
    // A finds out at its next renewal and lets go.
    await until(async () => ((await a.holds(thread)) ? undefined : true), "a to let go");
  }, 30_000);
});
