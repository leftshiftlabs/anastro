import { fauxAssistantMessage, fauxProvider, fauxToolCall, type FauxResponseStep } from "@earendil-works/pi-ai";
import type { JsonObject } from "@earendil-works/pi-durable";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { afterAll, afterEach, beforeAll, describe, expect, it } from "vitest";
import { Commands } from "./commands";
import { HeldElsewhere, Host, type HostEvent, type HostOptions, type ThreadState } from "./host";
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

  it("leaves a thread's last activity alone when a restarted host opens it", async () => {
    const thread = crypto.randomUUID();
    const first = host(new FakeAnastrod(), new Map());
    await first.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "hi" });
    await settled(first, thread);
    await first.stop();
    const updated = async () =>
      (await db.sql<{ updated_at: Date }[]>`select updated_at from pi.threads where thread_id = ${thread}`)[0]!.updated_at.getTime();
    const before = await updated();
    const second = host(new FakeAnastrod(), new Map());
    const events: HostEvent[] = [];
    const unsubscribe = await second.subscribe(thread, (e) => events.push(e));
    unsubscribe();
    expect(events.find((e) => e.type === "status")).toMatchObject({ data: { status: "idle" } });
    expect(await updated()).toBe(before);
  });

  it("publishes interactive HTML and retains its document in the conversation log", async () => {
    const thread = crypto.randomUUID();
    const html = '<select aria-label="View"><option>Board</option><option>Layers</option></select><script>console.log("ready")</script>';
    const fake = new FakeAnastrod();
    const h = host(fake, new Map([[thread, [
      fauxAssistantMessage(fauxToolCall("html_render", { html, title: "Board", height: 420 }), { stopReason: "toolUse" }),
      fauxAssistantMessage("Done"),
    ]]]));
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "Show the board" });
    await settled(h, thread);
    const entries = await log(h, thread);
    const result = entries.find((e) => e.kind === "pi.tool-result")!;
    expect(result).toBeDefined();
    expect(JSON.stringify(result.model)).toContain('html_render');
    expect(JSON.stringify(result.model)).toContain('Displayed Board inline');
    expect(JSON.stringify(result.model)).toContain(JSON.stringify(html).slice(1, -1));
    await h.stop();
    const reopened = host(fake, new Map());
    expect((await log(reopened, thread)).find((e) => e.kind === "pi.tool-result")?.model).toEqual(result.model);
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

  it("forks a machine from a snapshot of its workspace, with its environment and size", async () => {
    const thread = crypto.randomUUID();
    const fake = new FakeAnastrod();
    const resources = { cpus: 4, memory_bytes: 8 * 2 ** 30, disk_bytes: 40 * 2 ** 30 };
    const environment = { kind: "nix", flake: "github:acme/envs#node" };
    const running = { id: crypto.randomUUID(), name: "setup", project: PROJECT, state: "running", thread, head: "snap-old", environment, resources };
    const stopped = { id: crypto.randomUUID(), name: "idle", project: PROJECT, state: "stopped", thread, head: "snap-head", environment, resources };
    fake.machines.set(running.id, running);
    fake.machines.set(stopped.id, stopped);
    const h = host(fake, new Map([[thread, [
      fauxAssistantMessage(fauxToolCall("machine_create", { name: "a", fork: "setup" }), { stopReason: "toolUse" }),
      fauxAssistantMessage(fauxToolCall("machine_create", { name: "b", fork: "idle", cpus: 1 }), { stopReason: "toolUse" }),
      fauxAssistantMessage("done"),
    ]]]));
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "fork it" });
    await settled(h, thread);
    const creates = fake.calls.filter((c) => c.method === "POST" && c.path === "/v1/machines");
    expect(fake.calls.filter((c) => c.path.endsWith("/checkpoint")).map((c) => c.path)).toEqual([`/v1/machines/${running.id}/checkpoint`]);
    expect(creates[0]!.body).toMatchObject({ name: "a", from: expect.stringMatching(/^snap-\d+$/), environment, ...resources });
    expect(creates[0]!.body).not.toMatchObject({ from: "snap-old" });
    expect(creates[1]!.body).toMatchObject({ name: "b", from: "snap-head", environment, cpus: 1, memory_bytes: resources.memory_bytes });
  });

  it("treats empty optional strings as left out when creating a machine", async () => {
    const thread = crypto.randomUUID();
    const fake = new FakeAnastrod();
    const h = host(fake, new Map([[thread, [
      fauxAssistantMessage(fauxToolCall("machine_create", { name: "", fork: "", environment: "", cpus: 2 }), { stopReason: "toolUse" }),
      fauxAssistantMessage("done"),
    ]]]));
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "make one" });
    await settled(h, thread);
    const create = fake.calls.find((c) => c.method === "POST" && c.path === "/v1/machines")!;
    expect(create.body).toMatchObject({ project: PROJECT, thread, cpus: 2 });
    expect(create.body).not.toHaveProperty("from");
    expect(create.body).not.toHaveProperty("environment");
    expect((create.body as { name?: string }).name).toBeUndefined();
    expect(fake.machines.size).toBe(1);
  });

  it("runs Git workflow tools through the attached machine with quoted arguments", async () => {
    const thread = crypto.randomUUID();
    const fake = new FakeAnastrod();
    const machine = {id:crypto.randomUUID(),name:"box",project:PROJECT,state:"running",thread};
    fake.machines.set(machine.id,machine);
    const h = host(fake,new Map([[thread,[
      fauxAssistantMessage(fauxToolCall("git_branch",{machine:"box",cwd:"/workspace/repo",slug:"task"}),{stopReason:"toolUse"}),
      fauxAssistantMessage(fauxToolCall("git_commit",{machine:"box",cwd:"/workspace/repo",message:"Fix 'quoted' value; $(never-run)"}),{stopReason:"toolUse"}),
      fauxAssistantMessage("done"),
    ]]]));
    await h.create({thread_id:thread,project_id:PROJECT,access:"full",message:"commit it"});
    await settled(h,thread);
    const calls = fake.calls.filter((c) => c.path.endsWith("/bash"));
    expect(calls).toHaveLength(2);
    expect(calls[0]!.body).toMatchObject({cmd:"cd '/workspace/repo' && git anastro-branch 'task'",commit:true});
    expect(calls[1]!.body).toMatchObject({cmd:`cd '/workspace/repo' && git anastro-commit 'Fix '\"'\"'quoted'\"'\"' value; $(never-run)'`,commit:true});
    expect(calls[1]!.headers["idempotency-key"]).toContain(`${thread}/`);
  });

  it("opens, links and guides pull requests through apid as the thread", async () => {
    const thread = crypto.randomUUID();
    const fake = new FakeAnastrod();
    const stops = [{ title: "The fix", path: "src/lib.rs", start_line: 1, end_line: 3, note: "Calls b." }];
    const h = host(
      fake,
      new Map([
        [
          thread,
          [
            fauxAssistantMessage(fauxToolCall("pull_request_open", { head: "anastro/fix", title: "Fix it", draft: true }), {
              stopReason: "toolUse",
            }),
            fauxAssistantMessage(fauxToolCall("pull_request_link", { pull_request: "https://github.com/acme/api/pull/7" }), {
              stopReason: "toolUse",
            }),
            fauxAssistantMessage(
              fauxToolCall("pull_request_guide", { pull_request: "acme/api#40", summary: "Read the core first.", stops }),
              { stopReason: "toolUse" },
            ),
            fauxAssistantMessage(fauxToolCall("pull_request_comment", {pull_request:"acme/api#40",body:"Check this",path:"src/lib.rs",line:3,side:"RIGHT",head_sha:"abc"}),{stopReason:"toolUse"}),
            fauxAssistantMessage(fauxToolCall("pull_request_stack", {repo:"acme/api",numbers:[7,40]}),{stopReason:"toolUse"}),
            fauxAssistantMessage("done"),
          ],
        ],
      ]),
    );
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "ship it" });
    await settled(h, thread);
    const open = fake.calls.find((c) => c.path === `/v1/threads/${thread}/pull-requests/open`)!;
    expect(open.body).toEqual({ head: "anastro/fix", title: "Fix it", body: "", draft: true });
    expect(open.headers.authorization).toBe(`Bearer token-${thread}`);
    const link = fake.calls.find((c) => c.path === `/v1/threads/${thread}/pull-requests`)!;
    expect(link.body).toEqual({ url: "https://github.com/acme/api/pull/7" });
    const guide = fake.calls.find((c) => c.path === `/v1/threads/${thread}/pull-requests/acme/api/40/guide`)!;
    expect(guide.method).toBe("PUT");
    expect(guide.body).toEqual({ summary: "Read the core first.", stops });
    expect(fake.calls.find((c) => c.path.endsWith("/40/comments"))?.body).toEqual({body:"Check this",path:"src/lib.rs",line:3,side:"RIGHT",head_sha:"abc"});
    expect(fake.calls.find((c) => c.path.endsWith("/acme/api/stack"))?.body).toEqual({numbers:[7,40]});
    const results = JSON.stringify((await log(h, thread)).filter((e) => e.kind === "pi.tool-result"));
    expect(results).toContain("opened acme/api#40: https://github.com/acme/api/pull/40");
    expect(results).toContain("linked acme/api#7: Linked");
    expect(results).toContain("wrote a guide of 1 stop for acme/api#40");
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
    const [stored] = await db.sql<{ status: string; waiting_on: string }[]>`select status, waiting_on from pi.threads where thread_id = ${thread}`;
    expect(stored).toEqual({ status: "waiting", waiting_on: "approval" });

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

  it("takes a decision sent to another sidecar, which forwards it to the holder", async () => {
    const thread = crypto.randomUUID();
    const fake = new FakeAnastrod();
    const box = { id: crypto.randomUUID(), name: "box", project: PROJECT, state: "running", thread };
    fake.machines.set(box.id, box);
    const script = new Map([
      [
        thread,
        [
          fauxAssistantMessage(fauxToolCall("bash", { machine: box.id, command: "rm -rf build" }), { stopReason: "toolUse" }),
          fauxAssistantMessage("cleaned"),
        ],
      ],
    ]);
    const a = host(fake, script);
    const b = host(fake, script);
    const viaA = new Commands(db.sql, a, 5_000);
    const viaB = new Commands(db.sql, b, 5_000);
    await viaA.start();
    await viaB.start();
    try {
      await a.create({ thread_id: thread, project_id: PROJECT, access: "supervised", message: "clean up" });
      const waiting = await until(async () => {
        const s = await a.state(thread);
        return s.status === "waiting" ? s : undefined;
      }, "an approval");
      const approval = waiting.pending_approvals[0]!;

      const decided = await viaB.dispatch({ op: "decide", thread, approval: approval.id, args: { decision: "approved", decided_by: "user:alice" } });
      expect(decided).toMatchObject({ id: approval.id, status: "approved", decidedBy: "user:alice" });
      await settled(a, thread);
      expect(fake.executions).toBe(1);
    } finally {
      await viaA.stop();
      await viaB.stop();
    }
  });

  it("takes an archived thread out of the archive, idle", async () => {
    const thread = crypto.randomUUID();
    const h = host(new FakeAnastrod(), new Map());
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full" });
    expect((await h.archive(thread)).status).toBe("archived");
    expect((await h.unarchive(thread)).status).toBe("idle");
    const [stored] = await db.sql<{ status: string }[]>`select status from pi.threads where thread_id = ${thread}`;
    expect(stored!.status).toBe("idle");
  });

  it("declines a pending approval when a person steers, with the message as the reason", async () => {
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
            fauxAssistantMessage("keeping build"),
          ],
        ],
      ]),
    );
    await h.create({ thread_id: thread, project_id: PROJECT, access: "supervised", message: "clean up" });
    const waiting = await until(async () => {
      const s = await h.state(thread);
      return s.status === "waiting" ? s : undefined;
    }, "an approval");
    await h.submit(thread, { message: "keep build, just clear dist", mode: "next_round", sent_by: "user:alice" });
    expect((await settled(h, thread)).status).toBe("idle");
    expect(fake.executions).toBe(0);
    const entries = await log(h, thread);
    expect(entries.map((e) => e.kind)).toEqual([
      "pi.user",
      "pi.assistant",
      "anastro.approval",
      "anastro.approval-decision",
      "pi.tool-result",
      "pi.user",
      "pi.assistant",
    ]);
    expect(entries[3]!.data).toEqual({
      id: waiting.pending_approvals[0]!.id,
      decision: "denied",
      by: "user:alice",
      reason: "keep build, just clear dist",
    });
    expect(JSON.stringify(entries[4])).toContain("They sent this instead: keep build, just clear dist");
    expect(JSON.stringify(entries[5]!.model)).toContain("keep build, just clear dist");
  });

  const QUESTIONS: JsonObject = {
    questions: [
      {
        header: "Database",
        question: "Which database should the service use?",
        options: [
          { label: "Postgres", description: "What the rest of the cluster runs" },
          { label: "SQLite", description: "A file next to the service" },
        ],
      },
      {
        header: "Features",
        question: "Which features should it ship with?",
        options: [{ label: "Search" }, { label: "Export" }, { label: "Sharing" }],
        multi_select: true,
      },
    ],
  };

  const asking = (h: Host, thread: string) =>
    until(async () => {
      const s = await h.state(thread);
      return s.status === "waiting" && s.pending_questions.length > 0 ? s : undefined;
    }, "a question");

  it("asks the person questions and hands their answers to the model, in full access too", async () => {
    const thread = crypto.randomUUID();
    const h = host(
      new FakeAnastrod(),
      new Map([[thread, [fauxAssistantMessage(fauxToolCall("user_ask", QUESTIONS), { stopReason: "toolUse" }), fauxAssistantMessage("on it")]]]),
    );
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "build the service" });
    const waiting = await asking(h, thread);
    const q = waiting.pending_questions[0]!;
    expect(q).toMatchObject({ status: "pending", questions: [{ header: "Database", multi_select: false }, { multi_select: true }] });
    expect(q.questions[0]!.options[0]).toEqual({ label: "Postgres", description: "What the rest of the cluster runs" });
    const [stored] = await db.sql<{ status: string; waiting_on: string }[]>`select status, waiting_on from pi.threads where thread_id = ${thread}`;
    expect(stored).toEqual({ status: "waiting", waiting_on: "question" });

    // Each question needs an answer, and one that takes one answer takes no more.
    await expect(h.answer(thread, q.id, { answers: [["Postgres"]], answered_by: "user:alice" })).rejects.toMatchObject({ status: 400 });
    await expect(
      h.answer(thread, q.id, { answers: [["Postgres", "SQLite"], ["Search"]], answered_by: "user:alice" }),
    ).rejects.toMatchObject({ status: 400 });
    await expect(h.answer(thread, q.id, { answers: [["  "], ["Search"]], answered_by: "user:alice" })).rejects.toMatchObject({ status: 400 });

    const answers = [["Postgres"], ["Search", "Only for admins"]];
    const answered = await h.answer(thread, q.id, { answers, answered_by: "user:alice" });
    expect(answered).toMatchObject({ status: "answered", answers, answeredBy: "user:alice" });
    await settled(h, thread);
    // It's answered once.
    await expect(h.answer(thread, q.id, { answers, answered_by: "user:alice" })).rejects.toMatchObject({ status: 409 });
    await expect(h.answer(thread, q.id, { dismiss: true, answered_by: "user:alice" })).rejects.toMatchObject({ status: 409 });
    await expect(h.answer(thread, "nope", { dismiss: true, answered_by: "user:alice" })).rejects.toMatchObject({ status: 409 });

    expect(await kinds(h, thread)).toEqual([
      "pi.user",
      "pi.assistant",
      "anastro.question",
      "anastro.question-answer",
      "pi.tool-result",
      "pi.assistant",
    ]);
    const result = JSON.stringify((await log(h, thread)).find((e) => e.kind === "pi.tool-result"));
    expect(result).toContain("Database: Which database should the service use?\\nAnswer: Postgres");
    expect(result).toContain("Answer: Search, Only for admins");
  });

  it("goes on without answers when the person dismisses the questions", async () => {
    const thread = crypto.randomUUID();
    const h = host(
      new FakeAnastrod(),
      new Map([[thread, [fauxAssistantMessage(fauxToolCall("user_ask", QUESTIONS), { stopReason: "toolUse" }), fauxAssistantMessage("guessing")]]]),
    );
    await h.create({ thread_id: thread, project_id: PROJECT, access: "supervised", message: "build the service" });
    const q = (await asking(h, thread)).pending_questions[0]!;
    expect(await h.answer(thread, q.id, { dismiss: true, answered_by: "user:alice" })).toMatchObject({ status: "dismissed" });
    await settled(h, thread);
    const result = (await log(h, thread)).find((e) => e.kind === "pi.tool-result")!;
    expect(JSON.stringify(result)).toContain("dismissed: user:alice closed the questions without answering");
    expect(JSON.stringify(result)).not.toContain('"isError":true');
  });

  it("keeps waiting on a question across a sidecar restart", async () => {
    const thread = crypto.randomUUID();
    const fake = new FakeAnastrod();
    const script = new Map([[thread, [fauxAssistantMessage(fauxToolCall("user_ask", QUESTIONS), { stopReason: "toolUse" })]]]);
    const a = host(fake, script);
    await a.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "build the service" });
    const q = (await asking(a, thread)).pending_questions[0]!;
    await a.stop();

    const b = host(fake, new Map([[thread, [fauxAssistantMessage("on it")]]]));
    b.startRecovery(200);
    const again = await asking(b, thread);
    expect(again.pending_questions.map((p) => p.id)).toEqual([q.id]);
    await b.answer(thread, q.id, { answers: [["SQLite"], ["Export"]], answered_by: "user:bob" });
    await settled(b, thread);
    const entries = await kinds(b, thread);
    expect(entries.filter((k) => k === "anastro.question")).toHaveLength(1);
    const result = (await log(b, thread)).find((e) => e.kind === "pi.tool-result")!;
    expect(JSON.stringify(result)).toContain("Answer: SQLite");
  }, 30_000);

  it("keeps a task list, and a fork sees it as of its entry", async () => {
    const thread = crypto.randomUUID();
    const script = new Map([
      [
        thread,
        [
          fauxAssistantMessage(
            fauxToolCall("todo_update", {
              explanation: "Started",
              steps: [
                { step: "Pin the clock", status: "completed" },
                { step: "Run it 100 times", status: "in_progress" },
              ],
            }),
            { stopReason: "toolUse" },
          ),
          fauxAssistantMessage("done"),
        ],
      ],
    ]);
    const h = host(new FakeAnastrod(), script);
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "fix the test" });
    const s = await until(async () => {
      const s = await h.state(thread);
      return s.status === "idle" && s.todos !== undefined ? s : undefined;
    }, "the run");
    expect(s.todos).toMatchObject({
      explanation: "Started",
      steps: [
        { step: "Pin the clock", status: "completed" },
        { step: "Run it 100 times", status: "in_progress" },
      ],
    });
    const results = (await log(h, thread)).filter((e) => e.kind === "pi.tool-result").map((e) => JSON.stringify(e));
    expect(results.some((r) => r.includes("Tasks updated: 1 of 2 complete."))).toBe(true);
    expect((await kinds(h, thread)).filter((k) => k === "anastro.todos")).toHaveLength(1);

    // A fork before the task list doesn't have it; one after does.
    const entries = (await log(h, thread)).map((e) => e as unknown as { id: number; kind: string });
    const first = entries.find((e) => e.kind === "pi.user")!;
    expect((await h.fork(thread, { at_entry: first.id, thread_id: crypto.randomUUID() })).todos).toBeUndefined();
    const todosEntry = entries.find((e) => e.kind === "anastro.todos")!;
    const forked = await h.fork(thread, { at_entry: todosEntry.id, thread_id: crypto.randomUUID() });
    expect(forked.todos?.steps).toHaveLength(2);
  });

  it("offers the thread's MCP tools and calls them through apid, with approval in supervised mode", async () => {
    const thread = crypto.randomUUID();
    const fake = new FakeAnastrod();
    fake.mcpTools = [
      {
        name: "mcp__linear__create_issue",
        server: "linear",
        tool: "create_issue",
        description: "Create an issue.",
        input_schema: { type: "object", properties: { title: { type: "string" } }, required: ["title"] },
      },
    ];
    fake.mcpCall = (server, tool, args) => ({
      content: [{ type: "text", text: `${server}/${tool}: ${(args as { title: string }).title}` }],
      structured_content: { id: "LIN-1" },
      is_error: false,
    });
    const h = host(
      fake,
      new Map([
        [
          thread,
          [
            fauxAssistantMessage(fauxToolCall("mcp__linear__create_issue", { title: "Flaky auth test" }), { stopReason: "toolUse" }),
            fauxAssistantMessage("filed"),
          ],
        ],
      ]),
    );
    await h.create({ thread_id: thread, project_id: PROJECT, access: "supervised", message: "file it" });
    const waiting = await until(async () => {
      const s = await h.state(thread);
      return s.status === "waiting" ? s : undefined;
    }, "an approval");
    const approval = waiting.pending_approvals[0]!;
    expect(approval).toMatchObject({ tool: "mcp__linear__create_issue", summary: 'linear: create_issue {"title":"Flaky auth test"}' });
    expect(fake.calls.some((c) => c.path.endsWith("/mcp/call"))).toBe(false);
    await h.decide(thread, approval.id, { decision: "approved", decided_by: "user:alice" });
    await settled(h, thread);
    const call = fake.calls.find((c) => c.path === `/v1/threads/${thread}/mcp/call`)!;
    expect(call.body).toEqual({ server: "linear", tool: "create_issue", arguments: { title: "Flaky auth test" } });
    expect(call.headers.authorization).toBe(`Bearer token-${thread}`);
    const result = (await log(h, thread)).find((e) => e.kind === "pi.tool-result")!;
    expect(JSON.stringify(result)).toContain("linear/create_issue: Flaky auth test");
    expect(JSON.stringify(result)).toContain('"server":"linear"');
  });

  it("tells the agent which MCP servers its user hasn't connected", async () => {
    const thread = crypto.randomUUID();
    const fake = new FakeAnastrod();
    fake.mcpUnavailable = () => [{ server: "linear", reason: "linear needs your authorization: connect it in Settings → MCP servers" }];
    let prompt = "";
    const h = host(
      fake,
      new Map([
        [
          thread,
          [
            (context) => {
              prompt = JSON.stringify(context.messages);
              return fauxAssistantMessage("connect linear first");
            },
          ],
        ],
      ]),
    );
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "file it in linear" });
    await settled(h, thread);
    expect(prompt).toContain("- linear: linear needs your authorization: connect it in Settings → MCP servers");
    expect(prompt).toContain("tell the user to connect it in Settings → MCP servers");
  });

  it("lets an always-allow rule for an MCP tool skip the approval", async () => {
    const thread = crypto.randomUUID();
    const fake = new FakeAnastrod();
    fake.mcpTools = [{ name: "mcp__fake__echo", server: "fake", tool: "echo", input_schema: { type: "object" } }];
    const h = host(
      fake,
      new Map([
        [thread, [fauxAssistantMessage(fauxToolCall("mcp__fake__echo", {}), { stopReason: "toolUse" }), fauxAssistantMessage("ok")]],
      ]),
      { allowRules: async () => [{ tool: "mcp__fake__echo", pattern: "", kind: "tool" }] },
    );
    await h.create({ thread_id: thread, project_id: PROJECT, access: "supervised", message: "echo" });
    await settled(h, thread);
    expect(fake.calls.filter((c) => c.path.endsWith("/mcp/call"))).toHaveLength(1);
    expect(await kinds(h, thread)).toEqual(["pi.user", "pi.assistant", "pi.tool-result", "pi.assistant"]);
  });

  it("does not let a remembered shell glob authorize an appended command", async () => {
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
            fauxAssistantMessage(fauxToolCall("bash", { machine: box.id, command: "ls src/*" }), { stopReason: "toolUse" }),
            fauxAssistantMessage(fauxToolCall("bash", { machine: box.id, command: "ls src/*; touch owned" }), {
              stopReason: "toolUse",
            }),
            fauxAssistantMessage("done"),
          ],
        ],
      ]),
      { allowRules: async () => [{ tool: "bash", pattern: "ls src/*", kind: "exact" }] },
    );

    await h.create({ thread_id: thread, project_id: PROJECT, access: "supervised", message: "list sources" });
    const waiting = await until(async () => {
      const state = await h.state(thread);
      return state.status === "waiting" ? state : undefined;
    }, "the appended command approval");

    expect(fake.executions).toBe(1);
    expect(waiting.pending_approvals[0]?.args.command).toBe("ls src/*; touch owned");
    await h.decide(thread, waiting.pending_approvals[0]!.id, { decision: "denied", decided_by: "user:alice" });
    await settled(h, thread);
    expect(fake.executions).toBe(1);
  });

  it("switches access mode, and the next tool call goes by it", async () => {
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
            fauxAssistantMessage(fauxToolCall("bash", { machine: box.id, command: "make" }), { stopReason: "toolUse" }),
            fauxAssistantMessage(fauxToolCall("bash", { machine: box.id, command: "make install" }), { stopReason: "toolUse" }),
            fauxAssistantMessage("installed"),
          ],
        ],
      ]),
    );
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full" });
    expect((await h.setAccess(thread, "supervised")).status).toBe("idle");
    const [stored] = await db.sql<{ access: string }[]>`select access from pi.threads where thread_id = ${thread}`;
    expect(stored!.access).toBe("supervised");
    await h.submit(thread, { message: "build and install", mode: "queue" });
    const waiting = await until(async () => {
      const s = await h.state(thread);
      return s.status === "waiting" ? s : undefined;
    }, "an approval");
    expect(fake.executions).toBe(0);
    // The call already waiting still waits for its decision; the next one doesn't ask.
    expect((await h.setAccess(thread, "full")).pending_approvals).toHaveLength(1);
    await h.decide(thread, waiting.pending_approvals[0]!.id, { decision: "approved", decided_by: "user:alice" });
    await settled(h, thread);
    expect(fake.executions).toBe(2);
    expect((await kinds(h, thread)).filter((k) => k === "anastro.approval")).toHaveLength(1);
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

  it("starts a new context with the message after a clear, which can be undone until then", async () => {
    const thread = crypto.randomUUID();
    const seen: string[][] = [];
    const answer = (text: string): FauxResponseStep => (ctx) => {
      seen.push(ctx.messages.filter((m) => m.role === "user").map((m) => (typeof m.content === "string" ? m.content : JSON.stringify(m.content))));
      return fauxAssistantMessage(text);
    };
    const h = host(new FakeAnastrod(), new Map([[thread, [answer("one"), answer("two"), answer("three")]]]));
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full" });
    await expect(h.clear(thread)).rejects.toMatchObject({ status: 409 });
    await h.submit(thread, { message: "first", mode: "queue" });
    await until(async () => ((await kinds(h, thread)).length === 2 ? true : undefined), "the first answer");
    await settled(h, thread);

    expect((await h.clear(thread)).clear_pending).toBe(true);
    expect((await h.state(thread)).clear_pending).toBe(true);
    expect((await h.undoClear(thread)).clear_pending).toBe(false);
    await expect(h.undoClear(thread)).rejects.toMatchObject({ status: 409 });
    await h.submit(thread, { message: "second", mode: "queue" });
    await until(async () => ((await kinds(h, thread)).length === 4 ? true : undefined), "the second answer");
    await settled(h, thread);
    expect(seen[1]).toHaveLength(2);

    await h.clear(thread);
    await h.submit(thread, { message: "third", mode: "queue" });
    await until(async () => ((await kinds(h, thread)).length === 7 ? true : undefined), "the answer in the new context");
    const after = await settled(h, thread);
    expect(after.clear_pending).toBe(false);
    expect((await kinds(h, thread)).slice(-3)).toEqual(["pi.reset", "pi.user", "pi.assistant"]);
    expect(seen[2]).toEqual([expect.stringContaining("third")]);
    await expect(h.undoClear(thread)).rejects.toMatchObject({ status: 409 });
  });

  it("refuses a clear while the thread works", async () => {
    const thread = crypto.randomUUID();
    const fake = new FakeAnastrod();
    const box = { id: crypto.randomUUID(), name: "box", project: PROJECT, state: "running", thread };
    fake.machines.set(box.id, box);
    const h = host(
      fake,
      new Map([[thread, [fauxAssistantMessage(fauxToolCall("bash", { machine: box.id, command: "make" }), { stopReason: "toolUse" }), fauxAssistantMessage("built")]]]),
    );
    await h.create({ thread_id: thread, project_id: PROJECT, access: "supervised", message: "build" });
    await until(async () => ((await h.state(thread)).status === "waiting" ? true : undefined), "an approval");
    await expect(h.clear(thread)).rejects.toMatchObject({ status: 409 });
    expect((await h.state(thread)).clear_pending).toBe(false);
  });

  it("forks a side chat at the latest stable point while the parent waits on a tool call", async () => {
    const thread = crypto.randomUUID();
    const side = crypto.randomUUID();
    const fake = new FakeAnastrod();
    const box = { id: crypto.randomUUID(), name: "box", project: PROJECT, state: "running", thread };
    fake.machines.set(box.id, box);
    const h = host(
      fake,
      new Map([
        [thread, [fauxAssistantMessage(fauxToolCall("bash", { machine: box.id, command: "make" }), { stopReason: "toolUse" }), fauxAssistantMessage("built")]],
        [side, [fauxAssistantMessage("it builds the project")]],
      ]),
    );
    await h.create({ thread_id: thread, project_id: PROJECT, access: "supervised", message: "build it" });
    await until(async () => ((await h.state(thread)).status === "waiting" ? true : undefined), "an approval");
    const all = (await h.entries(thread, { limit: 50 })).entries.map((e) => e.entry);
    const call = all.find((e) => e.kind === "pi.assistant")!;
    const before = Math.max(...all.filter((e) => e.id < call.id).map((e) => e.id));

    // The answer that called `bash` has no result yet: the fork stops before it.
    const forked = await h.fork(thread, { thread_id: side });
    expect(forked.at_entry).toBe(before);
    expect((await h.fork(thread, { thread_id: side })).at_entry).toBe(before);
    await h.submit(side, { message: "what does make do here?", mode: "queue" });
    await until(async () => ((await kinds(h, side)).length === 3 ? true : undefined), "the side chat's answer");
    expect(await kinds(h, side)).toEqual(["pi.user", "pi.user", "pi.assistant"]);
    expect((await h.state(thread)).status).toBe("waiting");
    const [stored] = await db.sql<{ access: string }[]>`select access from pi.threads where thread_id = ${side}`;
    expect(stored!.access).toBe("supervised");
  });

  it("deletes a thread without breaking its fork, and the session with its last thread", async () => {
    const thread = crypto.randomUUID();
    const child = crypto.randomUUID();
    const h = host(
      new FakeAnastrod(),
      new Map([
        [thread, [fauxAssistantMessage("parent answer")]],
        [child, [fauxAssistantMessage("child answer"), fauxAssistantMessage("after the parent went")]],
      ]),
    );
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "start" });
    await settled(h, thread);
    const [user] = await log(h, thread);
    const { session_id: session } = await h.fork(thread, { at_entry: user!.id, thread_id: child });
    await h.submit(child, { message: "branch off", mode: "queue" });
    await until(async () => ((await kinds(h, child)).length === 3 ? true : undefined), "the child's answer");
    await settled(h, child);

    await h.delete(thread);
    await expect(h.state(thread)).rejects.toMatchObject({ status: 404 });
    // The fork still reads the entries it shares with the deleted thread, and goes on.
    expect(await kinds(h, child)).toEqual(["pi.user", "pi.user", "pi.assistant"]);
    await h.submit(child, { message: "still here", mode: "queue" });
    await until(async () => ((await kinds(h, child)).length === 5 ? true : undefined), "the child's next answer");
    await settled(h, child);
    // Again is a no-op.
    await h.delete(thread);

    await h.delete(child);
    await expect(h.state(child)).rejects.toMatchObject({ status: 404 });
    const left = await db.sql`
      select 1 from pi.sessions where id = ${session}
      union all select 1 from pi.entries where session_id = ${session}`;
    expect(left.length).toBe(0);
  });

  it("pauses running work on access revocation and refuses new input until takeover", async () => {
    const thread=crypto.randomUUID(), user=crypto.randomUUID(), org=crypto.randomUUID(), project=crypto.randomUUID();
    await db.sql`insert into auth.users(id,name) values(${user},${`u-${user}`})`;
    await db.sql`insert into auth.orgs(id,name) values(${org},${org})`;
    await db.sql`insert into auth.projects(id,org_id,name) values(${project},${org},'revocation')`;
    await db.sql`insert into auth.project_members(project_id,user_id,role) values(${project},${user},'editor')`;
    await db.sql`insert into threads.threads(id,project_id,acting_as,created_by,access) values(${thread},${project},${user},${user},'full')`;
    const fake=new FakeAnastrod();
    const box={id:crypto.randomUUID(),name:"box",project,state:"running",thread};fake.machines.set(box.id,box);
    let started!:()=>void, cancelled!:()=>void;
    const running=new Promise<void>(r=>{started=r}), aborted=new Promise<void>(r=>{cancelled=r});
    fake.bash=(_cmd,signal)=>new Promise((_resolve,reject)=>{started();signal?.addEventListener("abort",()=>{cancelled();reject(new Error("access revoked"));});});
    const h=host(fake,new Map([[thread,[fauxAssistantMessage(fauxToolCall("bash",{machine:box.id,command:"sleep 1000"}),{stopReason:"toolUse"})]]]));
    await h.create({thread_id:thread,project_id:project,access:"full",message:"go"});await running;
    await db.sql`update auth.project_members set role='viewer' where project_id=${project} and user_id=${user}`;
    await h.pauseRevoked();await aborted;
    expect((await h.state(thread)).run_failure).toContain("access was revoked");
    await expect(h.submit(thread,{message:"continue",mode:"queue"})).rejects.toThrow("thread paused");
  });

  it("stops a thread's work when it's deleted", async () => {
    const thread = crypto.randomUUID();
    const fake = new FakeAnastrod();
    const box = { id: crypto.randomUUID(), name: "box", project: PROJECT, state: "running", thread };
    fake.machines.set(box.id, box);
    let started!: () => void;
    const running = new Promise<void>((r) => (started = r));
    let aborted = false;
    fake.bash = (_cmd, signal) =>
      new Promise((_resolve, reject) => {
        started();
        signal?.addEventListener("abort", () => {
          aborted = true;
          reject(new Error("aborted"));
        });
      });
    const h = host(
      fake,
      new Map([[thread, [fauxAssistantMessage(fauxToolCall("bash", { machine: box.id, command: "sleep 1000" }), { stopReason: "toolUse" })]]]),
    );
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "go" });
    await running;
    await h.delete(thread);
    await until(async () => (aborted ? true : undefined), "the command to be aborted");
    const rows = await db.sql`select 1 from pi.threads where thread_id = ${thread}`;
    expect(rows.length).toBe(0);
  });

  it("records a person's action on a machine for the agent's next turn, without starting a run", async () => {
    const thread = crypto.randomUUID();
    let seen = "";
    const h = host(new FakeAnastrod(), new Map(), {
      provider: (t, model) => {
        const faux = fauxProvider({ provider: providerId(t), models: [{ id: model }] });
        faux.setResponses([
          fauxAssistantMessage("hello"),
          (context) => {
            seen = JSON.stringify(context.messages);
            return fauxAssistantMessage("noted");
          },
        ]);
        return faux.provider;
      },
    });
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "hi" });
    await settled(h, thread);
    const data = { action: "saved", machine: { id: "m1", name: "box" }, path: "src/a.ts" };
    const text = "frank saved src/a.ts in machine box.";
    const first = await h.activity(thread, { text, data, request_id: "r1" });
    expect((await h.activity(thread, { text, data, request_id: "r1" })).submission_id).toBe(first.submission_id);
    expect((await h.state(thread)).status).toBe("idle");
    const logged = await log(h, thread);
    expect(logged.map((e) => e.kind)).toEqual(["pi.user", "pi.assistant", "anastro.activity", "anastro.activity-told"]);
    expect(logged[2]!.data).toMatchObject({ ...data, text });
    expect(typeof (logged[2]!.data as { at: unknown }).at).toBe("number");
    expect(logged[2]!.model).toBeUndefined();
    expect(first.at).toBe(logged[2]!.id);
    expect(first.conversation_id).toBe((await h.state(thread)).conversation_id);

    await h.submit(thread, { message: "carry on", mode: "queue" });
    await until(async () => ((await kinds(h, thread)).length === 6 ? true : undefined), "the next answer");
    expect(seen).toContain(`<activity>${text}</activity>`);
    expect(seen.split(text).length).toBe(2);
  });

  it("shows a person's action at once while the thread works, and tells the agent at the turn's end", async () => {
    const thread = crypto.randomUUID();
    const fake = new FakeAnastrod();
    const box = { id: crypto.randomUUID(), name: "box", project: PROJECT, state: "running", thread };
    fake.machines.set(box.id, box);
    let started!: () => void;
    const running = new Promise<void>((r) => (started = r));
    let finish!: () => void;
    fake.bash = () =>
      new Promise((resolve) => {
        started();
        finish = () => resolve({ exit_code: 0, output: "ok" });
      });
    const h = host(
      fake,
      new Map([
        [
          thread,
          [fauxAssistantMessage(fauxToolCall("bash", { machine: box.id, command: "make" }), { stopReason: "toolUse" }), fauxAssistantMessage("done")],
        ],
      ]),
    );
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "go" });
    await running;
    const recorded = await h.activity(thread, { text: "frank ran ls in machine box.", data: { action: "ran" }, request_id: "r2" });
    // The log shows it at once, where the change happened; the agent is told at the turn's end.
    const now = await log(h, thread);
    expect(now.find((e) => e.kind === "anastro.activity")?.id).toBe(recorded.at);
    expect(now.map((e) => e.kind)).not.toContain("anastro.activity-told");
    finish();
    await settled(h, thread);
    const logged = await log(h, thread);
    const result = logged.findIndex((e) => e.kind === "pi.tool-result");
    expect(logged.findIndex((e) => e.kind === "anastro.activity")).toBeLessThan(result);
    expect(logged.findIndex((e) => e.kind === "anastro.activity-told")).toBeGreaterThan(result);
  });

  it("hands work to sub-agents on another provider's model, and waits for their answers", async () => {
    const thread = crypto.randomUUID();
    const fake = new FakeAnastrod();
    let spawned = "";
    const h = host(
      fake,
      new Map([
        [
          thread,
          [
            fauxAssistantMessage(fauxToolCall("agent_models", {}), { stopReason: "toolUse" }),
            fauxAssistantMessage(fauxToolCall("agent_spawn", { task: "Port the parser to Go", model: "gpt-5-codex", machines: "none" }), {
              stopReason: "toolUse",
            }),
            (context) => {
              const last = JSON.stringify(context.messages.at(-1));
              spawned = /id ([0-9a-f-]{36})/.exec(last)![1]!;
              fake.answers.set(spawned, "Ported: 41 tests pass.");
              return fauxAssistantMessage(fauxToolCall("agent_wait", { ids: [spawned], timeout_secs: 30 }), { stopReason: "toolUse" });
            },
            fauxAssistantMessage("done"),
          ],
        ],
      ]),
    );
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "port it" });
    await settled(h, thread);
    const results = (await log(h, thread)).filter((e) => e.kind === "pi.tool-result").map((e) => JSON.stringify(e.model));
    expect(results[0]).toContain("gpt-5-codex (openai");
    expect(results[1]).toContain("on gpt-5-codex: running");
    expect(results[2]).toContain("on gpt-5-codex: done");
    expect(results[2]).toContain("Ported: 41 tests pass.");
    const spawn = fake.calls.find((c) => c.method === "POST" && c.path === `/v1/threads/${thread}/subagents`)!;
    expect(spawn.body).toEqual({ task: "Port the parser to Go", model: "gpt-5-codex", machines: "none" });
    expect(spawn.headers["idempotency-key"]).toMatch(new RegExp(`^${thread}/\\d+$`));
    expect(spawn.headers.authorization).toBe(`Bearer token-${thread}`);
  });

  it("reads the project's notes only once its people let agents", async () => {
    const thread = crypto.randomUUID();
    const fake = new FakeAnastrod();
    fake.notes.text = "# Plan\n\n- [ ] ship it\n";
    const h = host(
      fake,
      new Map([
        [
          thread,
          [
            fauxAssistantMessage(fauxToolCall("project_notes", {}), { stopReason: "toolUse" }),
            (context) => {
              fake.notes.agent_access = true;
              void context;
              return fauxAssistantMessage(fauxToolCall("project_notes", {}), { stopReason: "toolUse" });
            },
            fauxAssistantMessage("done"),
          ],
        ],
      ]),
    );
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "what's the plan?" });
    await settled(h, thread);
    const results = (await log(h, thread)).filter((e) => e.kind === "pi.tool-result").map((e) => JSON.stringify(e.model));
    expect(results[0]).toContain("off for agents");
    expect(results[1]).toContain("last edited by frank");
    expect(results[1]).toContain("- [ ] ship it");
    expect(fake.calls.find((c) => c.path === `/v1/projects/${PROJECT}/notes`)!.headers.authorization).toBe(`Bearer token-${thread}`);
  });

  it("tells the agent when the notes are off or empty, so it needn't call for them", async () => {
    const prompts: Record<string, string> = {};
    for (const [name, notes] of [
      ["off", { text: "# Plan", agent_access: false }],
      ["empty", { text: "  \n", agent_access: true }],
      ["some", { text: "# Plan", agent_access: true }],
    ] as const) {
      const thread = crypto.randomUUID();
      const fake = new FakeAnastrod();
      fake.notes = { ...notes };
      const h = host(fake, new Map([[thread, [(context) => {
        prompts[name] = JSON.stringify(context.messages);
        return fauxAssistantMessage("done");
      }]]]));
      await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "hi" });
      await settled(h, thread);
    }
    expect(prompts.off).toContain("notes are off for agents, so don't call project_notes");
    expect(prompts.empty).toContain("notes are empty, so there's no need to call project_notes");
    expect(prompts.some).not.toContain("call project_notes");
  });

  it("describes the project's boards, and runs them through apid, asking first to move a card", async () => {
    const thread = crypto.randomUUID();
    const fake = new FakeAnastrod();
    const card = crypto.randomUUID();
    fake.boards = [
      {
        id: crypto.randomUUID(),
        name: "Release",
        columns: [
          { id: "c1", name: "Backlog", position: 0, cards: 1 },
          { id: "c2", name: "Build", position: 1, cards: 0, step: { prompt: "Build it.", advance: "when_done" } },
        ],
      },
    ];
    fake.cards = [{ id: card, column: "c1", position: 0, title: "Dark mode", description: "", pull_requests: [], created_at: "2026-11-17T00:00:00Z", updated_at: "2026-11-17T00:00:00Z" }];
    let prompt = "";
    const h = host(
      fake,
      new Map([
        [
          thread,
          [
            (context) => {
              prompt = JSON.stringify(context.messages);
              return fauxAssistantMessage(fauxToolCall("board_get", { board: "Release" }), { stopReason: "toolUse" });
            },
            fauxAssistantMessage(fauxToolCall("board_add", { board: "Release", title: "Write the docs" }), { stopReason: "toolUse" }),
            fauxAssistantMessage(fauxToolCall("board_move", { card, column: "Build" }), { stopReason: "toolUse" }),
            fauxAssistantMessage(fauxToolCall("board_step_done", { summary: "Filed and moved." }), { stopReason: "toolUse" }),
            fauxAssistantMessage("done"),
          ],
        ],
      ]),
    );
    await h.create({ thread_id: thread, project_id: PROJECT, access: "supervised", message: "plan the release" });
    // Filing a draft doesn't ask; moving does.
    const waiting = await until(async () => {
      const s = await h.state(thread);
      return s.status === "waiting" ? s : undefined;
    }, "an approval");
    expect(waiting.pending_approvals[0]).toMatchObject({ tool: "board_move", summary: `move card ${card} to Build` });
    expect(fake.calls.some((c) => c.path === `/v1/threads/${thread}/board/cards` && c.method === "POST")).toBe(true);
    expect(fake.calls.some((c) => c.path.endsWith("/move"))).toBe(false);
    await h.decide(thread, waiting.pending_approvals[0]!.id, { decision: "approved", decided_by: "user:alice" });
    await settled(h, thread);
    expect(prompt).toContain("This project has boards");
    expect(prompt).toContain("Release (Backlog → Build*)");
    const move = fake.calls.find((c) => c.path === `/v1/threads/${thread}/board/cards/${card}/move`)!;
    expect(move.body).toEqual({ column: "Build" });
    expect(move.headers.authorization).toBe(`Bearer token-${thread}`);
    expect(fake.calls.find((c) => c.path.endsWith("/board/step-done"))!.body).toEqual({ summary: "Filed and moved.", verdict: "done" });
    const results = (await log(h, thread)).filter((e) => e.kind === "pi.tool-result").map((e) => JSON.stringify(e.model));
    expect(results[0]).toContain(`- ${card} Dark mode (draft)`);
    expect(results[1]).toContain("filed: ");
  });

  it("leaves boards out of the prompt while the project's boards are off", async () => {
    const thread = crypto.randomUUID();
    const fake = new FakeAnastrod();
    let prompt = "";
    const h = host(fake, new Map([[thread, [(context) => {
      prompt = JSON.stringify(context.messages);
      return fauxAssistantMessage(fauxToolCall("board_list", {}), { stopReason: "toolUse" });
    }, fauxAssistantMessage("done")]]]));
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "hi" });
    await settled(h, thread);
    expect(prompt).not.toContain("This project has boards");
    const result = (await log(h, thread)).find((e) => e.kind === "pi.tool-result")!;
    expect(JSON.stringify(result.model)).toContain("boards are off for this project");
  });

  it("streams a running command's output to whoever watches the thread, as it comes", async () => {
    const thread = crypto.randomUUID();
    const fake = new FakeAnastrod();
    const box = { id: crypto.randomUUID(), name: "box", project: PROJECT, state: "running", thread };
    fake.machines.set(box.id, box);
    let release!: () => void;
    const held = new Promise<void>((r) => (release = r));
    let midway!: () => void;
    const reached = new Promise<void>((r) => (midway = r));
    fake.between = async () => {
      midway();
      await held;
    };
    fake.bash = async () => ({ exit_code: 0, output: "unpacking nixpkgs...\ngo version go1.26\n", chunks: ["unpacking nixpkgs...\n", "go version go1.26\n"] });
    const h = host(
      fake,
      new Map([
        [
          thread,
          [fauxAssistantMessage(fauxToolCall("bash", { machine: box.id, command: "nix profile add nixpkgs#go && go version" }), { stopReason: "toolUse" }), fauxAssistantMessage("done")],
        ],
      ]),
    );
    const outputs: string[] = [];
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full" });
    const stop = await h.subscribe(thread, (e) => {
      if (e.type !== "live") return;
      for (const t of (e.data.live as { tools?: { output?: string }[] }).tools ?? []) if (t.output) outputs.push(t.output);
    });
    await h.submit(thread, { message: "install go", mode: "queue" });
    await reached;
    // The command is still running: its first line is out already.
    await until(async () => (outputs.some((o) => o.includes("unpacking nixpkgs...")) ? true : undefined), "the first line, live");
    expect(outputs.some((o) => o.includes("go version"))).toBe(false);
    release();
    await settled(h, thread);
    stop();
    const result = (await log(h, thread)).find((e) => e.kind === "pi.tool-result")!;
    // What the model reads: the output once, as before.
    const read = (result.model as unknown as { content: { text: string }[] }[])[0]!.content[0]!.text;
    expect(read).toBe("unpacking nixpkgs...\ngo version go1.26\n\n[exit 0]");
  });

  it("gives the model a message's attachments, and keeps them in the log", async () => {
    const thread = crypto.randomUUID();
    let seen: unknown;
    const h = host(new FakeAnastrod(), new Map(), {
      provider: (t, model) => {
        const faux = fauxProvider({ provider: providerId(t), models: [{ id: model }] });
        faux.setResponses([
          (context) => {
            seen = context.messages.at(-1);
            return fauxAssistantMessage("a red square");
          },
        ]);
        return faux.provider;
      },
    });
    const notes = Buffer.from("line one\n```js\nx\n```\n").toString("base64");
    await h.create({
      thread_id: thread,
      project_id: PROJECT,
      access: "full",
      message: "what is this?",
      attachments: [
        { name: "square.png", media_type: "image/png", data: "iVBORw0KGgo=" },
        { name: "notes.md", media_type: "text/markdown", data: notes },
      ],
    });
    await settled(h, thread);
    const expected = [
      { type: "text", text: "what is this?" },
      { type: "text", text: "notes.md\n````\nline one\n```js\nx\n```\n````" },
      { type: "image", data: "iVBORw0KGgo=", mimeType: "image/png" },
    ];
    expect((seen as { content: unknown }).content).toEqual(expected);
    const [user] = await log(h, thread);
    expect(user!.kind).toBe("pi.user");
    expect((user!.model as unknown as { content: unknown }[])[0]!.content).toEqual(expected);
  });

  it("hands active context to another model when apid requests it, keeping the old log", async () => {
    const thread = crypto.randomUUID();
    const prompts: string[] = [];
    const h = host(new FakeAnastrod(), new Map(), {
      provider: (t, model) => {
        const faux = fauxProvider({ provider: providerId(t), models: [{ id: model }] });
        faux.setResponses([(ctx) => {
          prompts.push(JSON.stringify(ctx.messages));
          return fauxAssistantMessage(model === "test-model" ? "Found the broken parser" : "Fixed it");
        }]);
        return faux.provider;
      },
    });
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "Fix login" });
    await settled(h, thread);
    await h.submit(thread, { message: "continue", mode: "queue", model: "other-model", handoff: true });
    await until(async () => prompts.length === 2 ? true : undefined, "the new model's request");
    await settled(h, thread);
    expect(prompts[1]).toContain("Context handoff");
    expect(prompts[1]).toContain("Fix login");
    expect(prompts[1]).toContain("Found the broken parser");
    expect(prompts[1]).toContain("continue");
    expect((await kinds(h, thread)).filter((k) => k === "pi.reset")).toHaveLength(1);
    expect((await log(h, thread)).filter((e) => e.kind === "pi.assistant")).toHaveLength(2);
    // /clear takes precedence and doesn't carry the earlier conversation.
    await h.clear(thread);
    await h.submit(thread, { message: "new task", mode: "queue", model: "third-model", handoff: true });
    await until(async () => prompts.length === 3 ? true : undefined, "the cleared request");
    expect(prompts[2]).not.toContain("Fix login");
  });

  it.each(["steer", "promote"] as const)("restarts a provider-changing %s after graceful cancellation and preserves older queued messages", async (mode) => {
    const thread = crypto.randomUUID();
    const fake = new FakeAnastrod();
    const box = { id: crypto.randomUUID(), name: "box", project: PROJECT, state: "running", thread };
    fake.machines.set(box.id, box);
    let started!: () => void;
    const running = new Promise<void>((resolve) => { started = resolve; });
    let aborted = false;
    fake.bash = (_cmd, signal) => new Promise((_resolve, reject) => {
      started();
      signal?.addEventListener("abort", () => { aborted = true; reject(new Error("interrupted for handoff")); });
    });
    const prompts: { model: string; text: string }[] = [];
    const providers = new Map<string, ReturnType<typeof fauxProvider>>();
    const h = host(fake, new Map(), {
      provider: (t, model) => {
        let faux = providers.get(model);
        if (!faux) {
          faux = fauxProvider({ provider: providerId(t), models: [{ id: model }] });
          faux.setResponses(model === "test-model" ? [
            fauxAssistantMessage(fauxToolCall("bash", { machine: box.id, command: "long task" }), { stopReason: "toolUse" }),
            (ctx) => { prompts.push({ model, text: JSON.stringify(ctx.messages) }); return fauxAssistantMessage("queued work done"); },
          ] : [(ctx) => {
            expect(aborted).toBe(true);
            prompts.push({ model, text: JSON.stringify(ctx.messages) });
            return fauxAssistantMessage("replacement work done");
          }]);
          providers.set(model, faux);
        }
        return faux.provider;
      },
    });
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "original task" });
    await running;
    await h.submit(thread, { message: "older follow-up", mode: "queue", model: "test-model", handoff: true });
    const request = { message: "switch providers now", mode: "next_round" as const, model: "replacement", handoff: true, request_id: "switch" };
    const sent = mode === "steer" ? await h.submit(thread, request) : await h.steerQueued(thread,
      (await h.submit(thread, { ...request, mode: "queue" })).submission_id);
    await until(async () => prompts.length === 2 ? true : undefined, "both replacement and queued answers");
    await settled(h, thread);
    expect(prompts.map((p) => p.model)).toEqual(["replacement", "test-model"]);
    expect(prompts[0]!.text).toContain("Context handoff");
    expect(prompts[0]!.text).toContain("original task");
    expect(prompts[0]!.text).toContain("switch providers now");
    expect(prompts[0]!.text).not.toContain("older follow-up");
    expect(prompts[1]!.text).toContain("older follow-up");
    expect(fake.executions).toBe(1);
    expect((await h.state(thread)).queued).toHaveLength(0);
    if (mode === "steer") expect(await h.submit(thread, request)).toEqual(sent);
    expect(prompts).toHaveLength(2);
  });

  it("applies each queued model at its own turn boundary, carrying the completed tool output", async () => {
    const thread = crypto.randomUUID();
    const fake = new FakeAnastrod();
    const box = { id: crypto.randomUUID(), name: "box", project: PROJECT, state: "running", thread };
    fake.machines.set(box.id, box);
    let finish!: () => void;
    let started!: () => void;
    const running = new Promise<void>((resolve) => { started = resolve; });
    let aborted = false;
    fake.bash = (_cmd, signal) => new Promise((resolve) => {
      let finished = false;
      signal?.addEventListener("abort", () => { if (!finished) aborted = true; });
      finish = () => { finished = true; resolve({ exit_code: 0, output: "important final tool output" }); };
      started();
    });
    const prompts: { model: string; text: string }[] = [];
    const providers = new Map<string, ReturnType<typeof fauxProvider>>();
    const h = host(fake, new Map(), {
      provider: (t, model) => {
        let faux = providers.get(model);
        if (!faux) {
          faux = fauxProvider({ provider: providerId(t), models: [{ id: model }] });
          const answer = (text: string): FauxResponseStep => (ctx) => {
            prompts.push({ model, text: JSON.stringify(ctx.messages) });
            return fauxAssistantMessage(text);
          };
          faux.setResponses(model === "test-model" ? [
            fauxAssistantMessage(fauxToolCall("bash", { machine: box.id, command: "long task" }), { stopReason: "toolUse" }),
            answer("original run completed"), answer("back on original model"),
          ] : [answer("queued replacement completed")]);
          providers.set(model, faux);
        }
        return faux.provider;
      },
    });
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "original task" });
    await running;
    await h.submit(thread, { message: "queued replacement", mode: "queue", model: "replacement", handoff: true });
    await h.submit(thread, { message: "queued original", mode: "queue", model: "test-model", handoff: true });
    const [before] = await db.sql<{ model: string }[]>`select model from pi.threads where thread_id = ${thread}`;
    expect(before!.model).toBe("test-model");
    expect(prompts).toHaveLength(0);
    expect(aborted).toBe(false);
    finish();
    await until(async () => prompts.length === 3 ? true : undefined, "the original run and both queued selections");
    await settled(h, thread);
    expect(prompts.map((p) => p.model)).toEqual(["test-model", "replacement", "test-model"]);
    expect(prompts[1]!.text).toContain("important final tool output");
    expect(prompts[1]!.text).toContain("original run completed");
    expect(prompts[1]!.text).toContain("Context handoff");
    expect(prompts[1]!.text).toContain("queued replacement");
    expect(prompts[1]!.text).not.toContain("queued original");
    expect(prompts[2]!.text).toContain("queued replacement completed");
    expect(prompts[2]!.text).toContain("queued original");
    expect(aborted).toBe(false);
  });

  it("changes models within one account on the next round without interrupting its tools", async () => {
    const thread = crypto.randomUUID();
    const fake = new FakeAnastrod();
    const box = { id: crypto.randomUUID(), name: "box", project: PROJECT, state: "running", thread };
    fake.machines.set(box.id, box);
    let finish!: () => void;
    let started!: () => void;
    const running = new Promise<void>((resolve) => { started = resolve; });
    let interrupted = false;
    fake.bash = (_cmd, signal) => new Promise((resolve) => {
      let finished = false;
      signal?.addEventListener("abort", () => { if (!finished) interrupted = true; });
      finish = () => { finished = true; resolve({ exit_code: 0, output: "model-switch result" }); };
      started();
    });
    let prompt = "";
    const h = host(fake, new Map(), {
      provider: (t, model) => {
        const faux = fauxProvider({ provider: providerId(t), models: [{ id: model }] });
        faux.setResponses(model === "test-model" ? [
          fauxAssistantMessage(fauxToolCall("bash", { machine: box.id, command: "long task" }), { stopReason: "toolUse" }),
        ] : [(ctx) => { prompt = JSON.stringify(ctx.messages); return fauxAssistantMessage("done"); }]);
        return faux.provider;
      },
    });
    const account = crypto.randomUUID();
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "original task", account, dialect: "responses" });
    await running;
    await h.submit(thread, { message: "use the other model", mode: "next_round", model: "other-model", account, dialect: "responses", handoff: true });
    expect(interrupted).toBe(false);
    expect(prompt).toBe("");
    finish();
    await until(async () => prompt ? true : undefined, "the next model request");
    await settled(h, thread);
    expect(prompt).toContain("model-switch result");
    expect(prompt).toContain("use the other model");
    expect(interrupted).toBe(false);
    expect(await kinds(h, thread)).not.toContain("pi.reset");
  });

  it("refuses a reset timer after a newer entry or a rollback", async () => {
    const thread = crypto.randomUUID();
    const h = host(new FakeAnastrod(), new Map([[thread, [fauxAssistantMessage("done")]]]));
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "hi" });
    await settled(h, thread);
    const state = await h.state(thread);
    const latest = (await h.entries(thread, { limit: 1 })).entries[0]!.entry.id;
    await expect(h.retry(thread, { expected_conversation: state.conversation_id, expected_entry: latest - 1 })).rejects.toMatchObject({ status: 409 });
    await expect(h.retry(thread, { expected_conversation: state.conversation_id + 1, expected_entry: latest })).rejects.toMatchObject({ status: 409 });
  });

  it("switches a thread's model from a message on", async () => {
    const thread = crypto.randomUUID();
    const h = host(new FakeAnastrod(), new Map([[thread, [fauxAssistantMessage("one")]]]));
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "first" });
    await settled(h, thread);
    await h.submit(thread, { message: "think harder", mode: "queue", model: "big-model" });
    await until(async () => ((await kinds(h, thread)).length === 4 ? true : undefined), "the second answer");
    const answers = (await log(h, thread)).filter((e) => e.kind === "pi.assistant");
    expect(answers.map((e) => (e.model as unknown as { model: string }[])[0]!.model)).toEqual(["test-model", "big-model"]);
    const [row] = await db.sql<{ model: string }[]>`select model from pi.threads where thread_id = ${thread}`;
    expect(row!.model).toBe("big-model");
  });

  it("sends a thread's effort and fast mode with its model calls, and keeps them across a rollback", async () => {
    const bodies: Record<string, unknown>[] = [];
    const server = createServer((req, res) => {
      let data = "";
      req.on("data", (c) => (data += c));
      req.on("end", () => {
        bodies.push(JSON.parse(data) as Record<string, unknown>);
        res.writeHead(200, { "content-type": "text/event-stream" });
        res.end(
          `data: ${JSON.stringify({ id: "c", choices: [{ index: 0, delta: { content: "ok" } }] })}\n\n` +
            `data: ${JSON.stringify({ id: "c", choices: [{ index: 0, delta: {}, finish_reason: "stop" }], usage: { prompt_tokens: 3, completion_tokens: 1 } })}\n\n` +
            "data: [DONE]\n\n",
        );
      });
    });
    await new Promise<void>((r) => server.listen(0, "127.0.0.1", r));
    try {
      const { port } = server.address() as AddressInfo;
      const thread = crypto.randomUUID();
      const h = host(new FakeAnastrod(), new Map(), { provider: undefined, gateway: `http://127.0.0.1:${port}/v1/inference` });
      await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "hi", effort: "high", context_window: 400_000 });
      await settled(h, thread);
      await h.submit(thread, { message: "faster", mode: "queue", effort: "off", fast: true });
      await until(async () => (bodies.length === 2 ? true : undefined), "the second request");
      await settled(h, thread);
      expect(bodies[0]).toMatchObject({ model: "test-model", reasoning_effort: "high" });
      expect(bodies[0]).not.toHaveProperty("service_tier");
      expect(bodies[1]).toMatchObject({ reasoning_effort: "none", service_tier: "priority" });
      const [row] = await db.sql<{ effort: string; fast: boolean; context_window: string }[]>`
        select effort, fast, context_window from pi.threads where thread_id = ${thread}`;
      expect(row).toMatchObject({ effort: "off", fast: true });
      expect(Number(row!.context_window)).toBe(400_000);

      const first = (await log(h, thread)).find((e) => e.kind === "pi.user")!;
      await h.rollback(thread, { to_entry: first.id });
      await h.submit(thread, { message: "again", mode: "queue" });
      await until(async () => (bodies.length === 3 ? true : undefined), "a request on the new branch");
      expect(bodies[2]).toMatchObject({ reasoning_effort: "none", service_tier: "priority" });
      await settled(h, thread);
    } finally {
      server.close();
    }
  });

  it("calls each model on the dialect its account takes, with the account apid named", async () => {
    const requests: { path: string; headers: Record<string, string | string[] | undefined>; body: Record<string, unknown> }[] = [];
    const sse = (events: Record<string, unknown>[]) => events.map((e) => `event: ${String(e.type)}\ndata: ${JSON.stringify(e)}\n\n`).join("");
    const responses = (n: number) =>
      sse([
        { type: "response.created", response: { id: `resp_${n}`, status: "in_progress" } },
        { type: "response.output_item.added", output_index: 0, item: { type: "reasoning", id: `rs_${n}`, summary: [] } },
        {
          type: "response.output_item.done",
          output_index: 0,
          item: { type: "reasoning", id: `rs_${n}`, summary: [{ type: "summary_text", text: "hmm" }], encrypted_content: `enc-${n}` },
        },
        { type: "response.output_item.added", output_index: 1, item: { type: "message", id: `msg_${n}`, role: "assistant", content: [], status: "in_progress" } },
        { type: "response.output_text.delta", item_id: `msg_${n}`, output_index: 1, content_index: 0, delta: `codex ${n}` },
        {
          type: "response.output_item.done",
          output_index: 1,
          item: { type: "message", id: `msg_${n}`, role: "assistant", status: "completed", content: [{ type: "output_text", text: `codex ${n}`, annotations: [] }] },
        },
        { type: "response.completed", response: { id: `resp_${n}`, status: "completed", usage: { input_tokens: 3, output_tokens: 1, total_tokens: 4 } } },
      ]);
    const messages = sse([
      {
        type: "message_start",
        message: { id: "msg_c", type: "message", role: "assistant", model: "claude-test", content: [], stop_reason: null, usage: { input_tokens: 3, output_tokens: 0 } },
      },
      { type: "content_block_start", index: 0, content_block: { type: "text", text: "" } },
      { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "claude here" } },
      { type: "content_block_stop", index: 0 },
      { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 2 } },
      { type: "message_stop" },
    ]);
    const server = createServer((req, res) => {
      let data = "";
      req.on("data", (c) => (data += c));
      req.on("end", () => {
        const path = new URL(req.url ?? "/", "http://x").pathname;
        requests.push({ path, headers: req.headers, body: JSON.parse(data) as Record<string, unknown> });
        const n = requests.filter((r) => r.path === path).length;
        if (path === "/v1/inference/responses") {
          res.writeHead(200, { "content-type": "text/event-stream" });
          res.end(responses(n));
        } else if (path === "/v1/inference/anthropic/v1/messages") {
          res.writeHead(200, { "content-type": "text/event-stream" });
          res.end(messages);
        } else {
          res.writeHead(404, { "content-type": "application/json" });
          res.end(JSON.stringify({ title: "Not Found", status: 404 }));
        }
      });
    });
    await new Promise<void>((r) => server.listen(0, "127.0.0.1", r));
    try {
      const { port } = server.address() as AddressInfo;
      const thread = crypto.randomUUID();
      const codex = "00000000-0000-7000-8000-0000000000c0";
      const claude = "00000000-0000-7000-8000-0000000000a0";
      const org = crypto.randomUUID();
      const project = crypto.randomUUID();
      await db.sql`insert into auth.orgs(id,name) values(${org},${org})`;
      await db.sql`insert into auth.projects(id,org_id,name) values(${project},${org},'repos')`;
      await db.sql`insert into integrations.github_installations(id,org_id,account_login,account_type) values(7,${org},'acme','Organization'),(8,${org},'gone','Organization')`;
      await db.sql`update integrations.github_installations set removed_at = now() where id = 8`;
      await db.sql`insert into integrations.project_repos(project_id,repo,installation_id,write) values(${project},'acme/app',7,true),(${project},'gone/old',8,false)`;
      const h = host(new FakeAnastrod(), new Map(), { provider: undefined, gateway: `http://127.0.0.1:${port}/v1/inference` });
      await h.create({ thread_id: thread, project_id: project, access: "full", message: "hi", model: "gpt-5.5", dialect: "responses", account: codex });
      await settled(h, thread);
      await h.submit(thread, { message: "again", mode: "queue", effort: "high" });
      await until(async () => (requests.length === 2 ? true : undefined), "the second request");
      await settled(h, thread);
      await h.submit(thread, { message: "now claude", mode: "queue", model: "claude-test", dialect: "messages", account: claude, fast: true });
      await until(async () => (requests.length === 3 ? true : undefined), "the Claude request");
      const s = await settled(h, thread);
      expect(s.status).toBe("idle");

      expect(requests.map((r) => r.path)).toEqual(["/v1/inference/responses", "/v1/inference/responses", "/v1/inference/anthropic/v1/messages"]);
      const [first, second, third] = requests;
      expect(first!.headers.authorization).toBe(`Bearer token-${thread}`);
      expect(first!.headers["anastro-account"]).toBe(codex);
      expect(first!.body).toMatchObject({ model: "gpt-5.5", stream: true, store: false });
      // The longest prompt cache each API offers.
      expect(first!.body.prompt_cache_retention).toBe("24h");
      // No effort chosen: none sent, so the model thinks as it does by default.
      expect(first!.body).not.toHaveProperty("reasoning");
      // The system prompt, then the message.
      const input = first!.body.input as { role?: string; type?: string }[];
      expect(input[0]!.role).toBe("developer");
      // The project's repositories, so the agent clones them without asking; not one whose installation went.
      const system = JSON.stringify(input[0]);
      expect(system).toContain("acme/app (read and write)");
      expect(system).not.toContain("gone/old");
      expect(input.at(-1)).toMatchObject({ role: "user" });
      // The next turn replays the reasoning item, encrypted content and all, as `store: false` needs.
      expect(second!.body.reasoning).toMatchObject({ effort: "high" });
      expect(second!.body.input).toContainEqual(expect.objectContaining({ type: "reasoning", id: "rs_1", encrypted_content: "enc-1" }));
      expect(third!.headers["x-api-key"]).toBe(`token-${thread}`);
      expect(third!.headers["anastro-account"]).toBe(claude);
      expect(third!.body).toMatchObject({ model: "claude-test", stream: true, reasoning_effort: "high", speed: "fast" });
      const marks = JSON.stringify(third!.body).match(/"cache_control":\{[^}]*\}/g) ?? [];
      expect(marks.length).toBeGreaterThan(0);
      expect(marks.every((m) => m.includes('"ttl":"1h"'))).toBe(true);
      expect(third!.body).not.toHaveProperty("service_tier");

      const answers = (await log(h, thread)).filter((e) => e.kind === "pi.assistant");
      const texts = answers.map((e) => JSON.stringify(e.model));
      expect(texts[0]).toContain("codex 1");
      expect(texts[1]).toContain("codex 2");
      expect(texts[2]).toContain("claude here");
      const [row] = await db.sql<{ dialect: string; account: string }[]>`select dialect, account from pi.threads where thread_id = ${thread}`;
      expect(row).toEqual({ dialect: "messages", account: claude });
    } finally {
      server.close();
    }
  });

  it("retries a failed run with the dialect and account apid names now", async () => {
    const paths: { path: string; account: string | string[] | undefined }[] = [];
    const sse = (events: Record<string, unknown>[]) => events.map((e) => `event: ${String(e.type)}\ndata: ${JSON.stringify(e)}\n\n`).join("");
    const answer = sse([
      { type: "response.created", response: { id: "resp_1", status: "in_progress" } },
      { type: "response.output_item.added", output_index: 0, item: { type: "message", id: "msg_1", role: "assistant", content: [], status: "in_progress" } },
      { type: "response.output_text.delta", item_id: "msg_1", output_index: 0, content_index: 0, delta: "fixed" },
      {
        type: "response.output_item.done",
        output_index: 0,
        item: { type: "message", id: "msg_1", role: "assistant", status: "completed", content: [{ type: "output_text", text: "fixed", annotations: [] }] },
      },
      { type: "response.completed", response: { id: "resp_1", status: "completed", usage: { input_tokens: 3, output_tokens: 1, total_tokens: 4 } } },
    ]);
    const server = createServer((req, res) => {
      req.resume();
      req.on("end", () => {
        const path = new URL(req.url ?? "/", "http://x").pathname;
        paths.push({ path, account: req.headers["anastro-account"] });
        if (path === "/v1/inference/responses") {
          res.writeHead(200, { "content-type": "text/event-stream" });
          res.end(answer);
        } else {
          res.writeHead(404, { "content-type": "application/problem+json" });
          res.end(JSON.stringify({ title: "Not Found", status: 404, detail: "none of the org's inference accounts takes chat/completions requests" }));
        }
      });
    });
    await new Promise<void>((r) => server.listen(0, "127.0.0.1", r));
    try {
      const { port } = server.address() as AddressInfo;
      const thread = crypto.randomUUID();
      const codex = "00000000-0000-7000-8000-0000000000c0";
      const h = host(new FakeAnastrod(), new Map(), { provider: undefined, gateway: `http://127.0.0.1:${port}/v1/inference` });
      // Created before apid knew the model's account: Chat Completions, which the org's account doesn't take.
      await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "hi", model: "gpt-5.5" });
      expect((await settled(h, thread)).status).toBe("failed");
      expect(paths.at(-1)!.path).toBe("/v1/inference/chat/completions");

      const failed = await h.state(thread);
      const latest = (await h.entries(thread, { limit: 1 })).entries[0]!.entry.id;
      const resumed = await h.retry(thread, {
        dialect: "responses", account: codex, request_id: "reset-recovery",
        expected_entry: latest, expected_conversation: failed.conversation_id,
      });
      expect((await settled(h, thread)).status).toBe("idle");
      expect(await h.retry(thread, { request_id: "reset-recovery" })).toEqual(resumed);
      expect(paths.at(-1)).toEqual({ path: "/v1/inference/responses", account: codex });
      const [row] = await db.sql<{ dialect: string; account: string }[]>`select dialect, account from pi.threads where thread_id = ${thread}`;
      expect(row).toEqual({ dialect: "responses", account: codex });
    } finally {
      server.close();
    }
  });

  it("applies queued workflow controls at the next turn and keeps them after takeover", async () => {
    const thread = crypto.randomUUID();
    const fake = new FakeAnastrod();
    const script = new Map([[thread, [
      fauxAssistantMessage(fauxToolCall("user_ask", QUESTIONS), { stopReason: "toolUse" }),
      fauxAssistantMessage("First turn finished"),
      fauxAssistantMessage("Planning now"),
      fauxAssistantMessage("Building now"),
    ]]]);
    const h = host(fake, script);
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: "Investigate" });
    const question = await until(async () => (await h.state(thread)).pending_questions[0], "question");
    const request = { message: "Plan next", mode: "queue" as const, request_id: "workflow-1",
      workflow: { key: "card:1", plan_mode: true, access: "supervised" as const, reset_context: true } };
    const submitted = await h.submit(thread, request);
    expect(await h.submit(thread, request)).toEqual(submitted);
    const [before] = await db.sql`select plan_mode, access from pi.threads where thread_id=${thread}`;
    expect(before).toMatchObject({ plan_mode: false, access: "full" });
    await expect(h.steerQueued(thread, submitted.submission_id)).rejects.toMatchObject({ status: 409 });
    await h.withdraw(thread, submitted.submission_id);
    await h.submit(thread, { ...request, request_id: "workflow-replacement" });
    await h.answer(thread, question.id, { dismiss: true, answered_by: "user:alice" });
    await until(async () => (await kinds(h, thread)).filter((k) => k === "pi.assistant").length >= 3 ? true : undefined, "queued turn");
    await settled(h, thread);
    const [after] = await db.sql`select plan_mode, access from pi.threads where thread_id=${thread}`;
    expect(after).toMatchObject({ plan_mode: true, access: "supervised" });
    expect((await kinds(h, thread)).filter((k) => k === "pi.reset")).toHaveLength(1);
    // Another message admitted with the same entry controls doesn't reset twice.
    await h.submit(thread, { ...request, request_id: "workflow-repeat" });
    await settled(h, thread);
    expect((await kinds(h, thread)).filter((k) => k === "pi.reset")).toHaveLength(1);
    await h.stop();
    const reopened = host(fake, new Map());
    await reopened.submit(thread, { message: "Implement", mode: "queue", workflow: { plan_mode: false, access: "full" } });
    await settled(reopened, thread);
    const [built] = await db.sql`select plan_mode, access from pi.threads where thread_id=${thread}`;
    expect(built).toMatchObject({ plan_mode: false, access: "full" });
  });

  it("blocks implementation tools in plan mode even with full access", async () => {
    const thread = crypto.randomUUID();
    const fake = new FakeAnastrod();
    const h = host(fake, new Map([[thread, [
      fauxAssistantMessage(fauxToolCall("machine_create", { name: "should-not-exist" }), { stopReason: "toolUse" }),
      fauxAssistantMessage("Here is the plan"),
    ]]]));
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full" });
    await h.submit(thread, { message: "Plan it", mode: "queue", workflow: { plan_mode: true } });
    await settled(h, thread);
    expect(fake.machines.size).toBe(0);
    expect(JSON.stringify(await log(h, thread))).toContain("Plan mode");
    await h.submit(thread, { message: "Now implement", mode: "queue", workflow: { plan_mode: false } });
    await settled(h, thread);
  });

  it("compacts a thread's context on request, and before a message that asks for it", async () => {
    const thread = crypto.randomUUID();
    const h = host(
      new FakeAnastrod(),
      new Map([
        [
          thread,
          [
            fauxAssistantMessage("read it"),
            fauxAssistantMessage("and that"),
            fauxAssistantMessage("Summary: two long logs were read."),
            fauxAssistantMessage("and the third"),
            fauxAssistantMessage("Summary: three logs."),
            fauxAssistantMessage("after the summary"),
          ],
        ],
      ]),
    );
    // Long enough that there's something older than what compaction keeps.
    const long = (name: string) => `${name}: a line of the log\n`.repeat(4_000);
    const answers = (n: number) => until(async () => ((await kinds(h, thread)).filter((k) => k === "pi.assistant").length === n ? true : undefined), `${n} answers`);
    await h.create({ thread_id: thread, project_id: PROJECT, access: "full", message: long("one") });
    await answers(1);
    await h.submit(thread, { message: long("two"), mode: "queue" });
    await answers(2);
    await settled(h, thread);

    await h.compact(thread, { instructions: "Keep the logs' names" });
    await until(async () => ((await kinds(h, thread)).includes("pi.compaction") ? true : undefined), "a summary");
    await h.submit(thread, { message: long("three"), mode: "queue" });
    await answers(3);
    await settled(h, thread);

    await h.submit(thread, { message: "go on", mode: "queue", compact: true });
    await settled(h, thread);
    expect((await kinds(h, thread)).slice(-5)).toEqual(["pi.user", "pi.assistant", "pi.compaction", "pi.user", "pi.assistant"]);
  }, 30_000);

  it("lists queued messages, withdraws them, and sends one now as a steer", async () => {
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
            fauxAssistantMessage(fauxToolCall("bash", { machine: box.id, command: "make" }), { stopReason: "toolUse" }),
            fauxAssistantMessage("built"),
            fauxAssistantMessage("and then"),
          ],
        ],
      ]),
    );
    const events: { type: string; data: unknown }[] = [];
    await h.create({ thread_id: thread, project_id: PROJECT, access: "supervised", message: "build" });
    await h.subscribe(thread, (e) => events.push(e));
    // Waiting on an approval, the thread is busy: messages sent now queue.
    const waiting = await until(async () => {
      const s = await h.state(thread);
      return s.status === "waiting" ? s : undefined;
    }, "an approval");
    const a = await h.submit(thread, {
      message: "then lint",
      mode: "queue",
      attachments: [{ name: "lint.json", media_type: "application/json", data: Buffer.from("{}").toString("base64") }],
    });
    const b = await h.submit(thread, { message: "and test", mode: "queue" });
    const queued = await until(async () => {
      const s = await h.state(thread);
      return s.queued.length === 2 ? s.queued : undefined;
    }, "two queued messages");
    expect(queued.map((q) => [q.id, q.message, q.attachments])).toEqual([
      [a.submission_id, "then lint", [{ name: "lint.json", media_type: "application/json" }]],
      [b.submission_id, "and test", []],
    ]);
    expect(Date.parse(queued[0]!.created_at)).toBeGreaterThan(Date.now() - 60_000);
    await until(async () => (events.some((e) => e.type === "queue" && JSON.stringify(e.data).includes("and test")) ? true : undefined), "a queue event");

    // Another sidecar sees the queue in Postgres.
    const other = host(fake, new Map());
    expect((await other.state(thread)).queued.map((q) => q.message)).toEqual(["then lint", "and test"]);

    expect((await h.withdraw(thread, a.submission_id)).queued.map((q) => q.message)).toEqual(["and test"]);
    await expect(h.withdraw(thread, a.submission_id)).rejects.toMatchObject({ status: 409 });
    await expect(h.withdraw(thread, 9_999_999)).rejects.toMatchObject({ status: 404 });

    // "and test" steers now: it joins the run after the bash call's round, before the run's answer.
    await h.steerQueued(thread, b.submission_id);
    expect((await h.state(thread)).queued).toEqual([]);
    await h.decide(thread, waiting.pending_approvals[0]!.id, { decision: "approved", decided_by: "user:alice" });
    await settled(h, thread);
    const entries = (await log(h, thread)).filter((e) => e.kind === "pi.user" || e.kind === "pi.tool-result" || e.kind === "pi.assistant");
    expect(entries.map((e) => e.kind)).toEqual(["pi.user", "pi.assistant", "pi.tool-result", "pi.user", "pi.assistant"]);
    expect((entries[3]!.model as unknown as { content: unknown }[])[0]!.content).toBe("and test");
    // The log says which of your messages steered, and that this one was queued first; so do its events.
    expect(entries.filter((e) => e.kind === "pi.user").map((e) => e.steer)).toEqual([undefined, "promoted"]);
    await until(
      async () => (events.some((e) => e.type === "entry" && (e.data as { entry: { steer?: string } }).entry.steer === "promoted") ? true : undefined),
      "the steer's entry event",
    );
    await expect(h.steerQueued(thread, b.submission_id)).rejects.toMatchObject({ status: 409 });
  });

  it("edits queued messages and moves them in the queue, until they start", async () => {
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
            fauxAssistantMessage(fauxToolCall("bash", { machine: box.id, command: "make" }), { stopReason: "toolUse" }),
            fauxAssistantMessage("built"),
            fauxAssistantMessage("one"),
            fauxAssistantMessage("two"),
            fauxAssistantMessage("three"),
          ],
        ],
      ]),
    );
    await h.create({ thread_id: thread, project_id: PROJECT, access: "supervised", message: "build" });
    const waiting = await until(async () => {
      const s = await h.state(thread);
      return s.status === "waiting" ? s : undefined;
    }, "an approval");
    const json = (name: string) => ({ name, media_type: "application/json", data: Buffer.from("{}").toString("base64") });
    const a = await h.submit(thread, { message: "then lint", mode: "queue", attachments: [json("lint.json"), json("extra.json")] });
    const b = await h.submit(thread, { message: "and test", mode: "queue" });
    const c = await h.submit(thread, { message: "deploy", mode: "queue" });

    let s = await h.editQueued(thread, b.submission_id, { message: "and test it" });
    expect(s.queued.map((q) => q.message)).toEqual(["then lint", "and test it", "deploy"]);
    s = await h.editQueued(thread, c.submission_id, { position: 0 });
    expect(s.queued.map((q) => q.id)).toEqual([c.submission_id, a.submission_id, b.submission_id]);
    s = await h.editQueued(thread, a.submission_id, { keep_attachments: [1], attachments: [json("new.json")], position: 5 });
    expect(s.queued.map((q) => q.id)).toEqual([c.submission_id, b.submission_id, a.submission_id]);
    expect(s.queued[2]!.attachments.map((x) => x.name)).toEqual(["extra.json", "new.json"]);
    expect(s.queued[2]!.message).toBe("then lint");
    await expect(h.editQueued(thread, a.submission_id, { keep_attachments: [7] })).rejects.toMatchObject({ status: 400 });
    await expect(h.editQueued(thread, 9_999_999, { message: "x" })).rejects.toMatchObject({ status: 404 });

    await h.decide(thread, waiting.pending_approvals[0]!.id, { decision: "approved", decided_by: "user:alice" });
    await until(async () => ((await h.state(thread)).queued.length === 0 ? true : undefined), "the queue to drain");
    await settled(h, thread);
    const users = (await log(h, thread)).filter((e) => e.kind === "pi.user").map((e) => (e.model as unknown as { content: unknown }[])[0]!.content);
    expect(users.map((u) => (typeof u === "string" ? u : (u as { text: string }[])[0]!.text))).toEqual([
      "build",
      "deploy",
      "and test it",
      "then lint",
    ]);
    expect(JSON.stringify(users[3])).toContain("new.json");
    expect(JSON.stringify(users[3])).not.toContain("lint.json");
    await expect(h.editQueued(thread, c.submission_id, { message: "too late" })).rejects.toMatchObject({ status: 409 });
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
    await a.submit(thread, { message: "continue on the replacement", mode: "queue", model: "recovery-model", effort: "high", fast: true, handoff: true });
    const session = (await a.state(thread)).session_id;
    await db.sql`update pi.leases set expires_at = now() - interval '1 second' where session_id = ${session}`;
    b.startRecovery(200);
    const state: ThreadState = await until(async () => {
      if (!(await b.holds(thread))) return undefined;
      const s = await b.state(thread);
      return s.status === "idle" ? s : undefined;
    }, "b to take over and finish");
    expect(state.status).toBe("idle");
    expect(state.queued).toHaveLength(0);
    const [selection] = await db.sql<{ model: string; effort: string; fast: boolean }[]>`
      select model, effort, fast from pi.threads where thread_id = ${thread}`;
    expect(selection).toEqual({ model: "recovery-model", effort: "high", fast: true });
    expect(fake.executions).toBe(1);
    const result = (await log(b, thread)).find((e) => e.kind === "pi.tool-result")!;
    expect(JSON.stringify(result)).toMatch(/interrupt/i);
    // A finds out at its next renewal and lets go.
    await until(async () => ((await a.holds(thread)) ? undefined : true), "a to let go");
  }, 30_000);
});
