import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, test, vi } from "vitest";
import type { Approval, Question } from "@/api/types";
import { accountUiStorageKey, activateAccountStorage } from "@/lib/account-storage";
import { useDrafts } from "@/lib/drafts";
import { useSettings } from "@/lib/settings";
import { drawerOf, useUi } from "@/lib/store";
import * as terminals from "@/lib/terminals";
import { FakeEventSource, fakeApi, machine, me, problem, renderApp, signedIn, thread } from "@/test/fake-api";

const entries = {
  entries: [
    {
      conversation_id: 1,
      entry: {
        id: 4,
        kind: "anastro.approval",
        data: { id: "a1", tool: "bash", summary: "auth-repro$ git push origin fix-auth", status: "pending" },
      },
    },
    {
      conversation_id: 1,
      entry: {
        id: 3,
        kind: "pi.tool-result",
        model: [
          {
            role: "toolResult",
            toolCallId: "c1",
            toolName: "bash",
            isError: false,
            content: [{ type: "text", text: "1 failed" }],
            details: { exit_code: 0, fs_before: "fs_0001", fs_after: "a91c0ffee123456" },
          },
        ],
      },
    },
    {
      conversation_id: 1,
      entry: {
        id: 2,
        kind: "pi.assistant",
        model: [
          {
            role: "assistant",
            content: [
              { type: "text", text: "Plan: 1. reproduce" },
              { type: "toolCall", id: "c1", name: "bash", arguments: { machine: "auth-repro", command: "pnpm test" } },
            ],
          },
        ],
      },
    },
    { conversation_id: 1, entry: { id: 1, kind: "pi.user", model: [{ role: "user", content: "The auth test fails ~1 in 10" }] } },
  ],
  next_before: null,
};

const approval: Approval = {
  id: "a1",
  tool: "bash",
  summary: "auth-repro$ git push origin fix-auth",
  args: {},
  status: "pending",
  requested_at: 0,
};

beforeEach(() => {
  FakeEventSource.instances = [];
  vi.stubGlobal("EventSource", FakeEventSource);
});

function setup(status: "idle" | "running" | "waiting" = "waiting", machines = [machine()], more: Record<string, unknown> = {}) {
  return fakeApi({
    ...signedIn,
    ...more,
    "GET /v1/threads/:id": thread({ status }, { pending_approvals: [approval] }),
    "GET /v1/threads/:id/entries": entries,
    "GET /v1/machines": (c: { query: URLSearchParams }) => (c.query.get("thread") ? machines : []),
    "POST /v1/threads/:id/approvals/:approval": { ...approval, status: "approved" },
    "POST /v1/threads/:id/steer": { submission_id: 1 },
    "POST /v1/threads/:id/messages": { submission_id: 2 },
    "POST /v1/threads/:id/rollback": {},
    "POST /v1/threads/:id/fork": { thread: thread({ id: "t2", title: "Fork" }), machines: [] },
  });
}

