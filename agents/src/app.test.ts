import { fauxAssistantMessage, fauxProvider } from "@earendil-works/pi-ai";
import { afterAll, beforeAll, describe, expect, test } from "vitest";
import { createApp, openapiDocument } from "./app";
import { Commands } from "./commands";
import { Host } from "./host";
import { providerId } from "./models";
import { FakeAnastrod } from "./testing/fake-anastrod";
import { DATABASE_URL, type Scratch, scratchDatabase } from "./testing/pg";

const CREDENTIAL = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const authorization = { authorization: `Bearer ${CREDENTIAL}` };

test("healthz", async () => {
  const res = await createApp().request("/healthz");
  expect(res.status).toBe(200);
  expect(await res.json()).toEqual({ status: "ok" });
});

test("thread routes reject unauthenticated callers", async () => {
  const app = createApp({} as Host, undefined, CREDENTIAL);
  for (const [method, path] of [
    ["GET", `/threads/${crypto.randomUUID()}`],
    ["POST", "/threads"],
    ["POST", "/claude/messages"],
  ]) {
    const res = await app.request(path, { method });
    expect(res.status).toBe(401);
    expect(await res.json()).toMatchObject({ title: "Unauthorized", status: 401 });
  }
  expect((await app.request("/healthz")).status).toBe(200);
});

test("every route is in the OpenAPI document", () => {
  expect(Object.keys(openapiDocument().paths ?? {})).toEqual([
    "/healthz",
    "/threads",
    "/threads/{id}",
    "/threads/{id}/submit",
    "/threads/{id}/activity",
    "/threads/{id}/retry",
    "/threads/{id}/abort",
    "/threads/{id}/compact",
    "/threads/{id}/archive",
    "/threads/{id}/unarchive",
    "/threads/{id}/approvals/{approval}",
    "/threads/{id}/questions/{question}",
    "/threads/{id}/rollback",
    "/threads/{id}/fork",
    "/threads/{id}/clear",
    "/threads/{id}/clear/undo",
    "/threads/{id}/access",
    "/threads/{id}/queue/{queued}",
    "/threads/{id}/queue/{queued}/steer",
    "/threads/{id}/entries",
    "/threads/{id}/events",
  ]);
});

