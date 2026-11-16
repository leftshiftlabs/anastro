import { createRegistry } from "@earendil-works/pi-durable";
import { describe, expect, it } from "vitest";
import { assistantPrompt, configureAssistant } from "./assistant";
import { machineTools, type ToolDeps } from "./tools";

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

  it("gives runs read and self tools, without machines or delegation", () => {
    const names = tools("assistant_run");
    expect(names).not.toContain("bash");
    expect(names).toEqual(expect.arrayContaining(["memory_read", "threads_list", "timer_set", "notify"]));
    expect(names).not.toContain("thread_start");
    expect(names).not.toContain("thread_send");
  });

  it("lets the home thread delegate, but not notify", () => {
    const names = tools("assistant_home");
    expect(names).toEqual(expect.arrayContaining(["thread_start", "thread_send", "memory_write"]));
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
          id: "n1", kind: "message", urgency: "normal", title: "Bump deps failed", body: "", links: [], run: null,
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
