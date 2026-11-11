import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import { useUi } from "@/lib/store";
import { FakeEventSource, fakeApi, machine, renderApp, signedIn, thread } from "@/test/fake-api";

const PLAN = "# Fix the flaky test\n\n1. Pin the clock\n2. Run it 100 times";

const user = (id: number, text: string) => ({ conversation_id: 1, entry: { id, kind: "pi.user", model: [{ role: "user", content: text }] } });

/** A turn in plan mode that ended on a plan, newest first. */
const planned = {
  entries: [
    { conversation_id: 1, entry: { id: 5, kind: "anastro.plan", data: { id: "p1", callId: "c1", markdown: PLAN, proposedAt: 1 } } },
    {
      conversation_id: 1,
      entry: {
        id: 4,
        kind: "pi.tool-result",
        model: [{ role: "toolResult", toolCallId: "c1", toolName: "plan_propose", isError: false, content: [{ type: "text", text: "Plan proposed." }] }],
      },
    },
    {
      conversation_id: 1,
      entry: {
        id: 3,
        kind: "pi.assistant",
        model: [{ role: "assistant", content: [{ type: "toolCall", id: "c1", name: "plan_propose", arguments: { plan: PLAN } }] }],
      },
    },
    user(1, "The auth test fails ~1 in 10"),
  ],
  next_before: null,
};

beforeEach(() => {
  FakeEventSource.instances = [];
  vi.stubGlobal("EventSource", FakeEventSource);
  useUi.setState({ drafts: {}, tabs: [], inspector: { tab: null }, threads: {} });
});

test("the composer switches between plan and build by its toggle, Shift+Tab and /plan, and messages carry the mode", async () => {
  const api = fakeApi({
    ...signedIn,
    "GET /v1/threads/:id": thread({ status: "idle" }),
    "GET /v1/threads/:id/entries": { entries: [user(1, "hi")], next_before: null },
    "POST /v1/threads/:id/messages": { submission_id: 2 },
  });
  renderApp("/projects/p1/threads/t1");
  const input = await screen.findByRole("textbox", { name: "Message" });
  expect(screen.getByRole("button", { name: /^Build mode/ })).toHaveAttribute("aria-pressed", "false");

  // `/plan` alone switches; it isn't sent.
  await userEvent.type(input, "/plan{Enter}");
  expect(await screen.findByRole("button", { name: /^Plan mode/ })).toHaveAttribute("aria-pressed", "true");
  expect(input).toHaveValue("");
  await userEvent.type(input, "look around{Enter}");
  await waitFor(() => expect(api.find("POST", "/v1/threads/t1/messages")).toHaveLength(1));
  expect(api.find("POST", "/v1/threads/t1/messages")[0].body).toMatchObject({ message: "look around", interaction_mode: "plan" });

  fireEvent.keyDown(input, { key: "Tab", shiftKey: true });
  expect(await screen.findByRole("button", { name: /^Build mode/ })).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: /^Build mode/ }));
  expect(await screen.findByRole("button", { name: /^Plan mode/ })).toBeInTheDocument();
  await userEvent.type(input, "/default{Enter}");
  expect(await screen.findByRole("button", { name: /^Build mode/ })).toBeInTheDocument();
  expect(api.find("POST", "/v1/threads/t1/messages")).toHaveLength(1);
});