describe.skipIf(DATABASE_URL === undefined)("the internal API", () => {
  let db: Scratch;
  const hosts: Host[] = [];
  const commands: Commands[] = [];
  beforeAll(async () => {
    db = await scratchDatabase();
  });
  afterAll(async () => {
    for (const c of commands) await c.stop();
    for (const h of hosts) await h.stop();
    await db?.drop();
  });

  const sidecar = async (answers: string[]) => {
    const fake = new FakeAnastrod();
    const host = new Host({
      sql: db.sql,
      holder: `test-${crypto.randomUUID()}`,
      gateway: "http://gateway.test/v1/inference",
      defaultModel: "test-model",
      token: async (t) => `token-${t}`,
      cluster: (t) => fake.client(t),
      allowRules: async () => [],
      provider: (thread, model) => {
        const faux = fauxProvider({ provider: providerId(thread), models: [{ id: model }] });
        faux.setResponses(answers.map((a) => fauxAssistantMessage(a)));
        return faux.provider;
      },
    });
    const c = new Commands(db.sql, host, 5_000);
    await c.start();
    hosts.push(host);
    commands.push(c);
    return createApp(host, c, CREDENTIAL);
  };

  const until = async (f: () => Promise<true | undefined>) => {
    const deadline = Date.now() + 10_000;
    while (Date.now() < deadline) {
      if (await f()) return;
      await new Promise((r) => setTimeout(r, 50));
    }
    throw new Error("timed out");
  };

  const call = async (app: ReturnType<typeof createApp>, method: string, path: string, body?: unknown) => {
    const res = await app.request(path, {
      method,
      ...(body !== undefined
        ? { body: JSON.stringify(body), headers: { ...authorization, "content-type": "application/json" } }
        : { headers: authorization }),
    });
    return { status: res.status, body: (await res.json()) as Record<string, unknown> };
  };

  test("creates a thread, streams its events, and serves its log", async () => {
    const app = await sidecar(["hello"]);
    const thread = crypto.randomUUID();
    const events = await app.request(`/threads/${thread}/events`, { headers: authorization });
    expect(events.status).toBe(404);

    const created = await call(app, "POST", "/threads", {
      thread_id: thread,
      project_id: crypto.randomUUID(),
      access: "full",
    });
    expect(created.status).toBe(200);
    expect(created.body).toMatchObject({ thread_id: thread, status: "idle", pending_approvals: [], pending_questions: [], branches: [] });

    const stream = await app.request(`/threads/${thread}/events?after=0`, { headers: authorization });
    expect(stream.headers.get("content-type")).toContain("text/event-stream");
    const reader = stream.body!.getReader();
    expect((await call(app, "POST", `/threads/${thread}/submit`, { message: "hi", mode: "queue" })).status).toBe(200);
    let text = "";
    while (!text.includes('"kind":"pi.assistant"')) {
      const { value, done } = await reader.read();
      if (done) break;
      text += new TextDecoder().decode(value);
    }
    await reader.cancel();
    expect(text).toContain("event: entry");
    expect(text).toContain('"kind":"pi.user"');
    expect(text).toContain("event: status");

    const page = await call(app, "GET", `/threads/${thread}/entries?limit=10`);
    expect((page.body.entries as unknown[]).length).toBeGreaterThanOrEqual(2);
  });

  test("validates requests as problem documents", async () => {
    const app = await sidecar([]);
    const res = await app.request("/threads", {
      method: "POST",
      body: JSON.stringify({ thread_id: "nope" }),
      headers: { ...authorization, "content-type": "application/json" },
    });
    expect(res.status).toBe(400);
    expect(res.headers.get("content-type")).toBe("application/problem+json");
  });

  test("forwards a request to the sidecar that holds the thread", async () => {
    const holder = await sidecar(["from the holder"]);
    const other = await sidecar([]);
    const thread = crypto.randomUUID();
    await call(holder, "POST", "/threads", { thread_id: thread, project_id: crypto.randomUUID(), access: "full" });
    const sent = await call(other, "POST", `/threads/${thread}/submit`, { message: "via another node", mode: "queue" });
    expect(sent.status).toBe(200);
    expect(sent.body.submission_id).toEqual(expect.any(Number));
    const deadline = Date.now() + 10_000;
    let kinds: string[] = [];
    while (Date.now() < deadline && !kinds.includes("pi.assistant")) {
      const page = await call(other, "GET", `/threads/${thread}/entries?limit=10`);
      kinds = (page.body.entries as { entry: { kind: string } }[]).map((e) => e.entry.kind);
      await new Promise((r) => setTimeout(r, 50));
    }
    expect(kinds).toContain("pi.assistant");

    // The queue's operations go to the holder too, and its refusals come back.
    expect((await call(other, "DELETE", `/threads/${thread}/queue/999999`)).status).toBe(404);
    expect((await call(other, "POST", `/threads/${thread}/queue/${sent.body.submission_id}/steer`)).status).toBe(409);
    expect((await call(other, "PATCH", `/threads/${thread}/queue/${sent.body.submission_id}`, { message: "x" })).status).toBe(409);
    expect((await call(other, "PATCH", `/threads/${thread}/queue/1`, { position: -1 })).status).toBe(400);
    const state = await call(other, "GET", `/threads/${thread}`);
    expect(state.body.queued).toEqual([]);

    // A clear and its undo too.
    await until(async () => ((await call(other, "GET", `/threads/${thread}`)).body.status === "idle" ? true : undefined));
    expect((await call(other, "POST", `/threads/${thread}/clear`)).body.clear_pending).toBe(true);
    expect((await call(holder, "GET", `/threads/${thread}`)).body.clear_pending).toBe(true);
    expect((await call(other, "POST", `/threads/${thread}/clear/undo`)).body.clear_pending).toBe(false);
    expect((await call(other, "POST", `/threads/${thread}/clear/undo`)).status).toBe(409);

    // So does deleting it.
    expect((await other.request(`/threads/${thread}`, { method: "DELETE", headers: authorization })).status).toBe(204);
    expect((await call(holder, "GET", `/threads/${thread}`)).status).toBe(404);
    expect((await other.request(`/threads/${thread}`, { method: "DELETE", headers: authorization })).status).toBe(204);
  });
});
