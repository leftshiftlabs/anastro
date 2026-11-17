import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import type { components } from "@/api/cluster";
import { FakeEventSource, fakeApi, problem, renderApp, signedIn, thread } from "@/test/fake-api";
import { everyOf, scheduleLabel, timerLabel, when } from "./assistant";

beforeEach(() => vi.stubGlobal("EventSource", FakeEventSource));

type Assistant = components["schemas"]["Assistant"];
type Notice = components["schemas"]["Notice"];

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
  unread: 2,
  urgent: 1,
  next_timer_at: null,
  effort: null,
  fast: false,
  run_effort: null,
  run_fast: false,
  review_model: null,
  account: null,
  working_hours: "09:00-18:00",
  working_days: "weekdays",
  quiet_hours: null,
  quiet_high: true,
  daily_budget: 2000000,
  used_today: 120000,
  class_rules: {},
  tool_rules: {},
  created_at: "2026-01-01T00:00:00Z",
};

const notice = (over: Partial<Notice>): Notice => ({
  id: "n1",
  kind: "message",
  urgency: "normal",
  title: "A notice",
  body: "",
  links: [],
  memory: [],
  run: null,
  created_at: new Date().toISOString(),
  read_at: null,
  feedback: null,
  ...over,
});

const home = {
  "GET /v1/threads/:id": (_: unknown, p: Record<string, string>) =>
    p.id === "t7"
      ? thread(
          { id: "t7", project: "p1", title: "Fix flaky auth test", status: "waiting" },
          { pending_approvals: [{ id: "ap1", tool: "bash", summary: "cargo test -p auth", args: {}, status: "pending", requested_at: Date.now() }] },
        )
      : thread({ id: p.id, project: "p9", title: p.id === "home" ? "Assistant" : "Check-in", kind: p.id === "home" ? "assistant_home" : "assistant_run", spawned_by: p.id === "home" ? null : "home" }),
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
  expect(await screen.findByText(/count toward your usage/)).toBeInTheDocument();
  fireEvent.click(await screen.findByRole("button", { name: "Turn on" }));
  await screen.findByRole("tablist", { name: "Assistant panel" });
  const posted = api.find("POST", "/v1/assistant")[0];
  expect(posted.query.get("org")).toBe("o1");
  expect(posted.body).toMatchObject({ morning_brief: "08:00" });
  // An empty chat says what it does and what to ask.
  expect(await screen.findByText("Hi, I'm your assistant.")).toBeInTheDocument();
});

test("what needs you comes first, decided where you read it, and nothing is read until seen", async () => {
  const api = fakeApi({
    ...signedIn,
    ...home,
    "GET /v1/assistant": assistant,
    "GET /v1/assistant/notices": [
      notice({ id: "n2", title: "Bump deps failed", body: "It needs **a rebase**.", run: "r1", links: [{ kind: "thread", id: "t7", title: "Bump deps" }] }),
      notice({ id: "n1", kind: "approval", urgency: "high", title: "Fix flaky auth test wants to run a command", links: [{ kind: "thread", id: "t7", title: "Fix flaky auth test" }] }),
      notice({ id: "n0", title: "Morning brief", read_at: "2026-01-01T09:00:00Z", feedback: "useful" }),
    ],
    "GET /v1/assistant/runs": [],
    "POST /v1/threads/:id/approvals/:approval": thread({ id: "t7" }),
    "POST /v1/assistant/notices/:id/read": undefined,
    "POST /v1/assistant/notices/:id/unread": undefined,
    "POST /v1/assistant/notices/:id/feedback": undefined,
  });
  renderApp("/assistant");
  const panel = await screen.findByRole("tabpanel");
  const needs = await within(panel).findByRole("region", { name: "Needs you" });
  expect(within(needs).getByText("Fix flaky auth test wants to run a command")).toBeInTheDocument();
  expect(await within(needs).findByText("cargo test -p auth")).toBeInTheDocument();
  fireEvent.click(within(needs).getByRole("button", { name: "Approve" }));
  await waitFor(() => expect(api.find("POST", "/v1/threads/t7/approvals/ap1")[0]?.body).toEqual({ decision: "approve", remember: false }));

  const fresh = within(panel).getByRole("region", { name: "New" });
  expect(within(fresh).getByText("a rebase").tagName).toBe("STRONG");
  expect(within(panel).getByRole("region", { name: "Earlier" })).toHaveTextContent("Morning brief");
  fireEvent.click(within(fresh).getByRole("button", { name: "Not useful" }));
  fireEvent.change(within(fresh).getByPlaceholderText(/What should it skip/), { target: { value: "lockfile noise" } });
  fireEvent.click(within(fresh).getByRole("button", { name: "Send" }));
  await waitFor(() => expect(api.find("POST", "/v1/assistant/notices/n2/feedback").at(-1)?.body).toEqual({ feedback: "not_useful", note: "lockfile noise" }));
  fireEvent.click(within(panel).getByRole("button", { name: "Mark unread" }));
  await waitFor(() => expect(api.find("POST", "/v1/assistant/notices/n0/unread")).toHaveLength(1));
  // Loading the page doesn't read them all.
  expect(api.find("POST", "/v1/assistant/notices/all/read")).toHaveLength(0);
});