test("a proposed plan is a card in the log, and the composer implements it here, in a new thread, or refines it", async () => {
  const api = fakeApi({
    ...signedIn,
    "GET /v1/threads/:id": thread({ status: "idle", interaction_mode: "plan" }, { plan: { id: "p1", markdown: PLAN, proposed_at: 1 } }),
    "GET /v1/threads/:id/entries": planned,
    "POST /v1/threads/:id/messages": { submission_id: 2 },
    "POST /v1/threads/:id/implement": (c: { body: { new_thread?: boolean } }) =>
      c.body.new_thread ? thread({ id: "t2", title: "Implement Fix the flaky test" }) : thread({ status: "running" }),
  });
  const { router } = renderApp("/projects/p1/threads/t1");
  expect(await screen.findByRole("heading", { name: "Fix the flaky test" })).toBeInTheDocument();
  expect(screen.getByText("Pin the clock")).toBeInTheDocument();
  // The call itself isn't a row of its own.
  expect(screen.queryByText(/Used 1 tool/)).not.toBeInTheDocument();
  expect(screen.getByText("Plan ready")).toBeInTheDocument();
  expect(screen.getByRole("textbox", { name: "Message" })).toHaveAttribute(
    "placeholder",
    "Add feedback to refine the plan, or leave this blank to implement it",
  );

  fireEvent.click(screen.getByRole("button", { name: "Implement" }));
  await waitFor(() => expect(api.find("POST", "/v1/threads/t1/implement")).toHaveLength(1));
  expect(api.find("POST", "/v1/threads/t1/implement")[0].body).toEqual({ new_thread: false });

  // Feedback refines it, in plan mode.
  await userEvent.type(screen.getByRole("textbox", { name: "Message" }), "Use fake timers");
  fireEvent.click(await screen.findByRole("button", { name: "Refine" }));
  await waitFor(() => expect(api.find("POST", "/v1/threads/t1/messages")).toHaveLength(1));
  expect(api.find("POST", "/v1/threads/t1/messages")[0].body).toMatchObject({ message: "Use fake timers", interaction_mode: "plan" });

  fireEvent.click(await screen.findByRole("button", { name: "Implementation actions" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Implement in a new thread" }));
  await waitFor(() => expect(api.find("POST", "/v1/threads/t1/implement")).toHaveLength(2));
  expect(api.find("POST", "/v1/threads/t1/implement")[1].body).toEqual({ new_thread: true });
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p1/threads/t2"));
});

test("a plan saves to the workspace of the thread's machine, through its bash", async () => {
  const api = fakeApi({
    ...signedIn,
    "GET /v1/threads/:id": thread({ status: "idle", interaction_mode: "plan" }, { plan: { id: "p1", markdown: PLAN, proposed_at: 1 } }),
    "GET /v1/threads/:id/entries": planned,
    "GET /v1/machines": (c: { query: URLSearchParams }) => (c.query.get("thread") ? [machine({ workspace: "w1" })] : []),
    "GET /v1/machines/:id": machine({ workspace: "w1" }),
    "POST /v1/machines/:id/bash": { run: "r1", exit_code: 0, output: "", fs_after: "s2" },
  });
  renderApp("/projects/p1/threads/t1");
  await screen.findByRole("heading", { name: "Fix the flaky test" });
  fireEvent.click(screen.getAllByRole("button", { name: "Plan actions" })[0]);
  fireEvent.click(await screen.findByRole("menuitem", { name: "Save to workspace" }));
  const path = await screen.findByRole("textbox", { name: "Workspace path" });
  expect(path).toHaveValue("fix-the-flaky-test.md");
  await userEvent.clear(path);
  await userEvent.type(path, "docs/plan.md");
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(api.find("POST", "/v1/machines/m1/bash")).toHaveLength(1));
  const body = api.find("POST", "/v1/machines/m1/bash")[0].body as { cmd: string; commit: boolean };
  expect(body.commit).toBe(true);
  expect(body.cmd).toContain("base64 -d > 'docs/plan.md'");
  expect(atob(/printf %s '([^']+)'/.exec(body.cmd)![1])).toBe(`${PLAN}\n`);
  await waitFor(() => expect(screen.queryByRole("textbox", { name: "Workspace path" })).not.toBeInTheDocument());
});

test("the agent's task list shows in the log, on top of the composer while it works, and in the Plan tab", async () => {
  const steps = [
    { step: "Pin the clock", status: "completed" as const },
    { step: "Run it 100 times", status: "in_progress" as const },
  ];
  fakeApi({
    ...signedIn,
    "GET /v1/threads/:id": thread({ status: "running" }, { todos: { steps, updated_at: 2 }, plan: { id: "p1", markdown: PLAN, proposed_at: 1 } }),
    "GET /v1/threads/:id/entries": {
      entries: [
        { conversation_id: 1, entry: { id: 6, kind: "anastro.todos", data: { explanation: "Started", steps, updatedAt: 2 } } },
        user(1, "Implement the plan."),
      ],
      next_before: null,
    },
  });
  renderApp("/projects/p1/threads/t1");
  expect(await screen.findByText("Plan updated")).toBeInTheDocument();
  expect(screen.getByText("1 of 2 complete · Started")).toBeInTheDocument();
  const badge = screen.getByRole("button", { name: "Tasks: 1 of 2 complete. Current task: Run it 100 times" });
  expect(within(badge).getByText("1/2")).toBeInTheDocument();
  fireEvent.click(badge);
  expect(await screen.findByRole("list", { name: "Tasks" })).toHaveTextContent("Completed: Pin the clock");

  act(() => useUi.getState().inspect("plan"));
  const tab = await screen.findByRole("region", { name: "Plan" });
  expect(within(tab).getByRole("heading", { name: "Fix the flaky test" })).toBeInTheDocument();
  expect(screen.getByRole("region", { name: "Tasks" })).toHaveTextContent("1 of 2 complete");
});
