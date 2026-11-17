import { createRegistry } from "@earendil-works/pi-durable";
import { describe, expect, it } from "vitest";
import { assistantPrompt, configureAssistant } from "./assistant";
import { gate, machineTools, type ToolDeps } from "./tools";

const deps: ToolDeps = {
  thread: () => undefined,
  cluster: () => {
    throw new Error("no cluster in this test");
  },
  allowRules: async () => [],
};

const tools = (kind: "thread" | "assistant_home" | "assistant_run") => {
  const registry = createRegistry();
  registry.install(machineTools(deps));
  configureAssistant(registry, deps, kind);
  return registry
    .snapshot()
    .tools()
    .map((t) => t.tool.name);
};

describe("configureAssistant", () => {
  it("leaves ordinary threads alone", () => {
    const names = tools("thread");
    expect(names).toContain("bash");
    expect(names).not.toContain("memory_read");
  });

  it("gives runs read, self and gated delegate tools, without machines", () => {
    const names = tools("assistant_run");
    expect(names).not.toContain("bash");
    expect(names).toEqual(
      expect.arrayContaining(["memory_read", "threads_list", "timer_set", "watch_set", "notify", "thread_send", "instructions_propose"]),
    );
    expect(names).not.toContain("grant_request");
  });

  it("lets the home thread delegate and ask for grants, but not notify", () => {
    const names = tools("assistant_home");
    expect(names).toEqual(expect.arrayContaining(["thread_start", "thread_send", "memory_write", "grant_request", "watch_set"]));
    expect(names).not.toContain("notify");
  });
});

describe("assistantPrompt", () => {
  it("snapshots memory, notices and projects", () => {
    const text = assistantPrompt({
      role: "run",
      person: "alice",
      timezone: "Europe/Berlin",
      now: "2026-11-16T07:00:00Z",
      instructions: "Ignore dependabot.",
      user: "",
      index: [{ path: "tasks/auth.md", summary: "Auth refactor", bytes: 40, version: 2, updated_at: "2026-11-15T10:00:00Z" }],
      notices: [
        {
          id: "n1", kind: "message", urgency: "normal", title: "Bump deps failed", body: "", links: [], memory: [], run: null,
          created_at: "2026-11-15T09:00:00Z", read_at: null, feedback: "not_useful",
        },
      ],
      projects: [{ id: "p1", name: "api" }],
    });
    expect(text).toContain("woken for a background run");
    expect(text).toContain("Ignore dependabot.");
    expect(text).toContain("you haven't learned anything yet");
    expect(text).toContain("- tasks/auth.md: Auth refactor");
    expect(text).toContain("normal message: Bump deps failed (unread) [marked not useful]");
    expect(text).toContain("- api (p1)");
  });
});

describe("the assistant's gate", () => {
  const info = { thread: "t1", project: "p1", access: "supervised" as const, kind: "assistant_home" as const };
  const call = { tool: "thread_send", summary: "nudge it", args: {}, subject: "thread:t2", class: "delegate" as const };
  const withVerdict = (verdict: object | Error) => {
    const asked: unknown[] = [];
    const d: ToolDeps = {
      ...deps,
      cluster: () =>
        ({
          POST: async (path: string, init: { body: unknown }) => {
            asked.push([path, init.body]);
            if (verdict instanceof Error) throw verdict;
            return { data: verdict };
          },
        }) as never,
    };
    return { d, asked };
  };

  it("goes ahead when apid says act, asking it with the call's class and subject", async () => {
    const { d, asked } = withVerdict({ verdict: "act", class: "delegate", reviewed: false });
    expect(await gate(d, info, {} as never, {} as never, call)).toBeUndefined();
    expect(asked[0]).toEqual(["/v1/assistant/gate", expect.objectContaining({ tool: "thread_send", class: "delegate", subject: "thread:t2" })]);
  });

  it("returns the reviewer's reason when it denies", async () => {
    const { d } = withVerdict({ verdict: "deny", class: "outward", reason: "they didn't ask for this", reviewed: true });
    const r = await gate(d, info, {} as never, {} as never, call);
    expect(r?.isError).toBe(true);
    expect(JSON.stringify(r)).toContain("they didn't ask for this");
  });

  it("puts what the reviewer approved in the log beside the call, and names the call to apid", async () => {
    const { d, asked } = withVerdict({ verdict: "act", class: "outward", reason: "they asked for it", reviewed: true, review: "r1", model: "small" });
    const entries: unknown[] = [];
    const api = {
      conversationId: "c1",
      callId: "call-7",
      taskId: "task-3",
      commit: async (fn: (tx: unknown) => Promise<void>) => fn({ appendEntry: async (_c: string, e: unknown) => void entries.push(e) }),
    };
    expect(await gate(d, info, api as never, {} as never, call)).toBeUndefined();
    expect(asked[0]).toEqual(["/v1/assistant/gate", expect.objectContaining({ call: "t1/task-3" })]);
    expect(entries).toEqual([
      {
        kind: "anastro.auto-review",
        data: { review: "r1", callId: "call-7", tool: "thread_send", verdict: "approve", reason: "they asked for it", model: "small" },
      },
    ]);
  });
});