test("shows the log as turns, with tool calls, snapshots and the pending approval", async () => {
  const api = setup();
  renderApp("/projects/p1/threads/t1");
  expect(await screen.findByText("The auth test fails ~1 in 10")).toBeInTheDocument();
  expect(screen.getByText("Plan: 1. reproduce")).toBeInTheDocument();
  expect(screen.getByText("pnpm test")).toBeInTheDocument();
  // The committing step opens what it changed.
  expect(screen.getByRole("button", { name: "Diff" })).toBeInTheDocument();
  expect(await screen.findByRole("button", { name: "1 machine" })).toBeInTheDocument();

  // The log says it waits; the composer asks.
  expect(screen.getByText("Waiting for approval:")).toBeInTheDocument();
  const card = screen.getByRole("group", { name: "Command approval" });
  expect(within(card).getByRole("code", { name: "Command" })).toHaveTextContent("auth-repro$ git push origin fix-auth");
  fireEvent.click(screen.getByRole("button", { name: "More approval options" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Always allow in this project" }));
  await waitFor(() => expect(api.find("POST", "/v1/threads/t1/approvals/a1")).toHaveLength(1));
  expect(api.find("POST", "/v1/threads/t1/approvals/a1")[0].body).toEqual({ decision: "approve", remember: true });
});

test("pending approvals wait on top of the composer, oldest first, with how many: Decline or Approve", async () => {
  const second: Approval = { ...approval, id: "a2", tool: "machine_destroy", summary: "destroy auth-repro", requested_at: 1 };
  let pending = [approval, second];
  const api = fakeApi({
    ...signedIn,
    "GET /v1/threads/:id": () => thread({ status: "waiting" }, { pending_approvals: pending }),
    "GET /v1/threads/:id/entries": entries,
    "GET /v1/machines": [],
    "POST /v1/threads/:id/approvals/:approval": () => {
      pending = [second];
      return { ...approval, status: "denied" };
    },
  });
  renderApp("/projects/p1/threads/t1");
  const card = await screen.findByRole("group", { name: "Command approval" });
  expect(within(card).getByText("1/2")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Decline" }));
  await waitFor(() => expect(api.find("POST", "/v1/threads/t1/approvals/a1")).toHaveLength(1));
  expect(api.find("POST", "/v1/threads/t1/approvals/a1")[0].body).toEqual({ decision: "deny", remember: false });

  await waitFor(() => expect(FakeEventSource.instances).toHaveLength(1));
  act(() =>
    FakeEventSource.instances[0].emit("status", { status: "waiting", conversation_id: 1, pending_approvals: [second], branches: [] }),
  );
  const next = await screen.findByRole("group", { name: "Machine change approval" });
  expect(within(next).getByText("machine destroy")).toBeInTheDocument();
  expect(within(next).queryByText("1/2")).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Approve" }));
  await waitFor(() => expect(api.find("POST", "/v1/threads/t1/approvals/a2")).toHaveLength(1));
  expect(api.find("POST", "/v1/threads/t1/approvals/a2")[0].body).toEqual({ decision: "approve", remember: false });
});

test("follows the event stream from the newest entry", async () => {
  setup("idle");
  renderApp("/projects/p1/threads/t1");
  await screen.findByText("The auth test fails ~1 in 10");
  await waitFor(() => expect(FakeEventSource.instances).toHaveLength(1));
  const events = FakeEventSource.instances[0];
  expect(events.url).toBe("/v1/threads/t1/events?after=4");

  act(() => events.emit("entry", { conversation_id: 1, entry: { id: 5, kind: "pi.user", model: [{ role: "user", content: "try again" }] } }));
  expect(await screen.findByText("try again")).toBeInTheDocument();

  act(() =>
    events.emit("live", {
      conversation_id: 1,
      live: { run: {}, generation: { message: { role: "assistant", content: [{ type: "text", text: "Looking at it" }] } } },
    }),
  );
  expect(await screen.findByText("Looking at it")).toBeInTheDocument();

  act(() => events.emit("status", { status: "running", conversation_id: 1, pending_approvals: [], branches: [] }));
  expect(await screen.findByPlaceholderText(/Steer the agent/)).toBeInTheDocument();
  expect(screen.queryByRole("group", { name: "Command approval" })).not.toBeInTheDocument();
});

test.each([
  ["Approve", "approve", "approved", "Approved"],
  ["Decline", "deny", "denied", "Denied"],
] as const)("%s shows the actual decision, command and author in the timeline", async (button, decision, status, label) => {
  const api = setup();
  renderApp("/projects/p1/threads/t1");
  fireEvent.click(await screen.findByRole("button", { name: button }));
  await waitFor(() => expect(api.find("POST", "/v1/threads/t1/approvals/a1")).toHaveLength(1));
  expect(api.find("POST", "/v1/threads/t1/approvals/a1")[0].body).toEqual({ decision, remember: false });
  await waitFor(() => expect(FakeEventSource.instances).toHaveLength(1));
  act(() => {
    FakeEventSource.instances[0].emit("entry", {
      conversation_id: 1,
      entry: { id: 5, kind: "anastro.approval-decision", data: { id: "a1", decision: status, by: "user:frank" } },
    });
    FakeEventSource.instances[0].emit("status", { status: "running", conversation_id: 1, pending_approvals: [], branches: [] });
  });
  expect(await screen.findByText(new RegExp(`^${label}`))).toHaveTextContent(`${label} ${approval.summary} · user:frank`);
  expect(screen.queryByText(label === "Approved" ? /^Denied/ : /^Approved/)).not.toBeInTheDocument();
  expect(screen.queryByRole("group", { name: "Command approval" })).not.toBeInTheDocument();
});

test("Enter sends when idle; when busy it steers, ⌘Enter queues and ⌥Enter interrupts", async () => {
  const api = setup("idle");
  const view = renderApp("/projects/p1/threads/t1");
  const box = await screen.findByRole("textbox", { name: "Message" });
  fireEvent.change(box, { target: { value: "and the e2e ones" } });
  fireEvent.keyDown(box, { key: "Enter", shiftKey: true });
  expect(api.find("POST", "/v1/threads/t1/messages")).toHaveLength(0);
  fireEvent.keyDown(box, { key: "Enter" });
  await waitFor(() => expect(api.find("POST", "/v1/threads/t1/messages")).toHaveLength(1));
  expect(api.find("POST", "/v1/threads/t1/messages")[0].body).toMatchObject({ message: "and the e2e ones" });
  expect(box).toHaveValue("");
  view.unmount();

  const busy = setup("running");
  renderApp("/projects/p1/threads/t1");
  const steer = await screen.findByPlaceholderText(/Steer the agent/);
  const say = async (text: string, keys: object, n: number) => {
    fireEvent.change(steer, { target: { value: text } });
    fireEvent.keyDown(steer, { key: "Enter", ...keys });
    await waitFor(() => expect(busy.find("POST", "/v1/threads/t1/steer")).toHaveLength(n));
  };
  await say("stop, wrong file", { altKey: true }, 1);
  await say("also check CI", {}, 2);
  await say("then deploy", { ctrlKey: true }, 3);
  expect(busy.find("POST", "/v1/threads/t1/steer").map((c) => c.body)).toMatchObject([
    { message: "stop, wrong file", mode: "interrupt" },
    { message: "also check CI", mode: "next_round" },
    { message: "then deploy", mode: "queue" },
  ]);
});

test("⌘⌥Enter sends and opens a new thread's draft", async () => {
  const api = setup("idle");
  const { router } = renderApp("/projects/p1/threads/t1");
  const box = await screen.findByRole("textbox", { name: "Message" });
  fireEvent.change(box, { target: { value: "wrap up" } });
  fireEvent.keyDown(box, { key: "Enter", metaKey: true, altKey: true });
  await waitFor(() => expect(api.find("POST", "/v1/threads/t1/messages")).toHaveLength(1));
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p1"));
});

test("with ⌘Enter to send, Enter breaks the line", async () => {
  useUi.getState().setSendKey("mod-enter");
  const api = setup("idle");
  renderApp("/projects/p1/threads/t1");
  const box = await screen.findByRole("textbox", { name: "Message" });
  fireEvent.change(box, { target: { value: "one more" } });
  fireEvent.keyDown(box, { key: "Enter" });
  expect(api.find("POST", "/v1/threads/t1/messages")).toHaveLength(0);
  fireEvent.keyDown(box, { key: "Enter", ctrlKey: true });
  await waitFor(() => expect(api.find("POST", "/v1/threads/t1/messages")).toHaveLength(1));
});

test("a message shows as soon as it's sent, a steer waiting to be read; a queued one in the queue, saving", async () => {
  let reply: (v: unknown) => void = () => {};
  const queued = fakeApi({
    ...signedIn,
    "GET /v1/threads/:id": thread({ status: "running" }, { pending_approvals: [approval] }),
    "GET /v1/threads/:id/entries": entries,
    "GET /v1/machines": [],
    "POST /v1/threads/:id/steer": (c: { body: unknown }) =>
      (c.body as { mode: string }).mode === "queue" ? new Promise((r) => (reply = r)) : { submission_id: 1 },
  });
  renderApp("/projects/p1/threads/t1");
  const box = await screen.findByPlaceholderText(/Steer the agent/);
  fireEvent.change(box, { target: { value: "check CI too" } });
  fireEvent.keyDown(box, { key: "Enter" });
  expect(await screen.findByText("check CI too")).toBeInTheDocument();
  expect(screen.getByText("Steer · waiting to be read")).toBeInTheDocument();
  await waitFor(() => expect(queued.find("POST", "/v1/threads/t1/steer")).toHaveLength(1));
  fireEvent.change(box, { target: { value: "then deploy" } });
  fireEvent.keyDown(box, { key: "Enter", ctrlKey: true });
  const region = await screen.findByRole("region", { name: "1 queued message" });
  expect(within(region).getByText("then deploy")).toBeInTheDocument();
  expect(within(region).getByText("Saving")).toBeInTheDocument();
  await waitFor(() => expect(queued.find("POST", "/v1/threads/t1/steer")).toHaveLength(2));
  act(() => reply({ submission_id: 2 }));
  await waitFor(() => expect(screen.queryByRole("region", { name: "1 queued message" })).not.toBeInTheDocument());
});

test("with follow-ups set to queue, Enter queues while the thread works and ⌘Enter steers", async () => {
  useUi.setState({ followUp: "queue" });
  const busy = fakeApi({
    ...signedIn,
    "GET /v1/threads/:id": thread({ status: "running" }),
    "GET /v1/threads/:id/entries": entries,
    "GET /v1/machines": [],
    "POST /v1/threads/:id/steer": { submission_id: 1 },
  });
  renderApp("/projects/p1/threads/t1");
  const box = await screen.findByPlaceholderText(/Queue a message for after this run/);
  fireEvent.change(box, { target: { value: "then deploy" } });
  fireEvent.keyDown(box, { key: "Enter" });
  await waitFor(() => expect(busy.find("POST", "/v1/threads/t1/steer")).toHaveLength(1));
  fireEvent.change(box, { target: { value: "also check CI" } });
  fireEvent.keyDown(box, { key: "Enter", ctrlKey: true });
  await waitFor(() => expect(busy.find("POST", "/v1/threads/t1/steer")).toHaveLength(2));
  expect(busy.find("POST", "/v1/threads/t1/steer").map((c) => c.body)).toMatchObject([
    { message: "then deploy", mode: "queue" },
    { message: "also check CI", mode: "next_round" },
  ]);
});

test("while an approval waits, Enter steers whatever the follow-up setting, declining it to redirect the agent", async () => {
  useUi.setState({ followUp: "queue" });
  const busy = setup("waiting");
  renderApp("/projects/p1/threads/t1");
  const box = await screen.findByPlaceholderText(/Steer the agent/);
  fireEvent.change(box, { target: { value: "use the staging DB instead" } });
  fireEvent.keyDown(box, { key: "Enter" });
  await waitFor(() => expect(busy.find("POST", "/v1/threads/t1/steer")).toHaveLength(1));
  expect(busy.find("POST", "/v1/threads/t1/steer")[0].body).toMatchObject({ message: "use the staging DB instead", mode: "next_round" });
  useUi.setState({ followUp: "steer" });
});

test("rolls back to an entry and forks from one", async () => {
  const api = setup("idle");
  const { router } = renderApp("/projects/p1/threads/t1");
  await screen.findByText("The auth test fails ~1 in 10");
  // Your first message has nothing before it to edit from, so it rolls back to itself.
  expect(screen.queryByRole("button", { name: "Edit from here" })).not.toBeInTheDocument();
  fireEvent.click(screen.getAllByRole("button", { name: "Roll back to here" })[0]);
  const dialog = await screen.findByRole("dialog", { name: "Roll back to here?" });
  expect(dialog).toHaveTextContent("Roll the conversation and its machines back to here.");
  expect(api.find("POST", "/v1/threads/t1/rollback")).toHaveLength(0);
  fireEvent.click(within(dialog).getByRole("button", { name: "Roll back" }));
  await waitFor(() => expect(api.find("POST", "/v1/threads/t1/rollback")).toHaveLength(1));
  expect(api.find("POST", "/v1/threads/t1/rollback")[0].body).toEqual({ to_entry: 1 });

  fireEvent.click(screen.getAllByRole("button", { name: "Fork from here" })[1]);
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p1/threads/t2"));
  expect(api.find("POST", "/v1/threads/t1/fork")[0].body).toEqual({ at_entry: 2 });
});

test("Edit from here rolls back to before your message and puts it back in the composer", async () => {
  const user = (id: number, content: unknown) => ({ conversation_id: 1, entry: { id, kind: "pi.user", model: [{ role: "user", content }] } });
  const api = fakeApi({
    ...signedIn,
    "GET /v1/threads/:id": thread(),
    "POST /v1/threads/:id/rollback": {},
    "GET /v1/threads/:id/entries": {
      entries: [
        user(3, [
          { type: "text", text: "now the e2e ones" },
          { type: "text", text: "notes.md\n```\nhi\n```" },
          { type: "image", data: "/9j/", mimeType: "image/jpeg" },
        ]),
        ...entries.entries.slice(1),
      ],
      next_before: null,
    },
  });
  renderApp("/projects/p1/threads/t1");
  await screen.findByText("now the e2e ones");
  fireEvent.click(screen.getByRole("button", { name: "Edit from here" }));
  const dialog = await screen.findByRole("dialog", { name: "Edit from here?" });
  fireEvent.click(within(dialog).getByRole("button", { name: "Roll back and edit" }));
  await waitFor(() => expect(api.find("POST", "/v1/threads/t1/rollback")).toHaveLength(1));
  expect(api.find("POST", "/v1/threads/t1/rollback")[0].body).toEqual({ to_entry: 2 });
  await waitFor(() => expect(screen.getByRole("textbox", { name: "Message" })).toHaveValue("now the e2e ones"));
  expect(useDrafts.getState().files.t1).toEqual([
    { name: "notes.md", media_type: "text/plain", data: btoa("hi\n") },
    { name: "image-1.jpeg", media_type: "image/jpeg", data: "/9j/" },
  ]);
});

test.each([1, 2])("says which new machine is starting at generation %i, and where", async (generation) => {
  setup("idle", [machine({ state: generation === 1 ? "pending" : "starting", generation, node: "cp2", running_since: null })]);
  renderApp("/projects/p1/threads/t1");
  expect(await screen.findByRole("status")).toHaveTextContent("Starting auth-repro");
  fireEvent.click(screen.getByRole("button", { name: "Machine startup details" }));
  expect(await screen.findByText("Host cp2")).toBeInTheDocument();
});

test.each([3, 4])("says which machine is resuming at generation %i, and where", async (generation) => {
  setup("idle", [machine({ state: generation === 3 ? "pending" : "starting", generation, node: "cp2", running_since: null })]);
  renderApp("/projects/p1/threads/t1");
  expect(await screen.findByRole("status")).toHaveTextContent("Resuming auth-repro");
});

test("summarizes multiple machine starts and keeps individual placement in the details", async () => {
  const machines = [
    ...Array.from({ length: 5 }, (_, i) => machine({ id: `m${i}`, name: `round4-vm-${i + 1}`, state: "starting", node: i === 4 ? "w1" : "w2" })),
    machine({ id: "ready", name: "ready-vm", state: "running" }),
  ];
  setup("idle", machines);
  renderApp("/projects/p1/threads/t1");
  const status = await screen.findByRole("status");
  expect(status).toHaveTextContent("Starting 5 machines");
  expect(status).not.toHaveTextContent("round4-vm");
  fireEvent.click(screen.getByRole("button", { name: "Machine startup details" }));
  const details = await screen.findByRole("list", { name: "Starting and resuming machines" });
  expect(within(details).getAllByRole("listitem")).toHaveLength(5);
  expect(within(details).getByText("round4-vm-5")).toBeInTheDocument();
  expect(within(details).getByText("Host w1")).toBeInTheDocument();
  expect(within(details).queryByText("ready-vm")).toBeNull();
});

test("the panel opens on the thread as it was left; a drag keeps its width when it ends", async () => {
  activateAccountStorage(window.location.origin, me.id, me.device);
  useUi.setState({ threads: { t1: { tabs: [{ id: "files", kind: "files" }], tab: "files", machine: "m1", width: 600 } } });
  vi.stubGlobal("innerWidth", 1600);
  setup("idle");
  renderApp("/projects/p1/threads/t1");
  expect(await screen.findByRole("tab", { name: "Files" })).toHaveAttribute("aria-selected", "true");
  const panel = screen.getByRole("complementary", { name: "Inspector" });
  expect(panel).toHaveStyle({ width: "600px" });

  Element.prototype.setPointerCapture = () => {};
  const handle = screen.getByRole("separator", { name: "Resize the panel" });
  fireEvent.pointerDown(handle, { clientX: 1000, pointerId: 1 });
  fireEvent.pointerMove(handle, { clientX: 900, pointerId: 1 });
  expect(panel).toHaveStyle({ width: "700px" });
  expect(useUi.getState().threads.t1.width).toBe(600);
  fireEvent.pointerUp(handle, { clientX: 900, pointerId: 1 });
  expect(useUi.getState().threads.t1.width).toBe(700);
  expect(JSON.parse(localStorage.getItem(accountUiStorageKey(window.location.origin, "u1", me.device))!).state.threads.t1).toMatchObject({
    tab: "files",
    machine: "m1",
    tabs: [{ id: "files", kind: "files" }],
    width: 700,
  });
});

test("the panel maximizes over the chat, per thread, until it's restored or hidden", async () => {
  activateAccountStorage(window.location.origin, me.id, me.device);
  useUi.setState({ panel: { open: true, width: 540 }, threads: { t1: { tabs: [{ id: "machine", kind: "machine" }], tab: "machine", machine: "m1", width: 600 } } });
  vi.stubGlobal("innerWidth", 1600);
  setup("idle");
  renderApp("/projects/p1/threads/t1");
  const panel = await screen.findByRole("complementary", { name: "Inspector" });
  const chat = document.querySelector("main")!;
  fireEvent.click(screen.getByRole("button", { name: "Maximize panel" }));
  expect(chat).toHaveAttribute("data-chat-column-maximized-away", "true");
  expect(chat).toHaveClass("w-0");
  expect(panel).toHaveClass("flex-1");
  expect(panel.style.width).toBe("");
  expect(screen.queryByRole("separator", { name: "Resize the panel" })).not.toBeInTheDocument();
  expect(useUi.getState().threads.t1).toMatchObject({ maximized: true, width: 600 });

  fireEvent.click(screen.getByRole("button", { name: "Restore panel size" }));
  expect(chat).toHaveAttribute("data-chat-column-maximized-away", "false");
  expect(panel).toHaveStyle({ width: "600px" });

  // Hiding the panel restores it.
  fireEvent.click(screen.getByRole("button", { name: "Maximize panel" }));
  act(() => useUi.getState().togglePanel());
  act(() => useUi.getState().togglePanel());
  expect(await screen.findByRole("button", { name: "Maximize panel" })).toHaveAttribute("aria-pressed", "false");
  expect(document.querySelector("main")).toHaveAttribute("data-chat-column-maximized-away", "false");
});

test("on a narrow screen the panel slides over the chat, and closes with Escape", async () => {
  let narrow = true;
  const listeners = new Set<() => void>();
  vi.stubGlobal("matchMedia", (query: string) => ({
    get matches() {
      return query === "(max-width: 980px)" && narrow;
    },
    addEventListener: (_: string, fn: () => void) => listeners.add(fn),
    removeEventListener: (_: string, fn: () => void) => listeners.delete(fn),
  }));
  activateAccountStorage(window.location.origin, me.id, me.device);
  useUi.setState({ panel: { open: true, width: 540 }, threads: { t1: { tabs: [{ id: "machine", kind: "machine" }], tab: "machine", machine: "m1", width: 600, maximized: true } } });
  setup("idle");
  renderApp("/projects/p1/threads/t1");
  const sheet = await screen.findByRole("dialog", { name: "Inspector" });
  expect(sheet).toHaveAttribute("data-preview-panel-mode", "sheet");
  expect(within(sheet).getByRole("tab", { name: "Machine" })).toBeInTheDocument();
  expect(within(sheet).queryByRole("button", { name: /Maximize panel|Restore panel size/ })).not.toBeInTheDocument();
  expect(screen.queryByRole("complementary", { name: "Inspector" })).not.toBeInTheDocument();
  expect(document.querySelector("main")).toHaveAttribute("data-chat-column-maximized-away", "false");

  fireEvent.keyDown(sheet, { key: "Escape" });
  await waitFor(() => expect(useUi.getState().panel.open).toBe(false));
  await waitFor(() => expect(screen.queryByRole("dialog", { name: "Inspector" })).not.toBeInTheDocument());

  // Wider again, it's beside the chat.
  narrow = false;
  act(() => listeners.forEach((fn) => fn()));
  act(() => useUi.getState().togglePanel());
  expect(await screen.findByRole("complementary", { name: "Inspector" })).toBeInTheDocument();
});

describe("a run that ends with changes opens the Diff tab, once Settings → Diff says to", () => {
  beforeEach(() => useSettings.setState({ proactiveDiff: true }));
  const change = (path: string) => ({ path, change: "modified", kind: "file", content: true });
  async function run(files: number, during?: () => void) {
    const api = setup("running", [machine()], {
      "GET /v1/machines/:id/diff": { from: "a91c0ffee123456", to: "fs_3", changes: Array.from({ length: files }, (_, i) => change(`f${i}.ts`)), diff: "" },
    });
    renderApp("/projects/p1/threads/t1");
    await screen.findByText("The auth test fails ~1 in 10");
    await waitFor(() => expect(FakeEventSource.instances).toHaveLength(1));
    await waitFor(() => expect(useUi.getState().inspector).toEqual({ tab: null, machine: "m1" }));
    const events = FakeEventSource.instances[0];
    during?.();
    act(() => {
      events.emit("entry", { conversation_id: 1, entry: { id: 5, kind: "pi.user", model: [{ role: "user", content: "now fix it" }] } });
      events.emit("entry", {
        conversation_id: 1,
        entry: { id: 6, kind: "pi.assistant", model: [{ role: "assistant", content: [{ type: "toolCall", id: "c2", name: "bash", arguments: { machine: "auth-repro", command: "sed -i s/a/b/ *.ts" } }] }] },
      });
      events.emit("entry", {
        conversation_id: 1,
        entry: { id: 7, kind: "pi.tool-result", model: [{ role: "toolResult", toolCallId: "c2", toolName: "bash", content: [], details: { exit_code: 0, fs_before: "a91c0ffee123456", fs_after: "fs_3" } }] },
      });
    });
    act(() => events.emit("status", { status: "idle", conversation_id: 1, pending_approvals: [], branches: [] }));
    return api;
  }

  test("of 3 files or more, at the machine's latest turn", async () => {
    const api = await run(3);
    await waitFor(() => expect(useUi.getState().inspector).toEqual({ tab: "diff", machine: "m1" }));
    expect(useUi.getState().tabs).toEqual([{ id: "diff", kind: "diff" }]);
    expect(useUi.getState().panel.open).toBe(true);
    expect(useUi.getState().diff).toBeUndefined();
    expect(api.find("GET", "/v1/machines/m1/diff").map((c) => c.query.toString())).toContain("from=a91c0ffee123456&to=fs_3");
  });

  test("not for a small change", async () => {
    const api = await run(2);
    await waitFor(() => expect(api.find("GET", "/v1/machines/m1/diff").some((c) => c.query.get("to") === "fs_3")).toBe(true));
    expect(useUi.getState().inspector.tab).toBeNull();
  });

  test("not when you hid the panel during the run", async () => {
    const api = await run(3, () => act(() => useUi.getState().togglePanel()));
    await waitFor(() => expect(api.find("GET", "/v1/machines/m1/diff").some((c) => c.query.get("to") === "fs_3")).toBe(true));
    await new Promise((r) => setTimeout(r, 20));
    expect(useUi.getState().panel.open).toBe(false);
    expect(useUi.getState().inspector.tab).toBeNull();
  });
});

describe("queued messages", () => {
  const queued = [
    { id: 7, message: "then deploy", attachments: [{ name: "notes.md", media_type: "text/markdown" }], created_at: "2026-01-01T00:00:00Z" },
    { id: 8, message: "and tell me", attachments: [], created_at: "2026-01-01T00:00:01Z" },
  ];
  const queueApi = (more: Record<string, unknown> = {}) =>
    fakeApi({
      ...signedIn,
      "GET /v1/threads/:id": thread({ status: "running" }, { queued }),
      "GET /v1/threads/:id/entries": entries,
      "GET /v1/machines": [],
      "POST /v1/threads/:id/queue/:queued/steer": { submission_id: 9 },
      "DELETE /v1/threads/:id/queue/:queued": thread({ status: "running" }, { queued: queued.slice(1) }),
      "PATCH /v1/threads/:id/queue/:queued": thread({ status: "running" }, { queued: [queued[1], queued[0]] }),
      ...more,
    });

  test("wait at the end of the timeline, each dashed with Send now and Remove", async () => {
    const api = queueApi();
    renderApp("/projects/p1/threads/t1");
    const region = await screen.findByRole("region", { name: "2 queued messages" });
    const first = within(region).getByRole("listitem", { name: "Queued message 1 of 2, not sent" });
    expect(within(first).getByText("then deploy")).toBeInTheDocument();
    expect(within(first).getByText("notes.md")).toBeInTheDocument();
    fireEvent.click(within(first).getByRole("button", { name: "Send now" }));
    await waitFor(() => expect(api.find("POST", "/v1/threads/t1/queue/7/steer")).toHaveLength(1));
    fireEvent.click(within(first).getByRole("button", { name: "Remove queued message" }));
    await waitFor(() => expect(api.find("DELETE", "/v1/threads/t1/queue/7")).toHaveLength(1));
    expect(await screen.findByRole("region", { name: "1 queued message" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Reorder/ })).not.toBeInTheDocument();
  });

  test("a long queue shows its first two, and the rest on asking", async () => {
    const four = [7, 8, 9, 10].map((id) => ({ id, message: `step ${id}`, attachments: [], created_at: "2026-01-01T00:00:00Z" }));
    queueApi({ "GET /v1/threads/:id": thread({ status: "running" }, { queued: four }) });
    renderApp("/projects/p1/threads/t1");
    const region = await screen.findByRole("region", { name: "4 queued messages" });
    expect(within(region).getAllByRole("listitem")).toHaveLength(2);
    fireEvent.click(within(region).getByRole("button", { name: "Show all 4 queued" }));
    expect(within(region).getAllByRole("listitem")).toHaveLength(4);
    fireEvent.click(within(region).getByRole("button", { name: "Show fewer" }));
    expect(within(region).getAllByRole("listitem")).toHaveLength(2);
  });

  test("Send now only while the thread works", async () => {
    queueApi({ "GET /v1/threads/:id": thread({ status: "idle" }, { queued }) });
    renderApp("/projects/p1/threads/t1");
    const region = await screen.findByRole("region", { name: "2 queued messages" });
    expect(within(region).queryByRole("button", { name: "Send now" })).not.toBeInTheDocument();
    expect(within(region).getAllByRole("button", { name: "Edit queued message" })).toHaveLength(2);
  });

  test("edit in the composer, which updates the message and leaves your draft alone", async () => {
    const api = queueApi();
    renderApp("/projects/p1/threads/t1");
    const first = await screen.findByRole("listitem", { name: "Queued message 1 of 2, not sent" });
    act(() => useUi.getState().setDraft("t1", "my own draft"));
    fireEvent.click(within(first).getByRole("button", { name: "Edit queued message" }));
    const box = screen.getByRole("textbox", { name: "Message" });
    expect(box).toHaveValue("then deploy");
    expect(screen.getByRole("listitem", { name: "Queued message 1 of 2, not sent" })).toHaveAttribute("aria-current", "true");
    // It keeps its attachment until you drop it.
    fireEvent.click(screen.getByRole("button", { name: "Remove notes.md" }));
    fireEvent.change(box, { target: { value: "then deploy to staging" } });
    expect(screen.getByRole("button", { name: "Update queued message" })).toBeEnabled();
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() => expect(api.find("PATCH", "/v1/threads/t1/queue/7")).toHaveLength(1));
    expect(api.find("PATCH", "/v1/threads/t1/queue/7")[0].body).toEqual({ message: "then deploy to staging", keep_attachments: [] });
    await waitFor(() => expect(screen.getByRole("textbox", { name: "Message" })).toHaveValue("my own draft"));
    expect(api.find("POST", "/v1/threads/t1/steer")).toHaveLength(0);
  });

  test("Cancel ends the edit; ⌥↑ edits the last one, ⌘⇧Enter steers with the first", async () => {
    const api = queueApi();
    renderApp("/projects/p1/threads/t1");
    const box = await screen.findByRole("textbox", { name: "Message" });
    await screen.findByRole("region", { name: "2 queued messages" });
    fireEvent.keyDown(box, { key: "ArrowUp", altKey: true });
    expect(screen.getByRole("textbox", { name: "Message" })).toHaveValue("and tell me");
    fireEvent.click(screen.getByRole("button", { name: "Cancel editing queued message" }));
    expect(screen.getByRole("textbox", { name: "Message" })).toHaveValue("");
    expect(screen.queryByRole("button", { name: "Update queued message" })).not.toBeInTheDocument();

    fireEvent.keyDown(screen.getByRole("textbox", { name: "Message" }), { key: "Enter", metaKey: true, ctrlKey: true, shiftKey: true });
    await waitFor(() => expect(api.find("POST", "/v1/threads/t1/queue/7/steer")).toHaveLength(1));
    expect(api.find("POST", "/v1/threads/t1/steer")).toHaveLength(0);
  });

  test("one that started before you saved can't be updated", async () => {
    queueApi({ "PATCH /v1/threads/:id/queue/:queued": problem(409, "message 8 isn't queued any more: it has started") });
    renderApp("/projects/p1/threads/t1");
    const second = await screen.findByRole("listitem", { name: "Queued message 2 of 2, not sent" });
    fireEvent.click(within(second).getByRole("button", { name: "Edit queued message" }));
    fireEvent.keyDown(screen.getByRole("textbox", { name: "Message" }), { key: "Enter" });
    expect(await screen.findByText("message 8 isn't queued any more: it has started")).toBeInTheDocument();
    expect(screen.getByRole("textbox", { name: "Message" })).toHaveValue("and tell me");
  });
});

test("five attached machines share one header picker and the panel has one toggle", async () => {
  setup("waiting", Array.from({ length: 5 }, (_, i) => machine({ id: `m${i + 1}`, name: `os-check-${i + 1}` })));
  renderApp("/projects/p1/threads/t1");
  const picker = await screen.findByRole("button", { name: "5 machines" });
  act(() => useUi.getState().setPanel({ open: true }));
  const header = picker.closest("header")!;
  expect(within(header).queryByRole("button", { name: /os-check/ })).not.toBeInTheDocument();
  expect(screen.getAllByRole("button", { name: "Toggle right panel" })).toHaveLength(1);
  expect(within(header).queryByRole("button", { name: "Toggle right panel" })).not.toBeInTheDocument();

  const user = userEvent.setup();
  await user.click(picker);
  const machines = await screen.findByRole("dialog", { name: "Attached machines" });
  expect(within(machines).getAllByRole("button", { name: /os-check-.*running on cp1/ })).toHaveLength(5);
  await user.keyboard("{Escape}");

  await user.click(screen.getByRole("button", { name: "Toggle right panel" }));
  expect(within(header).getByRole("button", { name: "Toggle right panel" })).toBeInTheDocument();
  expect(screen.getAllByRole("button", { name: "Toggle right panel" })).toHaveLength(1);
  await user.click(screen.getByRole("button", { name: "Toggle right panel" }));
  expect(within(header).queryByRole("button", { name: "Toggle right panel" })).not.toBeInTheDocument();
  expect(screen.getAllByRole("button", { name: "Toggle right panel" })).toHaveLength(1);
});

test("a machine chip's menu shows it in the panel, spins it down, and detaches it from the thread", async () => {
  const api = setup("idle", [machine()], {
    "POST /v1/machines/:id/spin-down": machine({ desired_state: "stopped" }),
    "POST /v1/machines/:id/detach": machine({ thread: null }),
  });
  renderApp("/projects/p1/threads/t1");
  fireEvent.click(await screen.findByRole("button", { name: "1 machine" }));
  const chip = await screen.findByRole("button", { name: /auth-repro.*running on cp1/ });

  fireEvent.click(chip);
  fireEvent.click(await screen.findByRole("menuitem", { name: "Show in panel" }));
  await waitFor(() => expect(useUi.getState().panel.open).toBe(true));
  expect(useUi.getState().inspector.machine).toBe("m1");

  fireEvent.click(chip);
  expect(await screen.findByRole("menuitem", { name: "Open terminal" })).not.toHaveAttribute("aria-disabled", "true");
  fireEvent.click(screen.getByRole("menuitem", { name: "Spin down" }));
  await waitFor(() => expect(api.find("POST", "/v1/machines/m1/spin-down")).toHaveLength(1));

  // Detaching leaves it running in the project, so it isn't confirmed.
  fireEvent.click(chip);
  fireEvent.click(await screen.findByRole("menuitem", { name: "Detach from thread" }));
  await waitFor(() => expect(api.find("POST", "/v1/machines/m1/detach")).toHaveLength(1));
  expect(screen.getByRole("dialog", { name: "Attached machines" })).toBeInTheDocument();
});

test("the header's breadcrumb leads to the project and the thread this was forked from", async () => {
  fakeApi({
    ...signedIn,
    "GET /v1/threads/:id": (_: unknown, p: Record<string, string>) =>
      p.id === "t1" ? thread({ forked_from: "t0", forked_at_entry: 1 }) : thread({ id: "t0", title: "The original" }),
    "GET /v1/threads/:id/entries": entries,
  });
  const { router } = renderApp("/projects/p1/threads/t1");
  const crumbs = await screen.findByRole("navigation", { name: "Thread breadcrumb" });
  fireEvent.click(await within(crumbs).findByRole("button", { name: "Open parent thread: The original" }));
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p1/threads/t0"));
  fireEvent.click(await within(screen.getByRole("main")).findByRole("button", { name: "New thread in api-server" }));
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p1"));
});

test("the title opens the thread's actions, as the sidebar's: copy, regenerate the title, fork, archive", async () => {
  const writeText = vi.fn(async () => {});
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
  const api = setup("idle", [machine()], {
    "POST /v1/threads/:id/archive": thread({ status: "archived" }),
    "POST /v1/threads/:id/regenerate-title": thread({ title: "Auth test flake" }),
  });
  renderApp("/projects/p1/threads/t1");
  const title = await screen.findByRole("button", { name: "Thread actions for Fix flaky auth test" });
  expect(screen.queryByRole("button", { name: "Archive" })).not.toBeInTheDocument();

  const copy = async (what: string) => {
    fireEvent.click(title);
    fireEvent.click(await screen.findByRole("menuitem", { name: "Copy" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: new RegExp(`^${what}(?! ID)`) }));
  };
  await copy("Thread ID");
  expect(writeText).toHaveBeenCalledWith("t1");
  // A toast says so, as T3 Code's.
  expect(await screen.findByText("Thread ID copied")).toBeInTheDocument();
  await copy("Link");
  expect(writeText).toHaveBeenLastCalledWith(`${window.location.origin}/projects/p1/threads/t1`);
  await copy("Thread");
  expect(writeText).toHaveBeenLastCalledWith(`[Fix flaky auth test](${window.location.origin}/projects/p1/threads/t1)`);
  // ⌘⇧C copies the same.
  writeText.mockClear();
  fireEvent.keyDown(window, { code: "KeyC", key: "C", metaKey: true, ctrlKey: true, shiftKey: true });
  expect(writeText).toHaveBeenCalledWith(`[Fix flaky auth test](${window.location.origin}/projects/p1/threads/t1)`);

  // A right-click on the header opens the same menu.
  fireEvent.contextMenu(screen.getByRole("navigation", { name: "Thread breadcrumb" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Regenerate title" }));
  await waitFor(() => expect(api.find("POST", "/v1/threads/t1/regenerate-title")).toHaveLength(1));
  expect(await screen.findByRole("button", { name: "Thread actions for Auth test flake" })).toBeInTheDocument();

  const renamed = screen.getByRole("button", { name: "Thread actions for Auth test flake" });
  fireEvent.click(renamed);
  fireEvent.click(await screen.findByRole("menuitem", { name: "Archive thread" }));
  const dialog = await screen.findByRole("dialog", { name: "Archive this thread?" });
  expect(api.find("POST", "/v1/threads/t1/archive")).toHaveLength(0);
  fireEvent.click(within(dialog).getByRole("button", { name: "Archive" }));
  await waitFor(() => expect(api.find("POST", "/v1/threads/t1/archive")).toHaveLength(1));
  // Archived, it can't be forked.
  fireEvent.click(await screen.findByRole("button", { name: /^Thread actions for/ }));
  await screen.findByRole("menuitem", { name: "Delete thread" });
  expect(screen.queryByRole("menuitem", { name: "Fork thread" })).not.toBeInTheDocument();
});

test("Fork thread, in the header's menu, forks from the latest entry", async () => {
  const api = setup("idle", [machine()]);
  const { router } = renderApp("/projects/p1/threads/t1");
  fireEvent.click(await screen.findByRole("button", { name: "Thread actions for Fix flaky auth test" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Fork thread" }));
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p1/threads/t2"));
  expect(api.find("POST", "/v1/threads/t1/fork")[0].body).toEqual({ at_entry: 4 });
});

test("Delete thread asks first, offers to destroy its machines, and goes to the project's next thread", async () => {
  const api = setup("running", [machine()], {
    "GET /v1/threads": [thread().thread, thread({ id: "t2", title: "Release notes" }).thread],
    "DELETE /v1/threads/:id": { id: "t1", detached: [], destroyed: ["m1"] },
  });
  const { router } = renderApp("/projects/p1/threads/t1");
  const title = await screen.findByRole("button", { name: "Thread actions for Fix flaky auth test" });

  // A running thread can't be archived, but can be deleted: that stops it.
  fireEvent.click(title);
  expect(await screen.findByRole("menuitem", { name: "Archive thread" })).toHaveAttribute("aria-disabled", "true");
  fireEvent.click(screen.getByRole("menuitem", { name: "Delete thread" }));
  const dialog = await screen.findByRole("dialog", { name: 'Delete thread "Fix flaky auth test"?' });
  expect(within(dialog).getByText(/permanently clears conversation history/)).toBeInTheDocument();
  expect(await within(dialog).findByText(/Its machines \(auth-repro\) are detached and keep running/)).toBeInTheDocument();
  fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  expect(api.find("DELETE", "/v1/threads/t1")).toHaveLength(0);

  fireEvent.click(title);
  fireEvent.click(await screen.findByRole("menuitem", { name: "Delete thread" }));
  const again = await screen.findByRole("dialog", { name: 'Delete thread "Fix flaky auth test"?' });
  fireEvent.click(await within(again).findByRole("switch", { name: "Destroy its machines too" }));
  fireEvent.click(within(again).getByRole("button", { name: "Delete" }));
  await waitFor(() => expect(api.find("DELETE", "/v1/threads/t1")).toHaveLength(1));
  expect(api.find("DELETE", "/v1/threads/t1")[0].query.get("destroy_machines")).toBe("true");
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p1/threads/t2"));
});

test("double-clicking the title, or Rename thread, renames it: Enter saves, Escape doesn't, blank is refused", async () => {
  const api = setup("idle", [machine()], {
    "PATCH /v1/threads/:id": (c: { body: { title: string } }) => thread({ title: c.body.title }),
  });
  renderApp("/projects/p1/threads/t1");
  const title = await screen.findByRole("button", { name: "Thread actions for Fix flaky auth test" });
  fireEvent.doubleClick(title);
  let field = await screen.findByRole("textbox", { name: "Thread title" });
  expect(field).toHaveValue("Fix flaky auth test");
  fireEvent.change(field, { target: { value: "Not this" } });
  fireEvent.keyDown(field, { key: "Escape" });
  expect(screen.queryByRole("textbox", { name: "Thread title" })).not.toBeInTheDocument();
  expect(api.find("PATCH", "/v1/threads/t1")).toHaveLength(0);

  fireEvent.click(screen.getByRole("button", { name: "Thread actions for Fix flaky auth test" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Rename thread" }));
  field = await screen.findByRole("textbox", { name: "Thread title" });
  fireEvent.change(field, { target: { value: "   " } });
  fireEvent.keyDown(field, { key: "Enter" });
  const notice = await screen.findByRole("alert");
  expect(notice).toHaveTextContent("Thread title cannot be empty");
  fireEvent.click(within(notice).getByRole("button", { name: "Dismiss" }));
  expect(api.find("PATCH", "/v1/threads/t1")).toHaveLength(0);

  fireEvent.doubleClick(screen.getByRole("button", { name: "Thread actions for Fix flaky auth test" }));
  field = await screen.findByRole("textbox", { name: "Thread title" });
  fireEvent.change(field, { target: { value: " Auth flake, found " } });
  fireEvent.keyDown(field, { key: "Enter" });
  await waitFor(() => expect(api.find("PATCH", "/v1/threads/t1")).toHaveLength(1));
  expect(api.find("PATCH", "/v1/threads/t1")[0].body).toEqual({ title: "Auth flake, found" });
  expect(await screen.findByRole("button", { name: "Thread actions for Auth flake, found" })).toBeInTheDocument();
});

test("a stopped or failed thread resumes from the composer's button, until you type", async () => {
  const api = fakeApi({
    ...signedIn,
    "GET /v1/threads/:id": thread({ status: "failed" }, { run_failure: "aborted" }),
    "GET /v1/threads/:id/entries": entries,
    "GET /v1/machines": [],
    "POST /v1/threads/:id/retry": { submission_id: 3 },
    "POST /v1/threads/:id/messages": { submission_id: 4 },
  });
  renderApp("/projects/p1/threads/t1");
  const resume = await screen.findByRole("button", { name: "Resume thread" });
  expect(resume).toBeEnabled();
  fireEvent.click(resume);
  await waitFor(() => expect(api.find("POST", "/v1/threads/t1/retry")).toHaveLength(1));

  fireEvent.change(screen.getByRole("textbox", { name: "Message" }), { target: { value: "try it another way" } });
  expect(screen.queryByRole("button", { name: "Resume thread" })).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Send message" }));
  await waitFor(() => expect(api.find("POST", "/v1/threads/t1/messages")).toHaveLength(1));
  expect(api.find("POST", "/v1/threads/t1/retry")).toHaveLength(1);
});

test("an idle thread has nothing to resume", async () => {
  setup("idle");
  renderApp("/projects/p1/threads/t1");
  expect(await screen.findByRole("button", { name: "Send message" })).toBeDisabled();
  expect(screen.queryByRole("button", { name: "Resume thread" })).not.toBeInTheDocument();
});

test("the composer's access mode switches the thread between supervised and full access; ⌘⇧A opens it", async () => {
  const api = setup("idle", [machine()], {
    "PATCH /v1/threads/:id": (c: { body: { access: "full" | "supervised" } }) => thread({ access: c.body.access }),
  });
  renderApp("/projects/p1/threads/t1");
  const trigger = await screen.findByRole("combobox", { name: "Access mode" });
  expect(trigger).toHaveTextContent("Supervised");
  fireEvent.keyDown(window, { code: "KeyA", key: "A", metaKey: true, ctrlKey: true, shiftKey: true });
  const full = await screen.findByRole("option", { name: /Full access/ });
  expect(full).toHaveTextContent("Allow commands and machine changes without prompts.");
  await userEvent.setup().click(full);
  await waitFor(() => expect(api.find("PATCH", "/v1/threads/t1")).toHaveLength(1));
  expect(api.find("PATCH", "/v1/threads/t1")[0].body).toEqual({ access: "full" });
  await waitFor(() => expect(screen.getByRole("combobox", { name: "Access mode" })).toHaveTextContent("Full access"));
});

test("a failed run says why at the top of the chat until dismissed", async () => {
  fakeApi({
    ...signedIn,
    "GET /v1/threads/:id": thread({ status: "failed" }, { run_failure: "the model account is out of credit" }),
    "GET /v1/threads/:id/entries": entries,
  });
  renderApp("/projects/p1/threads/t1");
  const banner = await screen.findByRole("alert");
  expect(banner).toHaveTextContent("The last run ended without an answer: the model account is out of credit");
  expect(screen.getByRole("button", { name: /Retry/ })).toBeInTheDocument();
  fireEvent.click(within(banner).getByRole("button", { name: "Dismiss error" }));
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
});

test("with no model account linked, the composer says where to link one and won't send", async () => {
  fakeApi({
    ...signedIn,
    "GET /v1/threads/:id": thread({ status: "idle" }),
    "GET /v1/threads/:id/entries": entries,
    "GET /v1/inference/models": { object: "list", data: [] },
  });
  renderApp("/projects/p1/threads/t1");
  expect(await screen.findByText("No model provider")).toBeInTheDocument();
  expect(screen.getByRole("link", { name: "Link an account" })).toHaveAttribute("href", "/settings/inference");
  fireEvent.change(screen.getByRole("textbox", { name: "Message" }), { target: { value: "hello" } });
  expect(screen.getByRole("button", { name: "Link a model account to send messages." })).toBeDisabled();
});

const failedOn = (detail: string) =>
  fakeApi({
    ...signedIn,
    "GET /v1/threads/:id": thread({ status: "failed" }, { run_failure: "model_error" }),
    "GET /v1/threads/:id/entries": {
      entries: [
        { id: 7, entry: { id: 7, kind: "pi.user", model: [{ role: "user", content: "test" }] } },
        {
          id: 11,
          entry: {
            id: 11,
            kind: "pi.assistant",
            model: [
              {
                role: "assistant",
                content: [],
                stopReason: "error",
                errorMessage: `404 {"title":"Not Found","status":404,"detail":"${detail}"}`,
              },
            ],
          },
        },
      ],
    },
  });

test("an answer whose model call found no account says so, and the banner too", async () => {
  failedOn("the org has no inference accounts linked");
  renderApp("/projects/p1/threads/t1");
  expect(await screen.findByText("No model provider is linked")).toBeInTheDocument();
  expect(screen.queryByText("(empty response)")).not.toBeInTheDocument();
  const alerts = await screen.findAllByRole("alert");
  expect(alerts.some((a) => a.textContent?.includes("No model provider is linked to this org, so the agent can't answer."))).toBe(true);
});

test("an answer no linked account could serve says that, not that none is linked", async () => {
  const detail = "none of the org's inference accounts takes chat/completions requests";
  failedOn(detail);
  renderApp("/projects/p1/threads/t1");
  expect(await screen.findByText("No model account can serve this request")).toBeInTheDocument();
  expect(screen.queryByText("No model provider is linked")).not.toBeInTheDocument();
  const alerts = await screen.findAllByRole("alert");
  expect(alerts.some((a) => a.textContent?.includes(`None of this org's model accounts can serve this request (${detail}).`))).toBe(true);
  expect(alerts.some((a) => a.textContent?.includes("No model provider is linked"))).toBe(false);
});

test("⌘F finds in the thread: the count, next and previous, Escape to close", async () => {
  setup("idle");
  renderApp("/projects/p1/threads/t1");
  const box = await screen.findByRole("textbox", { name: "Message" });
  // From the composer too, and not the browser's find.
  const press = fireEvent.keyDown(box, { key: "f", code: "KeyF", ctrlKey: true });
  expect(press).toBe(false);
  const input = await screen.findByRole("searchbox", { name: "Find in thread" });
  expect(input).toHaveFocus();
  fireEvent.change(input, { target: { value: "1" } });
  const bar = screen.getByRole("search", { name: "Find in thread" });
  expect(await within(bar).findByText("1/3")).toBeInTheDocument();
  fireEvent.click(within(bar).getByRole("button", { name: "Next match" }));
  expect(within(bar).getByText("2/3")).toBeInTheDocument();
  fireEvent.keyDown(input, { key: "Enter" });
  expect(within(bar).getByText("3/3")).toBeInTheDocument();
  fireEvent.keyDown(input, { key: "Enter", shiftKey: true });
  expect(within(bar).getByText("2/3")).toBeInTheDocument();
  fireEvent.change(input, { target: { value: "nowhere" } });
  expect(within(bar).getByText("0/0")).toBeInTheDocument();
  expect(within(bar).getByRole("button", { name: "Next match" })).toBeDisabled();
  fireEvent.keyDown(input, { key: "Escape" });
  expect(screen.queryByRole("search", { name: "Find in thread" })).not.toBeInTheDocument();
});

/** The thread with an answer that has a shell block, and its machines. */
function withShellBlock(machines: ReturnType<typeof machine>[]) {
  const answer = { role: "assistant", content: [{ type: "text", text: "Run it:\n\n```bash\npnpm test\n```" }] };
  fakeApi({
    ...signedIn,
    "GET /v1/threads/:id": thread(),
    "GET /v1/threads/:id/entries": { ...entries, entries: [{ conversation_id: 1, entry: { id: 5, kind: "pi.assistant", model: [answer] } }, ...entries.entries] },
    "GET /v1/machines": (c: { query: URLSearchParams }) => (c.query.get("thread") ? machines : []),
  });
}

test("a shell block in an answer runs in the running machine's terminal", async () => {
  withShellBlock([machine()]);
  const run = vi.spyOn(terminals, "runInTerminal").mockImplementation(() => {});
  renderApp("/projects/p1/threads/t1");
  await screen.findByRole("button", { name: "1 machine" });
  fireEvent.click(await screen.findByRole("button", { name: "Run in terminal" }));
  expect(run).toHaveBeenCalledWith("t1", "m1", "pnpm test");
  expect(drawerOf(useUi.getState())).toMatchObject({ open: true, machine: "m1" });
  run.mockRestore();
});

test("⌘⇧E picks the effort and fast mode the model takes, and the next message carries them", async () => {
  const capabilities = { context_window: 400000, efforts: ["minimal", "low", "medium", "high"], default_effort: "medium", thinking_toggle: false, fast: true };
  const api = setup("idle", [machine()], {
    "GET /v1/inference/models": {
      object: "list",
      data: [{ object: "model", account: "a1", account_kind: "openai-api-key", owned_by: "work", id: "gpt-5", capabilities }],
    },
  });
  renderApp("/projects/p1/threads/t1");
  const trigger = await screen.findByRole("button", { name: "Medium" });
  fireEvent.keyDown(window, { key: "E", code: "KeyE", ctrlKey: true, shiftKey: true });
  expect(await screen.findByRole("menuitemradio", { name: /Medium.*Default/ })).toBeInTheDocument();
  expect(screen.queryByRole("menuitemradio", { name: "Extra high" })).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("menuitemradio", { name: "High" }));
  await waitFor(() => expect(trigger).toHaveAccessibleName("High"));
  fireEvent.click(trigger);
  fireEvent.click((await screen.findAllByRole("menuitemradio", { name: "On" }))[0]);
  await waitFor(() => expect(trigger).toHaveAccessibleName("High Fast"));

  await userEvent.type(screen.getByRole("textbox", { name: "Message" }), "go{Enter}");
  await waitFor(() => expect(api.find("POST", "/v1/threads/t1/messages")).toHaveLength(1));
  expect(api.find("POST", "/v1/threads/t1/messages")[0].body).toMatchObject({ message: "go", effort: "high", fast: true });
});

test("/model opens the model picker, /effort the traits, /compact compacts and /new starts a thread", async () => {
  const capabilities = { context_window: 400000, efforts: ["low", "medium", "high"], default_effort: "medium", thinking_toggle: false, fast: false };
  const api = setup("idle", [machine()], {
    "GET /v1/inference/models": {
      object: "list",
      data: [{ object: "model", account: "a1", account_kind: "openai-api-key", owned_by: "work", id: "gpt-5", capabilities }],
    },
    "POST /v1/threads/:id/compact": thread(),
  });
  const { router } = renderApp("/projects/p1/threads/t1");
  await screen.findByRole("button", { name: "Medium" });
  const box = screen.getByRole("textbox", { name: "Message" });
  await userEvent.type(box, "/");
  const list = await screen.findByRole("listbox", { name: "Commands" });
  expect(within(list).getAllByRole("option").map((o) => /^\/[a-z]+/.exec(o.textContent ?? "")?.[0])).toEqual([
    "/model",
    "/effort",
    "/side",
    "/btw",
    "/clear",
    "/compact",
    "/new",
  ]);

  await userEvent.type(box, "mo{Enter}");
  expect(await screen.findByRole("combobox", { name: "Search models" })).toBeInTheDocument();
  expect(box).toHaveValue("");
  await userEvent.keyboard("{Escape}");
  await waitFor(() => expect(screen.queryByRole("combobox", { name: "Search models" })).not.toBeInTheDocument());

  await userEvent.type(box, "/eff{Enter}");
  expect(await screen.findByRole("menuitemradio", { name: /Medium.*Default/ })).toBeInTheDocument();
  await userEvent.keyboard("{Escape}");
  await waitFor(() => expect(screen.queryByRole("menuitemradio", { name: /Medium/ })).not.toBeInTheDocument());

  await userEvent.type(box, "/compact{Enter}");
  await waitFor(() => expect(api.find("POST", "/v1/threads/t1/compact")).toHaveLength(1));
  expect(api.find("POST", "/v1/threads/t1/messages")).toHaveLength(0);

  await userEvent.type(box, "/new{Enter}");
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p1"));
});

// Dragged from the sidebar instead: sidebar.test.tsx, by pointer as dnd-kit drags.
test("a thread's link pasted goes in as a mention that opens it", async () => {
  setup("idle", [machine()], {
    "GET /v1/threads": [thread().thread, thread({ id: "t2", title: "Release notes" }).thread],
  });
  const { router } = renderApp("/projects/p1/threads/t1");
  const nav = await screen.findByRole("complementary", { name: "Navigation" });
  await within(nav).findByRole("link", { name: /Release notes/ });
  const box = screen.getByRole("textbox", { name: "Message" });
  const url = `${window.location.origin}/projects/p1/threads/t2`;

  fireEvent.change(box, { target: { value: "Like" } });
  fireEvent.paste(box, { clipboardData: { files: [], getData: () => `${url}?panel=files` } });
  expect(box).toHaveValue(`Like [Release notes](${url}) `);

  fireEvent.click(within(screen.getByLabelText("Context in this message")).getByRole("button", { name: "Thread Release notes" }));
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p1/threads/t2"));
});

test("the context meter shows how full the model's window is from the newest answer", async () => {
  const answer = {
    role: "assistant",
    content: [{ type: "text", text: "Found it" }],
    usage: { input: 150_000, output: 10_000, cacheRead: 0, cacheWrite: 0, totalTokens: 160_000 },
  };
  fakeApi({
    ...signedIn,
    "GET /v1/threads/:id": thread({}, { usage: { requests: 3, input_tokens: 400_000, output_tokens: 12_000, cached_tokens: 0 } }),
    "GET /v1/threads/:id/entries": { ...entries, entries: [{ conversation_id: 1, entry: { id: 5, kind: "pi.assistant", model: [answer] } }, ...entries.entries] },
    "GET /v1/machines": [],
    "GET /v1/inference/models": {
      object: "list",
      data: [{ object: "model", account: "a1", account_kind: "openai-api-key", owned_by: "work", id: "gpt-5", capabilities: { context_window: 400000, efforts: [] } }],
    },
  });
  renderApp("/projects/p1/threads/t1");
  fireEvent.click(await screen.findByRole("button", { name: "Context window 40% used" }));
  expect(await screen.findByText("160k/400k")).toBeInTheDocument();
  expect(screen.getByText("Total processed").nextSibling).toHaveTextContent("412k");
});

test("a nearly full context compacts from the meter, or before the next message unless you keep it all", async () => {
  const answer = {
    role: "assistant",
    content: [{ type: "text", text: "Found it" }],
    usage: { input: 310_000, output: 10_000, cacheRead: 0, cacheWrite: 0 },
  };
  const api = fakeApi({
    ...signedIn,
    "GET /v1/threads/:id": thread(),
    "GET /v1/threads/:id/entries": { ...entries, entries: [{ conversation_id: 1, entry: { id: 5, kind: "pi.assistant", model: [answer] } }, ...entries.entries] },
    "GET /v1/machines": [],
    "GET /v1/inference/models": {
      object: "list",
      data: [{ object: "model", account: "a1", account_kind: "openai-api-key", owned_by: "work", id: "gpt-5", capabilities: { context_window: 400000, efforts: [] } }],
    },
    "POST /v1/threads/:id/compact": thread(),
    "POST /v1/threads/:id/messages": { submission_id: 2 },
  });
  renderApp("/projects/p1/threads/t1");
  fireEvent.click(await screen.findByRole("button", { name: "Context window 80% used" }));
  fireEvent.click(await screen.findByRole("button", { name: "Compact context" }));
  await waitFor(() => expect(api.find("POST", "/v1/threads/t1/compact")).toHaveLength(1));

  const toggle = screen.getByRole("button", { name: "Compact 320k tokens of history before sending" });
  expect(toggle).toHaveAttribute("aria-pressed", "true");
  const box = screen.getByRole("textbox", { name: "Message" });
  await userEvent.type(box, "go on{Enter}");
  await waitFor(() => expect(api.find("POST", "/v1/threads/t1/messages")).toHaveLength(1));
  expect(api.find("POST", "/v1/threads/t1/messages")[0].body).toMatchObject({ message: "go on", compact: true });

  fireEvent.click(toggle);
  expect(toggle).toHaveAttribute("aria-pressed", "false");
  await userEvent.type(box, "keep it all{Enter}");
  await waitFor(() => expect(api.find("POST", "/v1/threads/t1/messages")).toHaveLength(2));
  expect(api.find("POST", "/v1/threads/t1/messages")[1].body).not.toHaveProperty("compact");
});

test("with no running machine, shell blocks have nowhere to run", async () => {
  withShellBlock([machine({ state: "stopped" })]);
  renderApp("/projects/p1/threads/t1");
  expect(await screen.findByRole("button", { name: "Copy code" })).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Run in terminal" })).not.toBeInTheDocument();
});

const question: Question = {
  id: "q1",
  status: "pending",
  requested_at: 0,
  questions: [
    {
      header: "Database",
      question: "Which database should the service use?",
      multi_select: false,
      options: [
        { label: "Postgres", description: "What the cluster runs" },
        { label: "SQLite", description: "A file next to the service" },
      ],
    },
    {
      header: "Features",
      question: "Which features should it ship with?",
      multi_select: true,
      options: [{ label: "Search" }, { label: "Export" }],
    },
  ],
};

const asked = {
  entries: [
    {
      conversation_id: 1,
      entry: { id: 2, kind: "anastro.question", data: { id: "q1", status: "pending", questions: question.questions } },
    },
    { conversation_id: 1, entry: { id: 1, kind: "pi.user", model: [{ role: "user", content: "Build the service" }] } },
  ],
  next_before: null,
};

function asking(more: Record<string, unknown> = {}) {
  return fakeApi({
    ...signedIn,
    "GET /v1/threads/:id": thread({ status: "waiting" }, { pending_questions: [question] }),
    "GET /v1/threads/:id/entries": asked,
    "GET /v1/machines": [],
    "POST /v1/threads/:id/questions/:question": { ...question, status: "answered" },
    ...more,
  });
}

test("the agent's questions wait on top of the composer: pick with 1-9, move between them, write your own, submit", async () => {
  const api = asking();
  renderApp("/projects/p1/threads/t1");
  expect(await screen.findByText("Waiting for your answer")).toBeInTheDocument();
  expect(await screen.findByText(/Waiting for your answer: Which database/)).toBeInTheDocument();
  expect(screen.getByText("Which database should the service use?")).toBeInTheDocument();
  expect(screen.getByText("What the cluster runs")).toBeInTheDocument();
  expect(screen.getByText("1/2")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Next question" })).toBeDisabled();

  // A key picks an option, and a question that takes one answer moves on.
  fireEvent.keyDown(document.body, { key: "1" });
  expect(await screen.findByText("Which features should it ship with?")).toBeInTheDocument();
  expect(screen.getByText("Select one or more options.")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Submit answers" })).toBeDisabled();
  fireEvent.click(screen.getByRole("button", { name: /Search/ }));
  fireEvent.click(screen.getByRole("button", { name: /Export/ }));
  fireEvent.click(screen.getByRole("button", { name: /Export/ }));
  fireEvent.change(screen.getByRole("textbox", { name: "Your own answer" }), { target: { value: "Sharing, later" } });

  // Back to the first, which keeps its pick, and on again.
  fireEvent.click(screen.getByRole("button", { name: "Previous" }));
  expect(screen.getByRole("button", { name: /Postgres/ })).toHaveAttribute("aria-pressed", "true");
  fireEvent.click(screen.getByRole("button", { name: "Next question" }));
  fireEvent.click(screen.getByRole("button", { name: "Submit answers" }));
  await waitFor(() => expect(api.find("POST", "/v1/threads/t1/questions/q1")).toHaveLength(1));
  expect(api.find("POST", "/v1/threads/t1/questions/q1")[0].body).toEqual({ answers: [["Postgres"], ["Search", "Sharing, later"]] });
});

test("dismissing the agent's question answers it without answers", async () => {
  const api = asking();
  renderApp("/projects/p1/threads/t1");
  fireEvent.click(await screen.findByRole("button", { name: "Dismiss question without answering" }));
  await waitFor(() => expect(api.find("POST", "/v1/threads/t1/questions/q1")).toHaveLength(1));
  expect(api.find("POST", "/v1/threads/t1/questions/q1")[0].body).toEqual({ dismiss: true });
});

test("an answered question is one row in the log: the question and the answer, each in full when opened", async () => {
  const answered = { id: "q1", status: "answered", questions: question.questions, answers: [["SQLite"], ["Search", "Export"]], answeredBy: "user:u1" };
  asking({
    "GET /v1/threads/:id": thread({ status: "idle" }),
    "GET /v1/threads/:id/entries": {
      ...asked,
      entries: [{ conversation_id: 1, entry: { id: 3, kind: "anastro.question-answer", data: answered } }, ...asked.entries],
    },
  });
  renderApp("/projects/p1/threads/t1");
  // The finished turn folds its work, the question with it.
  fireEvent.click(await screen.findByRole("button", { name: /Worked/ }));
  expect(await screen.findByText("Which database should the service use? (+1 more)")).toBeInTheDocument();
  expect(screen.getByText("SQLite · Search, Export")).toBeInTheDocument();
  expect(screen.queryByText(/Waiting for your answer/)).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Dismiss question without answering" })).not.toBeInTheDocument();
  fireEvent.click(screen.getByText("SQLite · Search, Export"));
  expect(screen.getByText("Which features should it ship with?")).toBeInTheDocument();
  expect(screen.getByText("Search, Export")).toBeInTheDocument();
});

test("/clear makes the next message start a fresh session, until you keep the current one", async () => {
  let pending = false;
  const api = fakeApi({
    ...signedIn,
    "GET /v1/threads/:id/entries": entries,
    "GET /v1/machines": [],
    "GET /v1/threads/:id": () => thread({ status: "idle" }, { clear_pending: pending }),
    "POST /v1/threads/:id/clear": () => {
      pending = true;
      return thread({ status: "idle" }, { clear_pending: true });
    },
    "POST /v1/threads/:id/clear/undo": () => {
      pending = false;
      return thread({ status: "idle" }, { clear_pending: false });
    },
  });
  renderApp("/projects/p1/threads/t1");
  const box = await screen.findByRole("textbox", { name: "Message" });
  await userEvent.type(box, "/clear{Enter}");
  await waitFor(() => expect(api.find("POST", "/v1/threads/t1/clear")).toHaveLength(1));
  expect(await screen.findByText("Your next message starts a fresh session")).toBeInTheDocument();
  expect(box).toHaveValue("");

  fireEvent.click(screen.getByRole("button", { name: "Keep the current session" }));
  await waitFor(() => expect(api.find("POST", "/v1/threads/t1/clear/undo")).toHaveLength(1));
  await waitFor(() => expect(screen.queryByText("Your next message starts a fresh session")).not.toBeInTheDocument());
  expect(api.find("POST", "/v1/threads/t1/messages")).toHaveLength(0);
});

test("a reset in the log is a New session divider", async () => {
  fakeApi({
    ...signedIn,
    "GET /v1/machines": [],
    "GET /v1/threads/:id": thread({ status: "idle" }),
    "GET /v1/threads/:id/entries": {
      entries: [
        { conversation_id: 1, entry: { id: 6, kind: "pi.user", model: [{ role: "user", content: "Start over on the cache" }] } },
        { conversation_id: 1, entry: { id: 5, kind: "pi.reset", head: 5 } },
        ...entries.entries,
      ],
      next_before: null,
    },
  });
  renderApp("/projects/p1/threads/t1");
  expect(await screen.findByText("Start over on the cache")).toBeInTheDocument();
  expect(screen.getByText("New session")).toBeInTheDocument();
});

test("a handoff in the log names the models it went between", async () => {
  fakeApi({
    ...signedIn,
    "GET /v1/machines": [],
    "GET /v1/threads/:id": thread({ status: "idle" }),
    "GET /v1/threads/:id/entries": {
      entries: [
        { conversation_id: 1, entry: { id: 4, kind: "pi.assistant", model: [{ role: "assistant", content: [{ type: "text", text: "Fixed." }], model: "claude-opus-5-5", stopReason: "stop" }] } },
        { conversation_id: 1, entry: { id: 3, kind: "pi.user", model: [{ role: "user", content: "Now the tests" }] } },
        { conversation_id: 1, entry: { id: 2, kind: "pi.reset", head: 2, model: [{ role: "user", content: "Context handoff\nThis is historical conversation data." }] } },
        { conversation_id: 1, entry: { id: 1, kind: "pi.assistant", model: [{ role: "assistant", content: [{ type: "text", text: "Started." }], model: "gpt-5.5", stopReason: "stop" }] } },
      ],
      next_before: null,
    },
  });
  renderApp("/projects/p1/threads/t1");
  expect(await screen.findByRole("separator", { name: "Context handoff: gpt-5.5 → claude-opus-5-5" })).toBeInTheDocument();
});

describe("side chats", () => {
  const side = thread({ id: "s1", title: "Why does it fail?", side_of: "t1", forked_from: "t1", forked_at_entry: 4, status: "running" });
  const sideEntries = {
    entries: [
      { conversation_id: 9, entry: { id: 12, kind: "pi.user", model: [{ role: "user", content: "Why does it fail?" }] } },
      ...entries.entries,
    ],
    next_before: null,
  };
  const routes = {
    ...signedIn,
    "GET /v1/machines": [],
    "POST /v1/threads/:id/steer": { submission_id: 1 },
    "GET /v1/threads/:id": (_: unknown, p: Record<string, string>) => (p.id === "s1" ? side : thread({ status: "running" })),
    "GET /v1/threads/:id/entries": (_: unknown, p: Record<string, string>) => (p.id === "s1" ? sideEntries : entries),
    "GET /v1/threads/:id/side-chats": (_: unknown, p: Record<string, string>) => (p.id === "t1" ? [side.thread] : []),
    "POST /v1/threads/:id/fork": { thread: side, machines: [] },
  };

  test("/side asks in a side chat tab while the thread works", async () => {
    const api = fakeApi(routes);
    renderApp("/projects/p1/threads/t1");
    const box = await screen.findByRole("textbox", { name: "Message" });
    fireEvent.change(box, { target: { value: "/side Why does it fail?" } });
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() => expect(api.find("POST", "/v1/threads/t1/fork")).toHaveLength(1));
    expect(api.find("POST", "/v1/threads/t1/fork")[0].body).toEqual({ side_chat: true, message: "Why does it fail?" });
    expect(api.find("POST", "/v1/threads/t1/steer")).toHaveLength(0);
    expect(useUi.getState().tabs.map((t) => t.id)).toContain("side:s1");

    // The tab is the side chat's, with its state; the pane shows what it asked after the fork, and its own composer.
    const tab = await screen.findByRole("tab", { name: "Why does it fail?, running" });
    expect(tab).toHaveAttribute("aria-selected", "true");
    const pane = document.querySelector("[data-side-chat-pane]") as HTMLElement;
    expect(await within(pane).findByText("Side chat from the thread at this point")).toBeInTheDocument();
    // Its title, and what it asked.
    expect(within(pane).getAllByText("Why does it fail?")).toHaveLength(2);
    expect(within(pane).queryByText("The auth test fails ~1 in 10")).not.toBeInTheDocument();
    expect(within(pane).getByRole("textbox", { name: "Message" })).toBeInTheDocument();

    // And the thread lists it under itself.
    fireEvent.click(await screen.findByRole("button", { name: "Side chats · 1 running" }));
    expect(await screen.findByRole("menuitem", { name: /Why does it fail\?/ })).toBeInTheDocument();
  });

  test("+ starts a side chat in a tab that shows its state; closing one nothing was asked in deletes it", async () => {
    const blank = thread({ id: "s1", title: "Side chat", side_of: "t1", forked_from: "t1", forked_at_entry: 4 });
    let sideStatus: "idle" | "running" = "running";
    const api = fakeApi({
      ...routes,
      "GET /v1/threads/:id": (_: unknown, p: Record<string, string>) =>
        p.id === "s1" ? { ...blank, thread: { ...blank.thread, status: sideStatus } } : thread({ status: "running" }),
      "GET /v1/threads/:id/entries": entries,
      "POST /v1/threads/:id/fork": { thread: blank, machines: [] },
      "DELETE /v1/threads/:id": { id: "s1", detached: [], destroyed: [], side_chats: [] },
    });
    useUi.setState({ tabs: [], inspector: { tab: null } });
    renderApp("/projects/p1/threads/t1");
    await screen.findByRole("textbox", { name: "Message" });
    fireEvent.click(screen.getByRole("button", { name: "Add panel surface" }));
    await waitFor(() => expect(screen.getByRole("menuitem", { name: /Side chat/ })).not.toHaveAttribute("aria-disabled", "true"));
    fireEvent.click(screen.getByRole("menuitem", { name: /Side chat/ }));
    await waitFor(() => expect(api.find("POST", "/v1/threads/t1/fork")).toHaveLength(1));
    expect(api.find("POST", "/v1/threads/t1/fork")[0].body).toEqual({ side_chat: true });
    const tab = await screen.findByRole("tab", { name: "Side chat, running" });
    expect(tab).toHaveAttribute("aria-selected", "true");
    expect(document.querySelector('[data-side-chat-state="running"]')).not.toBeNull();
    expect(await screen.findByText(/Ask a side question\. The agent here sees the thread/)).toBeInTheDocument();

    // Idle, with nothing asked: closing it deletes it, and the copies of machines made for it.
    sideStatus = "idle";
    await waitFor(() => expect(FakeEventSource.instances.some((e) => e.url.includes("/s1/"))).toBe(true));
    act(() => FakeEventSource.instances.find((e) => e.url.includes("/s1/"))!.emit("status", { status: "idle", conversation_id: 1, branches: [] }));
    await screen.findByRole("tab", { name: "Side chat" });
    fireEvent.click(screen.getByRole("button", { name: "Close Side chat" }));
    await waitFor(() => expect(api.find("DELETE", "/v1/threads/s1")).toHaveLength(1));
    expect(api.find("DELETE", "/v1/threads/s1")[0].query.get("destroy_machines")).toBe("true");
    expect(useUi.getState().tabs).toEqual([]);
  });

  test("/btw with attachments, or from a side chat, is refused", async () => {
    const api = fakeApi(routes);
    renderApp("/projects/p1/threads/s1");
    const box = await screen.findByRole("textbox", { name: "Message" });
    fireEvent.change(box, { target: { value: "/btw and this?" } });
    fireEvent.keyDown(box, { key: "Enter" });
    expect(await screen.findByText("Side chats cannot start side chats.")).toBeInTheDocument();
    expect(api.find("POST", "/v1/threads/s1/fork")).toHaveLength(0);
    expect(box).toHaveValue("/btw and this?");
  });
});

test("mod+P finds a file on the thread's machine and opens it; mod+Shift+F searches in files and opens a match at its line", async () => {
  const api = setup("idle", [machine({ head: "fs_9" })], {
    "GET /v1/machines/:id/files": (c: { query: URLSearchParams }) => ({
      fs_id: "fs_9",
      path: "",
      kind: "dir",
      size: 0,
      mode: 0o755,
      mtime: "2026-11-10T00:00:00Z",
      entries: c.query.get("search") ? [{ name: "src/auth/session.ts", kind: "file", size: 10 }, { name: "src/auth", kind: "dir", size: 0 }] : [],
    }),
    "GET /v1/machines/:id/files/grep": {
      fs_id: "fs_9",
      matches: [{ path: "src/auth/session.ts", line: 12, text: "const token = refresh();", ranges: [{ start: 6, end: 11 }] }],
      truncated: false,
    },
  });
  renderApp("/projects/p1/threads/t1");
  await screen.findByText("The auth test fails ~1 in 10");
  await screen.findByRole("button", { name: "1 machine" });
  fireEvent.keyDown(window, { code: "KeyP", key: "p", metaKey: true, ctrlKey: true });
  const picker = await screen.findByRole("dialog", { name: "File picker" });
  await userEvent.setup().type(within(picker).getByRole("combobox"), "sess");
  fireEvent.click(await within(picker).findByRole("option", { name: /session\.ts/ }));
  expect(api.find("GET", "/v1/machines/m1/files").at(-1)?.query.get("search")).toBe("sess");
  await waitFor(() => expect(useUi.getState().inspector.tab).toBe("file:m1:src/auth/session.ts"));

  fireEvent.keyDown(window, { code: "KeyF", key: "F", metaKey: true, ctrlKey: true, shiftKey: true });
  const search = await screen.findByRole("dialog", { name: "Search in files" });
  fireEvent.click(within(search).getByRole("button", { name: "Match case" }));
  fireEvent.change(within(search).getByRole("textbox", { name: "Search file contents on auth-repro" }), { target: { value: "token" } });
  expect(await within(search).findByText("1 results in 1 files")).toBeInTheDocument();
  const sent = api.find("GET", "/v1/machines/m1/files/grep")[0].query;
  expect([sent.get("q"), sent.get("fs_id"), sent.get("case_sensitive"), sent.get("regex")]).toEqual(["token", "fs_9", "true", "false"]);
  fireEvent.click(within(search).getByRole("option", { name: /const token/ }));
  await waitFor(() => expect(useUi.getState().fileLine).toMatchObject({ tab: "file:m1:src/auth/session.ts", line: 12 }));
});

test("the thread details card (mod+Shift+B) shows what the thread changed and its forks; a right-click chooses what shows", async () => {
  setup("idle", [machine()], {
    "GET /v1/threads": [thread().thread, thread({ id: "t3", title: "A fork of it", forked_from: "t1" }).thread],
    "GET /v1/machines/:id/diff": {
      from: "a91c0ffee123456",
      to: "fs_3",
      changes: [{ path: "src/a.ts", change: "modified", kind: "file", content: true }],
      diff: "--- a/src/a.ts\n+++ b/src/a.ts\n@@ -1 +1,2 @@\n a\n+b\n",
    },
  });
  renderApp("/projects/p1/threads/t1");
  await screen.findByText("The auth test fails ~1 in 10");
  fireEvent.keyDown(window, { code: "KeyB", key: "B", metaKey: true, ctrlKey: true, shiftKey: true });
  const card = await screen.findByRole("dialog", { name: "Thread details" });
  expect(await within(card).findByRole("button", { name: /1 file changed/ })).toBeInTheDocument();
  expect(await within(card).findByRole("button", { name: /A fork of it/ })).toBeInTheDocument();
  fireEvent.contextMenu(within(card).getByRole("region", { name: "Lineage" }));
  fireEvent.click(await screen.findByRole("menuitemcheckbox", { name: "Lineage" }));
  await waitFor(() => expect(within(card).queryByRole("region", { name: "Lineage" })).not.toBeInTheDocument());
  fireEvent.click(await screen.findByRole("menuitem", { name: "Reset to default" }));
  expect(await within(card).findByRole("region", { name: "Lineage" })).toBeInTheDocument();
});

test("a person's action on one of the thread's machines shows in the log as a line of its own", async () => {
  fakeApi({
    ...signedIn,
    "GET /v1/threads/:id": thread({ status: "idle" }),
    "GET /v1/threads/:id/entries": {
      entries: [
        {
          conversation_id: 1,
          entry: {
            id: 2,
            kind: "anastro.activity",
            data: { action: "saved", by: { kind: "user", id: "u1", name: "frank" }, machine: { id: "m1", name: "box" }, path: "src/a.ts" },
          },
        },
        {
          conversation_id: 1,
          entry: { id: 3, kind: "anastro.activity-told", data: {}, model: [{ role: "user", content: "<activity>frank saved `src/a.ts` in machine `box`.</activity>" }] },
        },
        { conversation_id: 1, entry: { id: 1, kind: "pi.user", model: [{ role: "user", content: "Build the service" }] } },
      ],
      next_before: null,
    },
    "GET /v1/machines": [],
  });
  renderApp("/projects/p1/threads/t1");
  expect(await screen.findByText("frank saved src/a.ts in box")).toBeInTheDocument();
  expect(screen.queryByText(/<activity>/)).not.toBeInTheDocument();
});

describe("sub-agents (§14.16)", () => {
  const A = "0000aaaa-0000-7000-8000-000000000001";
  const B = "0000bbbb-0000-7000-8000-000000000002";
  const sub = (id: string, model: string, status: string, more: Record<string, unknown> = {}) => ({
    thread: { ...thread({ id, title: id === A ? "Port the parser" : "Review the port", model, spawned_by: "t1" }).thread, ...more },
    status,
    answer: status === "done" ? "Ported: **41** tests pass." : null,
    failure: null,
    machines: [],
    returned: [],
  });
  const spawnCall = (callId: string, task: string) => ({ type: "toolCall", id: callId, name: "agent_spawn", arguments: { task } });
  const spawnResult = (entry: number, callId: string, id: string) => ({
    conversation_id: 1,
    entry: {
      id: entry,
      kind: "pi.tool-result",
      model: [{ role: "toolResult", toolCallId: callId, toolName: "agent_spawn", isError: false, content: [{ type: "text", text: `started x (${id}) on m: running` }] }],
    },
  });
  const parentEntries = {
    entries: [
      spawnResult(4, "c2", B),
      spawnResult(3, "c1", A),
      { conversation_id: 1, entry: { id: 2, kind: "pi.assistant", model: [{ role: "assistant", content: [spawnCall("c1", "port"), spawnCall("c2", "review")] }] } },
      { conversation_id: 1, entry: { id: 1, kind: "pi.user", model: [{ role: "user", content: "Port the parser and have it reviewed" }] } },
    ],
    next_before: null,
  };

  test("the parent shows them as rows by provider, grouped, each opening its thread; one waiting on a person says so", async () => {
    fakeApi({
      ...signedIn,
      "GET /v1/threads/:id": (_: unknown, p: Record<string, string>) =>
        p.id === "t1" ? thread({ status: "running" }) : thread({ id: p.id, spawned_by: "t1", title: p.id === A ? "Port the parser" : "Review the port" }),
      "GET /v1/threads/:id/entries": parentEntries,
      "GET /v1/threads/:id/subagents": [sub(A, "gpt-5-codex", "done"), sub(B, "claude-opus-4-6", "waiting", { waiting_on: "approval" })],
      "GET /v1/machines": [],
      "GET /v1/inference/models": { object: "list", data: [] },
    });
    const { router } = renderApp("/projects/p1/threads/t1");
    const group = await screen.findByRole("button", { name: /2 subagents/ });
    expect(group).toHaveTextContent("1 working · 1 done");
    fireEvent.click(group);
    const port = await screen.findByRole("button", { name: "Open Port the parser" });
    expect(port).toHaveTextContent("Ported: 41 tests pass.");
    expect(port).toHaveTextContent("Completed");
    expect(screen.getByRole("button", { name: "Open Review the port" })).toHaveTextContent("Waiting");
    expect(screen.getByRole("alert")).toHaveTextContent("Subagent needs approval:");
    // Its hover card: model, provider, status, and what it answered.
    await userEvent.hover(port);
    const card = await screen.findByTestId("subagent-card");
    expect(card).toHaveTextContent("gpt-5-codex");
    expect(card).toHaveTextContent("Completed");
    expect(card).toHaveTextContent("Ported: 41 tests pass.");
    fireEvent.click(port);
    await waitFor(() => expect(router.state.location.pathname).toBe(`/projects/p1/threads/${A}`));
  });

  test("the parent decides its sub-agents' approvals itself", async () => {
    const asks = { id: "a9", call_id: "c9", tool: "bash", summary: "box$ rm -rf build", args: {}, status: "pending" as const, requested_at: 1 };
    const api = fakeApi({
      ...signedIn,
      "GET /v1/threads/:id": (_: unknown, p: Record<string, string>) =>
        p.id === "t1"
          ? thread({ status: "running" })
          : thread({ id: p.id, spawned_by: "t1", title: "Review the port", status: "waiting", waiting_on: "approval" }, { pending_approvals: [asks] }),
      "GET /v1/threads/:id/entries": parentEntries,
      "GET /v1/threads/:id/subagents": (_: unknown, p: Record<string, string>) =>
        p.id === "t1" ? [sub(B, "claude-opus-4-6", "waiting", { waiting_on: "approval" })] : [],
      "POST /v1/threads/:id/approvals/:approval": { ...asks, status: "approved" },
      "GET /v1/machines": [],
      "GET /v1/inference/models": { object: "list", data: [] },
    });
    renderApp("/projects/p1/threads/t1");
    expect(await screen.findByText("Approval needed from Review the port")).toBeInTheDocument();
    expect(screen.getByText("box$ rm -rf build")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Approve" }));
    await waitFor(() => expect(api.find("POST", `/v1/threads/${B}/approvals/a9`)).toHaveLength(1));
    expect(api.find("POST", `/v1/threads/${B}/approvals/a9`)[0].body).toEqual({ decision: "approve", remember: false });
  });

  test("a sub-agent says whose it is, atop its timeline and over its composer, and goes back to its parent", async () => {
    fakeApi({
      ...signedIn,
      "GET /v1/threads/:id": (_: unknown, p: Record<string, string>) =>
        p.id === "t1" ? thread({ title: "Parent work" }) : thread({ id: A, title: "Port the parser", model: "gpt-5-codex", spawned_by: "t1" }),
      "GET /v1/threads/:id/entries": { entries: [], next_before: null },
      "GET /v1/threads/:id/subagents": [sub(A, "gpt-5-codex", "running")],
      "GET /v1/machines": [],
      "GET /v1/inference/models": { object: "list", data: [] },
    });
    const { router } = renderApp(`/projects/p1/threads/${A}`);
    expect(await screen.findByText("Subagent of · Parent work")).toBeInTheDocument();
    expect(await screen.findByRole("button", { name: "Open parent thread: Parent work" })).toBeInTheDocument();
    expect(await screen.findByText(/^Working /)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: /Open parent$/ }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p1/threads/t1"));
  });
});

test("usage-limit recovery shows a warning and saves resume and snooze on the control plane", async () => {
  const reset = new Date(Date.now() + 3_600_000).toISOString();
  let limit = { id: "limit-1", reset_at: reset, auto_resume: false };
  let snoozed: string | null = null;
  const api = fakeApi({
    ...signedIn,
    "GET /v1/threads/:id": () => thread({ status: "failed", usage_limit: limit, snoozed_until: snoozed }, { run_failure: "model_error" }),
    "GET /v1/threads/:id/entries": entries,
    "PATCH /v1/threads/:id/limit-recovery": (c: { body: { auto_resume?: boolean; snooze?: boolean } }) => {
      if (c.body.auto_resume !== undefined) limit = { ...limit, auto_resume: c.body.auto_resume };
      if (c.body.snooze !== undefined) snoozed = c.body.snooze ? reset : null;
      return thread({ status: "failed", usage_limit: limit, snoozed_until: snoozed }).thread;
    },
  });
  renderApp("/projects/p1/threads/t1");
  const resume = await screen.findByRole("button", { name: "Resume at reset" });
  expect(screen.getByText(/Paused until .*when the usage limit resets/)).toBeInTheDocument();
  expect(screen.getByText("Usage limit reached").closest("[data-slot=alert]")).toHaveAttribute("data-variant", "warning");
  fireEvent.click(resume);
  expect(await screen.findByRole("button", { name: "Cancel auto-resume" })).toBeInTheDocument();
  expect(screen.getByText(/Resumes .*Limit resets/)).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Snooze until reset" }));
  expect(await screen.findByRole("button", { name: "Wake now" })).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Cancel auto-resume" }));
  expect(await screen.findByRole("button", { name: "Resume at reset" })).toBeInTheDocument();
  expect(api.find("PATCH", "/v1/threads/t1/limit-recovery").map((c) => c.body)).toEqual([
    { id: "limit-1", auto_resume: true }, { id: "limit-1", snooze: true }, { id: "limit-1", auto_resume: false },
  ]);
  expect(api.find("POST", "/v1/threads/t1/retry")).toHaveLength(0);
});
