import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, test, vi } from "vitest";
import type { BoardDetail, Card } from "@/api/types";
import { api as apiProject, FakeEventSource, fakeApi, ios, renderApp, signedIn, thread } from "@/test/fake-api";

const AT = "2026-11-16T00:00:00Z";

const card = (over: Partial<Card>): Card => ({
  id: "k1",
  column: "c1",
  position: 0,
  title: "Dark mode",
  description: "Add a dark theme.",
  pull_requests: [],
  created_at: AT,
  updated_at: AT,
  ...over,
});

function detail(): BoardDetail {
  return {
    board: {
      id: "b1",
      project: "p1",
      name: "Release",
      columns: [
        { id: "c1", name: "Backlog", position: 0, cards: 1 },
        { id: "c2", name: "Plan", position: 1, cards: 1, step: { prompt: "Plan this work.", advance: "when_done", model: "gpt-5" } },
        { id: "c3", name: "Done", position: 2, cards: 0 },
      ],
      created_at: AT,
      updated_at: AT,
    },
    cards: [
      card({}),
      card({
        id: "k2",
        column: "c2",
        title: "Fix flaky auth test",
        thread: { ...thread({ status: "running" }).thread },
        step: "running",
        pull_requests: [{ repo: "acme/api", number: 42 }],
      }),
    ],
  };
}

function setup(extra: Record<string, unknown> = {}) {
  const d = detail();
  return fakeApi({
    ...signedIn,
    "GET /v1/projects": [{ ...apiProject, boards: true }, ios],
    "GET /v1/projects/:project/boards": (_: unknown, p: Record<string, string>) => (p.project === "p1" ? [d.board] : []),
    "GET /v1/projects/:project/boards/:board": d,
    "PATCH /v1/projects/:project/boards/:board/cards/:card": { card: d.cards[0] },
    "POST /v1/projects/:project/boards/:board/cards": { card: card({ id: "k3", title: "New one" }) },
    "POST /v1/projects/:project/boards/:board/cards/:card/start": { card: card({ thread: thread().thread }) },
    ...extra,
  });
}

afterEach(() => vi.unstubAllGlobals());

test("a board shows its columns, steps and cards, and the sidebar lists it", async () => {
  setup();
  renderApp("/projects/p1/boards/b1");
  const plan = await screen.findByRole("listitem", { name: "Plan" });
  expect(within(plan).getByTitle("Plan this work.")).toHaveTextContent("gpt-5");
  expect(within(plan).getByLabelText("then the next column")).toBeInTheDocument();
  const working = within(plan).getByRole("article", { name: "Fix flaky auth test" });
  expect(within(working).getByText("Working")).toBeInTheDocument();
  expect(within(working).getByText("Planning…")).toBeInTheDocument();
  expect(within(working).getByText("#42")).toBeInTheDocument();
  const backlog = screen.getByRole("listitem", { name: "Backlog" });
  expect(within(backlog).getByText("Draft")).toBeInTheDocument();
  expect(within(screen.getByRole("listitem", { name: "Done" })).getByText("No cards")).toBeInTheDocument();
  const rows = await screen.findByRole("list", { name: "api-server boards" });
  expect(within(rows).getByRole("link", { name: /Release/ })).toHaveAttribute("href", "/projects/p1/boards/b1");
});

test("a card shows what its agent said: blocked and why, or the step's summary", async () => {
  const d = detail();
  d.cards[0] = { ...d.cards[0]!, blocked: "The repo needs a token I don't have.", step_summary: "The repo needs a token I don't have." };
  d.cards[1] = { ...d.cards[1]!, step: undefined, step_summary: "Planned: three steps." };
  setup({ "GET /v1/projects/:project/boards/:board": d });
  renderApp("/projects/p1/boards/b1");
  const blocked = await screen.findByRole("article", { name: "Dark mode" });
  expect(within(blocked).getByText("Blocked:")).toBeInTheDocument();
  expect(blocked).toHaveTextContent("The repo needs a token I don't have.");
  const planned = screen.getByRole("article", { name: "Fix flaky auth test" });
  expect(within(planned).getByTitle("Planned: three steps.")).toBeInTheDocument();
});