test("memory reads as what it says, and an edit that crossed the assistant's asks what to keep", async () => {
  let version = 2;
  const api = fakeApi({
    ...signedIn,
    ...home,
    "GET /v1/assistant": assistant,
    "GET /v1/assistant/notices": [],
    "GET /v1/assistant/runs": [],
    "GET /v1/assistant/memory": [{ path: "user.md", summary: "Frank: backend, on call Fridays", bytes: 31, version: 2, updated_at: "2026-01-01T00:00:00Z" }],
    "GET /v1/assistant/memory/file": (c: { query: URLSearchParams }) =>
      c.query.get("path") === "user.md"
        ? { path: "user.md", content: "# Frank\nbackend", version, updated_by: "thread:r1", updated_at: "2026-01-01T00:00:00Z" }
        : problem(404, "no such file"),
    "PUT /v1/assistant/memory/file": (c: { body: unknown }) => {
      const b = c.body as { expected_version: number; content: string };
      if (b.expected_version !== version) return problem(409, "user.md changed since you read it");
      version += 1;
      return { path: "user.md", content: b.content, version, updated_by: "user", updated_at: new Date().toISOString() };
    },
  });
  renderApp("/assistant");
  fireEvent.click((await screen.findAllByRole("tab", { name: "Memory" }))[0]);
  expect(await screen.findByText("Frank: backend, on call Fridays")).toBeInTheDocument();
  expect(screen.getByText("Your instructions")).toBeInTheDocument();
  fireEvent.click(screen.getByText("Frank: backend, on call Fridays"));
  const editor = await screen.findByRole("textbox", { name: "About you" });
  expect(editor).toHaveValue("# Frank\nbackend");
  fireEvent.change(editor, { target: { value: "# Frank\nbackend, away next week" } });
  version = 3; // The assistant writes it meanwhile.
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  expect(await screen.findByText("Your assistant changed this file while you were editing it.")).toBeInTheDocument();
  await waitFor(() => expect(api.find("GET", "/v1/assistant/memory/file").length).toBeGreaterThan(1));
  fireEvent.click(screen.getByRole("button", { name: "Keep mine" }));
  await waitFor(() => expect(api.find("PUT", "/v1/assistant/memory/file").at(-1)?.body).toEqual({ content: "# Frank\nbackend, away next week", expected_version: 3 }));
});

