import { fireEvent, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import type { components } from "@/api/cluster";
import { FakeEventSource, fakeApi, problem, renderApp, signedIn, thread } from "@/test/fake-api";

beforeEach(() => vi.stubGlobal("EventSource", FakeEventSource));

type Assistant = components["schemas"]["Assistant"];

const assistant: Assistant = {
  id: "as1",
  org: "o1",
  user: "u1",
  status: "idle",
  timezone: "Europe/Berlin",
  projects: ["p9", "p1"],
  model: null,
  run_model: null,
  nudge_after_secs: 1800,
  batch_window_secs: 30,
  paused_until: null,
  home_thread: "home",
  active_run: null,
  unread: 1,
  created_at: "2026-01-01T00:00:00Z",
};

const home = {
  "GET /v1/threads/:id": (_: unknown, p: Record<string, string>) =>
    thread({ id: p.id, project: "p9", title: p.id === "home" ? "Assistant" : "Bump deps", kind: p.id === "home" ? "assistant_home" : "thread" }),
  "GET /v1/threads/:id/entries": { entries: [] },
  "GET /v1/threads/:id/side-chats": [],
  "GET /v1/threads/:id/subagents": [],
};

test("turning it on asks for a timezone and the morning brief", async () => {
  let on = false;
  const api = fakeApi({
    ...signedIn,
    ...home,
    "GET /v1/assistant": () => (on ? assistant : problem(404, "your assistant is off in this org: turn it on first")),
    "POST /v1/assistant": () => {
      on = true;
      return assistant;
    },
    "GET /v1/assistant/notices": [],
    "GET /v1/assistant/runs": [],
  });
  renderApp("/assistant");
  fireEvent.click(await screen.findByRole("button", { name: "Turn on" }));
  await screen.findByRole("tab", { name: /Activity/ });
  const posted = api.find("POST", "/v1/assistant")[0];
  expect(posted.query.get("org")).toBe("o1");
  expect(posted.body).toMatchObject({ morning_brief: "08:00" });
});

test("its notices, runs and memory sit beside the chat", async () => {
  const api = fakeApi({
    ...signedIn,
    ...home,
    "GET /v1/assistant": assistant,
    "GET /v1/assistant/notices": [
      {
        id: "n1", kind: "message", urgency: "high", title: "Bump deps failed: lockfile conflict", body: "It needs a rebase.",
        links: [{ kind: "thread", id: "t7", title: "Bump deps" }], run: "r1", created_at: new Date().toISOString(), read_at: null, feedback: null,
      },
    ],
    "GET /v1/assistant/runs": [
      {
        thread: "r1", title: "\"Bump deps\" failed", status: "idle", notices: 1, created_at: new Date().toISOString(),
        woke_on: [{ id: 1, source: "thread", subject: "thread:t7", summary: "\"Bump deps\" failed", status: "done", reason: null, available_at: new Date().toISOString() }],
      },
    ],
    "POST /v1/assistant/notices/:id/read": undefined,
    "POST /v1/assistant/notices/:id/feedback": undefined,
    "GET /v1/assistant/memory": [{ path: "user.md", summary: "Frank: backend, on call Fridays", bytes: 31, version: 2, updated_at: "2026-01-01T00:00:00Z" }],
  });
  renderApp("/assistant");
  expect(await screen.findByText("Bump deps failed: lockfile conflict")).toBeInTheDocument();
  expect(screen.getByText("It needs a rebase.")).toBeInTheDocument();
  expect(await screen.findByText("idle · 1 notice")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Not useful" }));
  await waitFor(() => expect(api.find("POST", "/v1/assistant/notices/n1/feedback")[0]?.body).toEqual({ feedback: "not_useful" }));
  // Seen is read.
  await waitFor(() => expect(api.find("POST", "/v1/assistant/notices/all/read")).toHaveLength(1), { timeout: 3000 });

  fireEvent.click(screen.getByRole("tab", { name: "Memory" }));
  expect(await screen.findByText("Frank: backend, on call Fridays")).toBeInTheDocument();
  expect(screen.getByText("instructions.md")).toBeInTheDocument();
});
