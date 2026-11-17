import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, test, vi } from "vitest";
import type { BoardDetail, Card } from "@/api/types";
import { api as apiProject, fakeApi, ios, renderApp, signedIn, thread } from "@/test/fake-api";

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