test("timers are set as once or repeating, read in plain words, and deleted only when confirmed", async () => {
  const api = fakeApi({
    ...signedIn,
    ...home,
    "GET /v1/assistant": assistant,
    "GET /v1/assistant/notices": [],
    "GET /v1/assistant/runs": [],
    "GET /v1/assistant/timers": [
      {
        id: "tm1", kind: "schedule", name: "morning-brief", every: "weekdays 08:00", note: "The brief",
        next_fire_at: new Date(Date.now() + 3_600_000).toISOString(), created_by: "user", enabled: true,
      },
    ],
    "POST /v1/assistant/timers": (c: { body: unknown }) => ({ id: "tm2", ...(c.body as object) }),
    "DELETE /v1/assistant/timers/:id": undefined,
  });
  renderApp("/assistant");
  fireEvent.click((await screen.findAllByRole("tab", { name: "Timers" }))[0]);
  expect(await screen.findByText("Morning brief")).toBeInTheDocument();
  expect(screen.getByText(/Weekdays at 08:00 · next/)).toBeInTheDocument();

  fireEvent.change(screen.getByRole("textbox", { name: "What to do" }), { target: { value: "Check the deploy" } });
  fireEvent.click(screen.getByRole("button", { name: "Add timer" }));
  await waitFor(() => expect(api.find("POST", "/v1/assistant/timers")).toHaveLength(1));
  expect(api.find("POST", "/v1/assistant/timers")[0].body).toMatchObject({ note: "Check the deploy", at: expect.any(String) });

  fireEvent.change(screen.getByRole("textbox", { name: "What to do" }), { target: { value: "Look around" } });
  fireEvent.click(screen.getByRole("radio", { name: "Repeats" }));
  fireEvent.change(screen.getByRole("combobox", { name: "Repeats" }), { target: { value: "weekdays" } });
  fireEvent.change(screen.getByLabelText("Time of day"), { target: { value: "17:30" } });
  fireEvent.click(screen.getByRole("button", { name: "Add timer" }));
  await waitFor(() => expect(api.find("POST", "/v1/assistant/timers")[1]?.body).toEqual({ note: "Look around", every: "weekdays 17:30" }));

  fireEvent.click(screen.getByRole("button", { name: "Delete Morning brief" }));
  expect(api.find("DELETE", "/v1/assistant/timers/tm1")).toHaveLength(0);
  fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Delete" }));
  await waitFor(() => expect(api.find("DELETE", "/v1/assistant/timers/tm1")).toHaveLength(1));
});

test("its settings pause it for a while and turn it off only once confirmed", async () => {
  const api = fakeApi({
    ...signedIn,
    "GET /v1/assistant": assistant,
    "GET /v1/inference/models": { object: "list", data: [{ id: "gpt-5-mini", account: "a1", account_kind: "openai", object: "model", owned_by: "openai" }] },
    "PATCH /v1/assistant": (c: { body: unknown }) => ({ ...assistant, ...(c.body as object) }),
    "DELETE /v1/assistant": undefined,
  });
  renderApp("/settings/assistant");
  fireEvent.change(await screen.findByRole("combobox", { name: "Pause background runs" }), { target: { value: "hour" } });
  await waitFor(() => expect(api.find("PATCH", "/v1/assistant")[0]?.body).toMatchObject({ paused_until: expect.any(String) }));
  fireEvent.change(screen.getByRole("combobox", { name: "Model for background runs" }), { target: { value: "gpt-5-mini" } });
  await waitFor(() => expect(api.find("PATCH", "/v1/assistant")[1]?.body).toEqual({ run_model: "gpt-5-mini" }));
  fireEvent.click(screen.getByRole("button", { name: "Turn off" }));
  expect(api.find("DELETE", "/v1/assistant")).toHaveLength(0);
  fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Turn off and forget" }));
  await waitFor(() => expect(api.find("DELETE", "/v1/assistant")).toHaveLength(1));
});