test("a column's gate is set from its menu, and its cards show where review stands", async () => {
  const d = detail();
  d.board.columns[2] = { ...d.board.columns[2]!, gate: { required: 2 } };
  d.cards.push(
    card({ id: "k3", column: "c3", title: "Write the docs", review: { state: "pending", approvals: 1, required: 2, waiting_on: ["any editor"], can_decide: true, can_force: false, decisions: [] } }),
  );
  const api = setup({
    "GET /v1/projects/:project/boards/:board": d,
    "GET /v1/projects/:project/members": [
      { user_id: "u1", name: "frank", role: "owner", created_at: AT },
      { user_id: "u2", name: "sam", role: "editor", created_at: AT },
      { user_id: "u3", name: "vic", role: "viewer", created_at: AT },
    ],
    "PATCH /v1/projects/:project/boards/:board/columns/:column": d,
    "POST /v1/projects/:project/boards/:board/cards/:card/review": { card: d.cards[2] },
  });
  renderApp("/projects/p1/boards/b1");
  const done = await screen.findByRole("listitem", { name: "Done" });
  expect(within(done).getByTitle("Gate: 2 approvals from any editor")).toBeInTheDocument();
  const docs = within(done).getByRole("article", { name: "Write the docs" });
  expect(within(docs).getByText("Review 1/2")).toBeInTheDocument();

  // Approve, and Request changes with a comment, from the card's menu.
  const user = userEvent.setup();
  await user.click(screen.getByRole("button", { name: "Write the docs actions" }));
  await user.click(await screen.findByRole("menuitem", { name: "Approve" }));
  await waitFor(() => expect(api.find("POST", "/v1/projects/p1/boards/b1/cards/k3/review")).toHaveLength(1));
  expect(api.find("POST", "/v1/projects/p1/boards/b1/cards/k3/review")[0].body).toEqual({ decision: "approve", comment: "" });
  await user.click(screen.getByRole("button", { name: "Write the docs actions" }));
  await user.click(await screen.findByRole("menuitem", { name: "Request changes…" }));
  fireEvent.change(await screen.findByRole("textbox", { name: "What should change" }), { target: { value: "Cover the CLI too." } });
  fireEvent.click(screen.getByRole("button", { name: "Request changes" }));
  await waitFor(() => expect(api.find("POST", "/v1/projects/p1/boards/b1/cards/k3/review")).toHaveLength(2));
  expect(api.find("POST", "/v1/projects/p1/boards/b1/cards/k3/review")[1].body).toEqual({ decision: "request_changes", comment: "Cover the CLI too." });

  // The Plan column gets a gate of named approvers, after an agent review.
  await user.click(screen.getByRole("button", { name: "Plan actions" }));
  await user.click(await screen.findByRole("menuitem", { name: "Add gate" }));
  const dialog = await screen.findByRole("dialog", { name: "Plan gate" });
  await user.click(within(dialog).getByRole("combobox", { name: "Approvers" }));
  await user.click(await screen.findByRole("option", { name: "These people" }));
  const people = await within(dialog).findByRole("list", { name: "Approvers" });
  expect(within(people).queryByText("vic")).not.toBeInTheDocument();
  fireEvent.click(within(people).getByRole("checkbox", { name: "sam" }));
  fireEvent.click(within(dialog).getByRole("switch", { name: "Agent review first" }));
  fireEvent.change(within(dialog).getByRole("textbox", { name: "Review prompt" }), { target: { value: "Check the plan is complete." } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Save gate" }));
  await waitFor(() => expect(api.find("PATCH", "/v1/projects/p1/boards/b1/columns/c2")).toHaveLength(1));
  expect(api.find("PATCH", "/v1/projects/p1/boards/b1/columns/c2")[0].body).toEqual({
    gate: { required: 1, approvers: ["u2"], agent: { prompt: "Check the plan is complete." } },
  });
});

test("a card waits for others, shows its pull request's state, and a column gets pull request rules", async () => {
  const d = detail();
  d.cards[0] = { ...d.cards[0]!, depends_on: [{ card: "k2", board: "b1", title: "Fix flaky auth test", done: false }] };
  d.cards[1] = { ...d.cards[1]!, pull_requests: [{ repo: "acme/api", number: 42, state: "merged", checks: "failing" }] };
  const api = setup({
    "GET /v1/projects/:project/boards/:board": d,
    "DELETE /v1/projects/:project/boards/:board/cards/:card/dependencies/:on": d.cards[0],
    "PATCH /v1/projects/:project/boards/:board/columns/:column": d,
  });
  renderApp("/projects/p1/boards/b1");
  const dark = await screen.findByRole("article", { name: "Dark mode" });
  expect(dark).toHaveTextContent("Waiting for Fix flaky auth test");
  const flaky = screen.getByRole("article", { name: "Fix flaky auth test" });
  expect(within(flaky).getByTitle("acme/api · merged · checks failing")).toBeInTheDocument();
  expect(within(flaky).getByLabelText("checks failing")).toBeInTheDocument();

  const user = userEvent.setup();
  await user.click(screen.getByRole("button", { name: "Dark mode actions" }));
  await user.click(await screen.findByRole("menuitem", { name: "Dependencies…" }));
  const dialog = await screen.findByRole("dialog", { name: "Dependencies" });
  fireEvent.click(within(dialog).getByRole("button", { name: "Stop waiting for Fix flaky auth test" }));
  await waitFor(() => expect(api.find("DELETE", "/v1/projects/p1/boards/b1/cards/k1/dependencies/k2")).toHaveLength(1));
  fireEvent.click(within(dialog).getByRole("button", { name: "Done" }));

  await user.click(screen.getByRole("button", { name: "Plan actions" }));
  await user.click(await screen.findByRole("menuitem", { name: "Pull request rules" }));
  const rules = await screen.findByRole("dialog", { name: "Plan pull request rules" });
  await user.click(within(rules).getByRole("combobox", { name: "When merged" }));
  await user.click(await screen.findByRole("option", { name: "Done" }));
  fireEvent.click(within(rules).getByRole("button", { name: "Save rules" }));
  await waitFor(() => expect(api.find("PATCH", "/v1/projects/p1/boards/b1/columns/c2")).toHaveLength(1));
  expect(api.find("PATCH", "/v1/projects/p1/boards/b1/columns/c2")[0].body).toEqual({ on_merged: "c3", on_closed: null });
});

test("issue cards show their issue, sources are added from the board's menu, and a card comes from an issue", async () => {
  const d = detail();
  d.cards[1] = {
    ...d.cards[1]!,
    issue: { kind: "github", key: "acme/api#7", url: "https://github.com/acme/api/issues/7", title: "Auth test flakes on CI", state: "closed", closed: true },
  };
  d.cards[0] = { ...d.cards[0]!, queued: true };
  const api = setup({
    "GET /v1/projects/:project/boards/:board": d,
    "GET /v1/projects/:project/boards/:board/sources": [],
    "GET /v1/projects/:project/repos": [{ repo: "acme/api", installation_id: 1, write: true, added_at: AT }],
    "POST /v1/projects/:project/boards/:board/sources": { id: "s1", filter: { kind: "github", repo: "acme/api", labels: ["bug"] }, max_in_flight: 2, access: "supervised", enabled: true },
    "GET /v1/projects/:project/issues": [{ issue: { kind: "github", repo: "acme/api", number: 9 }, key: "acme/api#9", title: "Dark mode toggle", url: "https://github.com/acme/api/issues/9" }],
    "POST /v1/projects/:project/boards/:board/cards/:card/issue": d.cards[1],
  });
  renderApp("/projects/p1/boards/b1");
  const flaky = await screen.findByRole("article", { name: "Fix flaky auth test" });
  expect(flaky).toHaveTextContent("acme/api#7");
  expect(flaky).toHaveTextContent("· Auth test flakes on CI");
  expect(flaky).toHaveTextContent("Issue closed");
  expect(within(screen.getByRole("article", { name: "Dark mode" })).getByText("Queued")).toBeInTheDocument();

  const user = userEvent.setup();
  await user.click(screen.getByRole("button", { name: "Fix flaky auth test actions" }));
  await user.click(await screen.findByRole("menuitem", { name: "Reopen issue" }));
  await waitFor(() => expect(api.find("POST", "/v1/projects/p1/boards/b1/cards/k2/issue")).toHaveLength(1));
  expect(api.find("POST", "/v1/projects/p1/boards/b1/cards/k2/issue")[0].body).toEqual({ open: true });

  await user.click(screen.getByRole("button", { name: "Board actions" }));
  await user.click(await screen.findByRole("menuitem", { name: "Sources" }));
  const sources = await screen.findByRole("dialog", { name: "Sources" });
  fireEvent.change(await within(sources).findByRole("textbox", { name: "Labels" }), { target: { value: "bug" } });
  fireEvent.change(within(sources).getByRole("spinbutton", { name: "At most at once" }), { target: { value: "2" } });
  fireEvent.click(within(sources).getByRole("button", { name: "Add source" }));
  await waitFor(() => expect(api.find("POST", "/v1/projects/p1/boards/b1/sources")).toHaveLength(1));
  expect(api.find("POST", "/v1/projects/p1/boards/b1/sources")[0].body).toEqual({ filter: { kind: "github", repo: "acme/api", labels: ["bug"] }, max_in_flight: 2 });
  await user.keyboard("{Escape}");

  fireEvent.click(screen.getByRole("button", { name: /Add card/ }));
  fireEvent.change(await screen.findByRole("textbox", { name: "From an issue" }), { target: { value: "dark" } });
  fireEvent.click(await screen.findByRole("button", { name: /Dark mode toggle/ }));
  expect(screen.getByRole("textbox", { name: "Title" })).toHaveValue("Dark mode toggle");
  fireEvent.click(screen.getByRole("button", { name: "Add card" }));
  await waitFor(() => expect(api.find("POST", "/v1/projects/p1/boards/b1/cards")).toHaveLength(1));
  expect(api.find("POST", "/v1/projects/p1/boards/b1/cards")[0].body).toEqual({ issue: { kind: "github", repo: "acme/api", number: 9 }, column: "c1" });
});

test("Move to moves a card, and says when the column's step wasn't sent", async () => {
  const api = setup({
    "PATCH /v1/projects/:project/boards/:board/cards/:card": { card: card({ column: "c3" }), step_error: "the agents sidecar is unavailable" },
  });
  renderApp("/projects/p1/boards/b1");
  const user = userEvent.setup();
  await user.click(await screen.findByRole("button", { name: "Dark mode actions" }));
  await user.click(await screen.findByRole("menuitem", { name: "Move to" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Done" }));
  await waitFor(() => expect(api.find("PATCH", "/v1/projects/p1/boards/b1/cards/k1")).toHaveLength(1));
  expect(api.find("PATCH", "/v1/projects/p1/boards/b1/cards/k1")[0].body).toEqual({ column: "c3", position: 0 });
  expect(await screen.findByText(/the column's step wasn't sent: the agents sidecar is unavailable/)).toBeInTheDocument();
});

test("a card is added as a draft, and a draft opens to be edited and started", async () => {
  const api = setup();
  renderApp("/projects/p1/boards/b1");
  fireEvent.click(await screen.findByRole("button", { name: /Add card/ }));
  fireEvent.change(await screen.findByRole("textbox", { name: "Title" }), { target: { value: "New one" } });
  fireEvent.change(screen.getByRole("textbox", { name: "Description" }), { target: { value: "Why" } });
  fireEvent.click(screen.getByRole("button", { name: "Add card" }));
  await waitFor(() => expect(api.find("POST", "/v1/projects/p1/boards/b1/cards")).toHaveLength(1));
  expect(api.find("POST", "/v1/projects/p1/boards/b1/cards")[0].body).toEqual({ title: "New one", description: "Why", column: "c1" });

  fireEvent.click(await screen.findByRole("article", { name: "Dark mode" }));
  const title = await screen.findByRole("textbox", { name: "Title" });
  expect(title).toHaveValue("Dark mode");
  fireEvent.click(screen.getByRole("button", { name: /Save and start/ }));
  await waitFor(() => expect(api.find("POST", "/v1/projects/p1/boards/b1/cards/k1/start")).toHaveLength(1));
  expect(api.find("PATCH", "/v1/projects/p1/boards/b1/cards/k1")[0].body).toEqual({ title: "Dark mode", description: "Add a dark theme." });
});

test("a column's step is edited and removed", async () => {
  const api = setup({ "PATCH /v1/projects/:project/boards/:board/columns/:column": detail() });
  renderApp("/projects/p1/boards/b1");
  const user = userEvent.setup();
  await user.click(await screen.findByRole("button", { name: "Plan actions" }));
  await user.click(await screen.findByRole("menuitem", { name: "Edit step" }));
  const prompt = await screen.findByRole("textbox", { name: "Prompt" });
  expect(prompt).toHaveValue("Plan this work.");
  fireEvent.change(prompt, { target: { value: "Plan it carefully." } });
  fireEvent.click(screen.getByRole("button", { name: "Save step" }));
  await waitFor(() => expect(api.find("PATCH", "/v1/projects/p1/boards/b1/columns/c2")).toHaveLength(1));
  expect(api.find("PATCH", "/v1/projects/p1/boards/b1/columns/c2")[0].body).toEqual({
    step: { prompt: "Plan it carefully.", model: "gpt-5", advance: "when_done" },
  });
  await user.click(await screen.findByRole("button", { name: "Plan actions" }));
  await user.click(await screen.findByRole("menuitem", { name: "Edit step" }));
  fireEvent.click(await screen.findByRole("button", { name: "Remove step" }));
  await waitFor(() => expect(api.find("PATCH", "/v1/projects/p1/boards/b1/columns/c2")).toHaveLength(2));
  expect(api.find("PATCH", "/v1/projects/p1/boards/b1/columns/c2")[1].body).toEqual({ step: null });
});

test("on a phone, a row of column names jumps between the columns", async () => {
  vi.stubGlobal("matchMedia", (q: string) => ({ matches: q.includes("max-width: 767px"), addEventListener() {}, removeEventListener() {} }));
  setup();
  renderApp("/projects/p1/boards/b1");
  const tabs = await screen.findByRole("navigation", { name: "Jump to column" });
  expect(within(tabs).getAllByRole("button").map((b) => b.textContent)).toEqual(["Backlog 1", "Plan 1", "Done 0"]);
  const scroll = vi.fn();
  document.getElementById("column-c3")!.scrollIntoView = scroll;
  fireEvent.click(within(tabs).getByRole("button", { name: /Done/ }));
  expect(scroll).toHaveBeenCalled();
});

test("a thread's menu adds it to a board", async () => {
  const api = setup({
    "GET /v1/threads": [thread().thread],
    "GET /v1/threads/:id": thread(),
  });
  renderApp("/projects/p1/boards/b1");
  const user = userEvent.setup();
  const threads = await screen.findByRole("list", { name: "api-server threads" });
  fireEvent.contextMenu(await within(threads).findByRole("link", { name: /Fix flaky auth test/ }));
  await user.click(await screen.findByRole("menuitem", { name: "Add to board…" }));
  await screen.findByRole("dialog", { name: "Add to board" });
  fireEvent.click(screen.getByRole("button", { name: "Add to board" }));
  await waitFor(() => expect(api.find("POST", "/v1/projects/p1/boards/b1/cards")).toHaveLength(1));
  expect(api.find("POST", "/v1/projects/p1/boards/b1/cards")[0].body).toEqual({ thread: "t1", column: "c1" });
});

test("⌘K opens a project's boards and makes new ones", async () => {
  const api = setup({ "POST /v1/projects/:project/boards": detail() });
  const { router } = renderApp("/projects/p1");
  await screen.findByRole("textbox", { name: "Message" });
  fireEvent.keyDown(document.body, { key: "k", code: "KeyK", ctrlKey: true });
  const dialog = await screen.findByRole("dialog", { name: "Command palette" });
  const query = within(dialog).getByRole("combobox");
  fireEvent.change(query, { target: { value: "release" } });
  fireEvent.click(await within(dialog).findByRole("option", { name: /Release/ }));
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p1/boards/b1"));

  fireEvent.keyDown(document.body, { key: "k", code: "KeyK", ctrlKey: true });
  const again = await screen.findByRole("dialog", { name: "Command palette" });
  fireEvent.click(await within(again).findByRole("option", { name: /New board/ }));
  fireEvent.change(await screen.findByRole("textbox", { name: "Board name" }), { target: { value: "Bugs" } });
  fireEvent.click(screen.getByRole("button", { name: "Create board" }));
  await waitFor(() => expect(api.find("POST", "/v1/projects/p1/boards")).toHaveLength(1));
  expect(api.find("POST", "/v1/projects/p1/boards")[0].body).toEqual({ name: "Bugs", template: "simple" });
});

test("with boards off, a project shows none, and its owner turns them on in settings", async () => {
  const api = fakeApi({
    ...signedIn,
    "GET /v1/projects/:project/boards": [detail().board],
    "GET /v1/projects/:project/boards/:board": detail(),
    "GET /v1/projects/:project/members": [{ user_id: "u1", name: "frank", role: "owner", created_at: AT }],
    "GET /v1/projects/:project/repos": [],
    "GET /v1/projects/:project/repos/available": [],
    "PATCH /v1/projects/:project/settings": { ...apiProject, boards: true },
  });
  renderApp("/projects/p1/boards/b1");
  expect(await screen.findByText("Boards are off")).toBeInTheDocument();
  expect(api.find("GET", "/v1/projects/p1/boards/b1")).toHaveLength(0);
  expect(screen.queryByRole("list", { name: "api-server boards" })).not.toBeInTheDocument();
  const user = userEvent.setup();
  await user.click(screen.getByRole("button", { name: "api-server actions" }));
  expect(screen.queryByRole("menuitem", { name: "New board" })).not.toBeInTheDocument();
  await user.keyboard("{Escape}");

  fireEvent.click(screen.getByRole("link", { name: "settings" }));
  const toggle = await screen.findByRole("switch", { name: "Boards" });
  expect(toggle).not.toBeChecked();
  fireEvent.click(toggle);
  await waitFor(() => expect(api.find("PATCH", "/v1/projects/p1/settings")).toHaveLength(1));
  expect(api.find("PATCH", "/v1/projects/p1/settings")[0].body).toEqual({ boards: true });
});

test("a thread whose card waits on you has Approve in its header", async () => {
  vi.stubGlobal("EventSource", FakeEventSource);
  const waiting = card({
    id: "k2",
    column: "c3",
    title: "Fix flaky auth test",
    thread: thread().thread,
    review: { state: "pending", approvals: 0, required: 1, waiting_on: ["any editor"], can_decide: true, can_force: false, decisions: [] },
  });
  const api = setup({
    "GET /v1/threads": [thread().thread],
    "GET /v1/threads/:id": thread(),
    "GET /v1/threads/:id/entries": { entries: [] },
    "GET /v1/threads/:id/cards": [{ board: "b1", board_name: "Release", column_name: "Done", card: waiting }],
    "POST /v1/projects/:project/boards/:board/cards/:card/review": { card: waiting },
  });
  renderApp("/projects/p1/threads/t1");
  const gate = await screen.findByRole("group", { name: "Review at Done" });
  expect(within(gate).getByText("Review 0/1")).toBeInTheDocument();
  fireEvent.click(within(gate).getByRole("button", { name: /Approve/ }));
  await waitFor(() => expect(api.find("POST", "/v1/projects/p1/boards/b1/cards/k2/review")).toHaveLength(1));
});

test("the board's Triggers list those putting cards on it, make one, and show a new secret once", async () => {
  const trigger = (over: Record<string, unknown>) => ({
    id: "t1",
    name: "alerts",
    on: { kind: "webhook", auth: "secret" },
    action: { kind: "card", board: "b1", column: "c2", title: "Alert", description: "" },
    max_running: 1,
    enabled: true,
    created_by: "bob",
    url: "https://hooks.example.com/hooks/triggers/t1",
    created_at: AT,
    ...over,
  });
  const api = setup({
    "GET /v1/projects/:project/triggers": [
      trigger({}),
      trigger({ id: "t2", name: "elsewhere", on: { kind: "schedule", schedule: "every 1h" }, action: { kind: "run", title: "x", prompt: "y" }, url: null }),
    ],
    "POST /v1/projects/:project/triggers": { trigger: trigger({ id: "t3", name: "nightly", on: { kind: "schedule", schedule: "0 9 * * 1-5" }, url: null }) },
    "POST /v1/projects/:project/triggers/:trigger/secret": { secret: "f00d" },
    "GET /v1/projects/:project/triggers/:trigger/runs": [{ id: "r1", at: AT, fired_by: "webhook", outcome: "filtered", error: "action eq didn't match" }],
  });
  renderApp("/projects/p1/boards/b1");
  const user = userEvent.setup();
  await user.click(await screen.findByRole("button", { name: "Board actions" }));
  await user.click(await screen.findByRole("menuitem", { name: "Triggers" }));
  const dialog = await screen.findByRole("dialog", { name: "Triggers" });
  const alerts = await within(dialog).findByRole("listitem", { name: "alerts" });
  expect(alerts).toHaveTextContent("Webhook → a card on Release in Plan, as bob");
  expect(alerts).toHaveTextContent("POST https://hooks.example.com/hooks/triggers/t1");
  expect(within(dialog).queryByRole("listitem", { name: "elsewhere" })).toBeNull();
  fireEvent.click(within(alerts).getByRole("button", { name: "Runs" }));
  expect(await within(alerts).findByText("action eq didn't match")).toBeInTheDocument();

  fireEvent.click(within(alerts).getByRole("button", { name: "New secret" }));
  await waitFor(() => expect(api.find("POST", "/v1/projects/p1/triggers/t1/secret")).toHaveLength(1));
  expect(await screen.findByRole("dialog", { name: "alerts's secret" })).toHaveTextContent("f00d");
  fireEvent.click(screen.getByRole("button", { name: "Done" }));

  fireEvent.click(within(dialog).getByRole("button", { name: "New trigger" }));
  const form = await screen.findByRole("dialog", { name: "New trigger" });
  fireEvent.change(within(form).getByRole("textbox", { name: "Name" }), { target: { value: "nightly" } });
  fireEvent.change(within(form).getByRole("textbox", { name: "Time zone" }), { target: { value: "UTC" } });
  fireEvent.change(within(form).getByRole("textbox", { name: "Title" }), { target: { value: "Triage {{run.at}}" } });
  fireEvent.click(within(form).getByRole("button", { name: "Make trigger" }));
  await waitFor(() => expect(api.find("POST", "/v1/projects/p1/triggers")).toHaveLength(1));
  expect(api.find("POST", "/v1/projects/p1/triggers")[0].body).toEqual({
    name: "nightly",
    on: { kind: "schedule", schedule: "0 9 * * 1-5" },
    action: { kind: "card", board: "b1", title: "Triage {{run.at}}", description: "" },
    max_running: 1,
  });
});

test("a Linear card's Issue state moves its issue, and a column's Linear states are set from its menu", async () => {
  const d = detail();
  d.cards[0] = { ...d.cards[0]!, issue: { kind: "linear", key: "ENG-42", url: "https://linear.app/acme/issue/ENG-42", title: "Dark mode", state: "Todo", closed: false } };
  const states = [
    { id: "st-todo", name: "Todo", kind: "unstarted" },
    { id: "st-progress", name: "In Progress", kind: "started" },
  ];
  const api = setup({
    "GET /v1/projects/:project/boards/:board": d,
    "GET /v1/projects/:project/linear-teams": [{ id: "team-eng", key: "ENG", name: "Engineering", workspace: "w1" }],
    "GET /v1/projects/:project/linear-teams/:team/states": states,
    "POST /v1/projects/:project/boards/:board/cards/:card/issue": d.cards[0],
    "PATCH /v1/projects/:project/boards/:board/columns/:column": d,
  });
  renderApp("/projects/p1/boards/b1");
  const user = userEvent.setup();
  await user.click(await screen.findByRole("button", { name: "Dark mode actions" }));
  expect(screen.queryByRole("menuitem", { name: /Close issue/ })).toBeNull();
  await user.click(await screen.findByRole("menuitem", { name: "Issue state" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "In Progress" }));
  await waitFor(() => expect(api.find("POST", "/v1/projects/p1/boards/b1/cards/k1/issue")).toHaveLength(1));
  expect(api.find("POST", "/v1/projects/p1/boards/b1/cards/k1/issue")[0].body).toEqual({ state: "st-progress" });

  await user.click(screen.getByRole("button", { name: "Plan actions" }));
  await user.click(await screen.findByRole("menuitem", { name: "Linear states" }));
  const dialog = await screen.findByRole("dialog", { name: "Plan Linear states" });
  await user.click(within(dialog).getByRole("combobox", { name: "ENG state" }));
  await user.click(await screen.findByRole("option", { name: "ENG: In Progress" }));
  fireEvent.click(within(dialog).getByRole("button", { name: "Save states" }));
  await waitFor(() => expect(api.find("PATCH", "/v1/projects/p1/boards/b1/columns/c2")).toHaveLength(1));
  expect(api.find("PATCH", "/v1/projects/p1/boards/b1/columns/c2")[0].body).toEqual({ linear_states: { "team-eng": "st-progress" } });
});

test("workflow events can move to a chosen column and preserve an entry prompt", async () => {
  const api = setup({ "PATCH /v1/projects/:project/boards/:board/columns/:column": detail() });
  renderApp("/projects/p1/boards/b1");
  const user = userEvent.setup();
  await user.click(await screen.findByRole("button", { name: "Plan actions" }));
  await user.click(await screen.findByRole("menuitem", { name: "Edit step" }));
  await user.click(await screen.findByRole("checkbox", { name: "Configure workflow events" }));
  expect(screen.getByRole("combobox", { name: "When a card enters action 1" })).toHaveValue("auto_start_agent");
  fireEvent.change(screen.getByRole("combobox", { name: "When the agent finishes action 1" }), { target: { value: "move_to_step" } });
  fireEvent.change(screen.getByRole("combobox", { name: "When the agent finishes destination" }), { target: { value: "c3" } });
  const leaving = screen.getByRole("group", { name: "When a card leaves" });
  await user.click(within(leaving).getByRole("button", { name: "Add action" }));
  fireEvent.click(screen.getByRole("button", { name: "Save step" }));
  await waitFor(() => expect(api.find("PATCH", "/v1/projects/p1/boards/b1/columns/c2")).toHaveLength(1));
  expect(api.find("PATCH", "/v1/projects/p1/boards/b1/columns/c2")[0].body).toMatchObject({
    step: { prompt: "Plan this work." },
    events: {
      on_enter: [{ type: "auto_start_agent" }],
      on_exit: [{ type: "disable_plan_mode" }],
      on_turn_start: [],
      on_turn_complete: [{ type: "move_to_step", column: "c3" }],
    },
  });
});

test("workflow events can be configured without a step prompt", async () => {
  const api = setup({ "PATCH /v1/projects/:project/boards/:board/columns/:column": detail() });
  renderApp("/projects/p1/boards/b1");
  const user = userEvent.setup();
  await user.click(await screen.findByRole("button", { name: "Done actions" }));
  await user.click(await screen.findByRole("menuitem", { name: "Add step" }));
  await user.click(await screen.findByRole("checkbox", { name: "Configure workflow events" }));
  const sent = screen.getByRole("group", { name: "When a message is sent" });
  await user.click(within(sent).getByRole("button", { name: "Add action" }));
  fireEvent.change(screen.getByRole("combobox", { name: "When a message is sent action 1" }), { target: { value: "move_to_previous" } });
  fireEvent.click(screen.getByRole("button", { name: "Save step" }));
  await waitFor(() => expect(api.find("PATCH", "/v1/projects/p1/boards/b1/columns/c3")).toHaveLength(1));
  expect(api.find("PATCH", "/v1/projects/p1/boards/b1/columns/c3")[0].body).toMatchObject({
    step: null, events: { on_turn_start: [{ type: "move_to_previous" }] },
  });
});