test("a background run reads as one: what woke it, no composer, nothing to steer", async () => {
  fakeApi({
    ...signedIn,
    ...home,
    "GET /v1/assistant/runs": [
      {
        thread: "r1", title: "Check-in", status: "idle", notices: 0, created_at: new Date().toISOString(),
        woke_on: [{ id: 1, source: "manual", subject: "manual", summary: "You asked for a check-in", status: "done", reason: null, available_at: new Date().toISOString() }],
      },
    ],
  });
  renderApp("/projects/p9/threads/r1");
  expect(await screen.findByText("You asked for a check-in")).toBeInTheDocument();
  expect(screen.getByText(/A background run of your assistant/)).toBeInTheDocument();
  expect(screen.queryByRole("textbox", { name: "Message" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Thread actions for Check-in" }));
  const menu = await screen.findByRole("menu");
  expect(within(menu).queryByText("Delete thread")).toBeNull();
  expect(within(menu).queryByText("Archive thread")).toBeNull();
});

test("its chat opens on its page, without a way to delete it", async () => {
  fakeApi({
    ...signedIn,
    ...home,
    "GET /v1/assistant": assistant,
    "GET /v1/assistant/notices": [],
    "GET /v1/assistant/runs": [],
  });
  const { router } = renderApp("/projects/p9/threads/home");
  await waitFor(() => expect(router.state.location.pathname).toBe("/assistant"));
  fireEvent.click(await screen.findByRole("button", { name: "Thread actions for Assistant" }));
  const menu = await screen.findByRole("menu");
  expect(within(menu).getByText("Rename chat")).toBeInTheDocument();
  expect(within(menu).queryByText("Delete thread")).toBeNull();
});

test("schedules and times read as words", () => {
  expect(scheduleLabel("weekdays 08:00")).toBe("Weekdays at 08:00");
  expect(scheduleLabel("every 4h")).toBe("Every 4 hours");
  expect(scheduleLabel("every 1h")).toBe("Every hour");
  expect(scheduleLabel(null)).toBe("Once");
  expect(scheduleLabel("weekly sun 18:00")).toBe("Sundays at 18:00");
  expect(timerLabel({ name: "dream", kind: "schedule" })).toBe("Weekly tidy-up");
  expect(timerLabel({ name: "morning-brief", kind: "schedule" })).toBe("Morning brief");
  expect(timerLabel({ name: null, kind: "follow_up" })).toBe("Follow-up");
  expect(everyOf("minutes", "2", "")).toBeInstanceOf(Error);
  expect(everyOf("hours", "6", "")).toBe("every 6h");
  const now = new Date("2026-11-16T10:00:00Z");
  expect(when("2026-11-17T07:00:00Z", "UTC", now)).toMatch(/^tomorrow /);
});

test("a grant it asks for and a change to your instructions are decided where you read them", async () => {
  const api = fakeApi({
    ...signedIn,
    ...home,
    "GET /v1/assistant": assistant,
    "GET /v1/assistant/notices": [
      notice({ id: "n1", kind: "approval", title: "Allow your assistant to message threads for this follow-up?", links: [{ kind: "grant", id: "g1", title: null }] }),
      notice({ id: "n2", kind: "approval", title: "Your assistant suggests a change to your instructions", links: [{ kind: "proposal", id: "p1", title: null }] }),
    ],
    "GET /v1/assistant/runs": [],
    "GET /v1/assistant/grants": [
      { id: "g1", actions: ["send_message"], subjects: ["pr:acme/api#412"], request: "address the review", created_at: "2026-01-01T00:00:00Z", confirmed_at: null, expires_at: "2026-12-01T00:00:00Z", revoked_at: null },
    ],
    "GET /v1/assistant/proposals": [
      { id: "p1", path: "instructions.md", content: "Ignore dependabot.\nBe brief.", current: "Ignore dependabot.", reason: "you said so", created_at: "2026-01-01T00:00:00Z", decision: null },
    ],
    "POST /v1/assistant/grants/:id/confirm": {},
    "POST /v1/assistant/proposals/:id": {},
  });
  renderApp("/assistant");
  const needs = await within(await screen.findByRole("tabpanel")).findByRole("region", { name: "Needs you" });
  expect(await within(needs).findByText("acme/api#412")).toBeInTheDocument();
  fireEvent.click(within(needs).getByRole("button", { name: "Confirm" }));
  await waitFor(() => expect(api.find("POST", "/v1/assistant/grants/g1/confirm")).toHaveLength(1));
  expect(within(needs).getByLabelText("Changes")).toHaveTextContent("+ Be brief.");
  fireEvent.click(within(needs).getByRole("button", { name: "Accept" }));
  await waitFor(() => expect(api.find("POST", "/v1/assistant/proposals/p1")[0]?.body).toEqual({ decision: "accept" }));
});

test("its chat doesn't show the notices put before your message twice", async () => {
  const { withoutNotices } = await import("@/lib/entries");
  expect(withoutNotices("<assistant-notices>\n- [t] normal message: x\n</assistant-notices>\n\nhow's it going?")).toBe("how's it going?");
  expect(withoutNotices("plain")).toBe("plain");
});

test("its settings set hours, rules and the budget", async () => {
  let current: Assistant = { ...assistant, tool_rules: { mcp__linear__create_issue: "act" } };
  const api = fakeApi({
    ...signedIn,
    "GET /v1/assistant": () => current,
    "GET /v1/inference/models": { object: "list", data: [] },
    "GET /v1/assistant/timers": [
      { id: "ck", kind: "schedule", name: "checkin", every: "every 4h", note: "x", next_fire_at: new Date().toISOString(), created_by: "user", enabled: false },
    ],
    "GET /v1/assistant/reviews": { counts: { approved: 3, denied: 1, escalated: 2, overruled: 1, flagged: 0 }, recent: [
      { id: "rv1", thread: "r1", tool: "thread_send", summary: "Message Bob's thread", verdict: "approve", reason: "you asked", model: "m", outcome: null, undoable: false, undone_at: null, created_at: new Date().toISOString() },
      { id: "rv2", thread: "r1", tool: "thread_start", summary: "Start a thread", verdict: "approve", reason: "you asked", model: "m", outcome: "flagged", undoable: true, undone_at: null, created_at: new Date().toISOString() },
    ] },
    "GET /v1/inference/accounts": [
      { id: "acc1", label: "Work Claude", kind: "claude-code", status: "active" },
      { id: "acc2", label: "Personal Codex", kind: "codex-oauth", status: "active" },
    ],
    "PATCH /v1/assistant": (c: { body: unknown }) => (current = { ...current, ...(c.body as object) }),
    "PATCH /v1/assistant/timers/:id": {},
    "POST /v1/assistant/reviews/:id/flag": undefined,
    "POST /v1/assistant/reviews/:id/undo": undefined,
  });
  renderApp("/settings/assistant");
  fireEvent.click(await screen.findByRole("switch", { name: "Quiet hours" }));
  await waitFor(() => expect(api.find("PATCH", "/v1/assistant")[0]?.body).toEqual({ quiet_hours: "22:00-07:00" }));
  fireEvent.change(screen.getByRole("combobox", { name: "Outward actions" }), { target: { value: "ask" } });
  await waitFor(() => expect(api.find("PATCH", "/v1/assistant")[1]?.body).toEqual({ class_rules: { outward: "ask" } }));
  expect(screen.getByRole("combobox", { name: "Destructive actions" })).not.toHaveTextContent("Go ahead");
  fireEvent.change(screen.getByRole("combobox", { name: "Daily budget" }), { target: { value: "5000000" } });
  await waitFor(() => expect(api.find("PATCH", "/v1/assistant")[2]?.body).toEqual({ daily_budget: 5000000 }));
  fireEvent.click(screen.getByRole("button", { name: "Forget" }));
  await waitFor(() => expect(api.find("PATCH", "/v1/assistant")[3]?.body).toEqual({ tool_rules: {} }));
  fireEvent.click(await screen.findByRole("switch", { name: "Connector check-ins" }));
  await waitFor(() => expect(api.find("PATCH", "/v1/assistant/timers/ck")[0]?.body).toEqual({ enabled: true }));
  expect(screen.getByText(/3 approved, 1 stopped, 2 asked you/)).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Shouldn't have" }));
  await waitFor(() => expect(api.find("POST", "/v1/assistant/reviews/rv1/flag")).toHaveLength(1));
  // A thread a review let it start can be undone; and with two accounts, one can be pinned.
  fireEvent.click(screen.getByRole("button", { name: "Undo" }));
  await waitFor(() => expect(api.find("POST", "/v1/assistant/reviews/rv2/undo")).toHaveLength(1));
  fireEvent.change(await screen.findByRole("combobox", { name: "Inference account" }), { target: { value: "acc2" } });
  await waitFor(() => expect(api.find("PATCH", "/v1/assistant").at(-1)?.body).toEqual({ account: "acc2" }));
});

test("a notice says which memory it relied on, and what a review let through shows beside the call, with Undo", async () => {
  const api = fakeApi({
    ...signedIn,
    ...home,
    "GET /v1/threads/:id/entries": (_: unknown, p: Record<string, string>) =>
      p.id === "home"
        ? {
            entries: [
              { id: 5, kind: "pi.assistant", model: [{ role: "assistant", content: [{ type: "text", text: "Started it." }] }] },
              { id: 4, kind: "pi.tool-result", model: [{ role: "toolResult", toolCallId: "c1", toolName: "thread_start", content: [{ type: "text", text: "started" }] }] },
              { id: 3, kind: "anastro.auto-review", data: { review: "rv9", callId: "c1", tool: "thread_start", verdict: "approve", reason: "you asked for it", model: "small" } },
              {
                id: 2,
                kind: "pi.assistant",
                model: [{ role: "assistant", content: [{ type: "toolCall", id: "c1", name: "thread_start", arguments: { project: "p1", title: "Bump deps", message: "bump" } }] }],
              },
              { id: 1, kind: "pi.user", model: [{ role: "user", content: "start a thread to bump deps" }] },
            ].map((entry) => ({ conversation_id: 1, entry })),
            next_before: null,
          }
        : { entries: [] },
    "GET /v1/assistant": assistant,
    "GET /v1/assistant/notices": [notice({ id: "n5", title: "Your on-call week starts Monday", memory: ["user.md"] })],
    "GET /v1/assistant/runs": [],
    "GET /v1/assistant/reviews": { counts: { approved: 1, denied: 0, escalated: 0, overruled: 0, flagged: 0 }, recent: [
      { id: "rv9", thread: "home", tool: "thread_start", summary: "Start a thread", verdict: "approve", reason: "you asked for it", model: "small", outcome: null, undoable: true, undone_at: null, created_at: new Date().toISOString() },
    ] },
    "POST /v1/assistant/reviews/:id/undo": undefined,
    "GET /v1/assistant/memory": [{ path: "user.md", summary: "Frank: backend, on call Fridays", bytes: 31, version: 2, updated_at: "2026-01-01T00:00:00Z" }],
    "GET /v1/assistant/memory/file": { path: "user.md", content: "# Frank\non call from Monday", version: 2, updated_by: "thread:r1", updated_at: "2026-01-01T00:00:00Z" },
  });
  renderApp("/assistant");
  // The finished turn folds its work, the reviewed call with it.
  fireEvent.click(await screen.findByRole("button", { name: /Worked/ }));
  const mark = await screen.findByText("Approved by review");
  expect(mark).toHaveAttribute("title", "you asked for it · Reviewed by small");
  fireEvent.click(screen.getAllByRole("button", { name: "Undo" }).at(-1)!);
  await waitFor(() => expect(api.find("POST", "/v1/assistant/reviews/rv9/undo")).toHaveLength(1));

  const panel = await screen.findByRole("tabpanel");
  expect(await within(panel).findByText("From its memory:")).toBeInTheDocument();
  fireEvent.click(within(panel).getByRole("button", { name: "user.md" }));
  expect(await screen.findByRole("textbox", { name: "About you" })).toHaveValue("# Frank\non call from Monday");
});
