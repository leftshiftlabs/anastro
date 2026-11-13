import { act, fireEvent, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import type { Approval, Question, Thread } from "@/api/types";
import { useSettings } from "@/lib/settings";
import { useUi } from "@/lib/store";
import { fakeApi, renderApp, signedIn, thread } from "@/test/fake-api";
import { badgedTitle, threadNotice, waitingNotice } from "./thread-notifications";

const question: Question = {
  id: "q1",
  status: "pending",
  requested_at: 0,
  questions: [{ header: "Database", question: "Which one?", multi_select: false, options: [{ label: "Postgres" }, { label: "SQLite" }] }],
};
const approval: Approval = { id: "a1", tool: "bash", summary: "box$ git push", args: {}, status: "pending", requested_at: 0 };

class FakeNotification extends EventTarget {
  static permission: NotificationPermission = "granted";
  static requestPermission = vi.fn(async () => FakeNotification.permission);
  static shown: FakeNotification[] = [];
  closed = false;
  constructor(
    readonly title: string,
    readonly options: NotificationOptions,
  ) {
    super();
    FakeNotification.shown.push(this);
  }
  close() {
    this.closed = true;
  }
}

beforeEach(() => {
  FakeNotification.permission = "granted";
  FakeNotification.shown = [];
  vi.stubGlobal("Notification", FakeNotification);
});

test("tells you when a thread finishes, fails or waits for you, not when you first see it", () => {
  expect(threadNotice(undefined, "waiting")).toBeNull();
  expect(threadNotice("running", "idle")).toBe("Thread completed");
  expect(threadNotice("waiting", "idle")).toBe("Thread completed");
  expect(threadNotice("running", "waiting")).toBe("Approval needed");
  expect(threadNotice("running", "failed")).toBe("Thread failed");
  expect(threadNotice("idle", "idle")).toBeNull();
  expect(threadNotice("idle", "running")).toBeNull();
});

function setup() {
  let status: Thread["status"] = "running";
  fakeApi({
    ...signedIn,
    "GET /v1/threads": (c: { query: URLSearchParams }) => (c.query.get("project") === "p1" ? [thread({ status }).thread] : []),
    "GET /v1/threads/:id": () => thread({ status }),
    "GET /v1/threads/:id/entries": { entries: [], next_before: null },
  });
  return (next: Thread["status"]) => (status = next);
}

test("once on, a thread finishing while you're away notifies you, and the notification opens it", async () => {
  const set = setup();
  useUi.getState().setNotifications(true);
  const focus = vi.spyOn(document, "hasFocus").mockReturnValue(false);
  const { queryClient, router } = renderApp("/settings");
  await waitFor(() => expect(queryClient.getQueryData(["threads", { project: "p1" }])).toBeDefined());
  expect(FakeNotification.shown).toHaveLength(0);

  set("idle");
  await act(() => queryClient.invalidateQueries({ queryKey: ["threads"] }));
  await waitFor(() => expect(FakeNotification.shown).toHaveLength(1));
  const n = FakeNotification.shown[0];
  expect(n.title).toBe("Thread completed");
  expect(n.options).toMatchObject({ body: "Fix flaky auth test", tag: "t1" });
  n.dispatchEvent(new Event("click"));
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p1/threads/t1"));
  expect(n.closed).toBe(true);

  // Looking at the tab, nothing.
  focus.mockReturnValue(true);
  set("waiting");
  await act(() => queryClient.invalidateQueries({ queryKey: ["threads"] }));
  await waitFor(() => expect(queryClient.getQueryData(["threads", { project: "p1" }])).toMatchObject([{ status: "waiting" }]));
  expect(FakeNotification.shown).toHaveLength(1);
  focus.mockRestore();
});

test("a thread that turns up after the list loaded, already waiting, is news; those there at first aren't", async () => {
  const there = thread({ status: "waiting" }).thread;
  const started = thread({ id: "t2", title: "Started from the CLI", status: "waiting" }, { pending_approvals: [approval] });
  let list = [there];
  fakeApi({
    ...signedIn,
    "GET /v1/threads": (c: { query: URLSearchParams }) => (c.query.get("project") === "p1" ? list : []),
    "GET /v1/threads/:id": () => started,
  });
  useUi.getState().setNotifications(true);
  const focus = vi.spyOn(document, "hasFocus").mockReturnValue(false);
  const { queryClient } = renderApp("/settings");
  await waitFor(() => expect(queryClient.getQueryData(["threads", { project: "p1" }])).toBeDefined());
  expect(FakeNotification.shown).toHaveLength(0);

  list = [there, started.thread];
  await act(() => queryClient.invalidateQueries({ queryKey: ["threads"] }));
  await waitFor(() => expect(FakeNotification.shown).toHaveLength(1));
  expect(FakeNotification.shown[0].title).toBe("Approval needed");
  expect(FakeNotification.shown[0].options).toMatchObject({ body: "Started from the CLI", tag: "t2" });
  focus.mockRestore();
});

test("a waiting thread says whether it needs your approval or your answer", async () => {
  expect(waitingNotice({ pending_approvals: [], pending_questions: [question] })).toBe("Input needed");
  expect(waitingNotice({ pending_approvals: [approval], pending_questions: [question] })).toBe("Approval needed");

  let status: Thread["status"] = "running";
  fakeApi({
    ...signedIn,
    "GET /v1/threads": (c: { query: URLSearchParams }) => (c.query.get("project") === "p1" ? [thread({ status }).thread] : []),
    "GET /v1/threads/:id": () => thread({ status }, { pending_questions: status === "waiting" ? [question] : [] }),
  });
  useUi.getState().setNotifications(true);
  const focus = vi.spyOn(document, "hasFocus").mockReturnValue(false);
  const { queryClient } = renderApp("/settings");
  await waitFor(() => expect(queryClient.getQueryData(["threads", { project: "p1" }])).toBeDefined());
  status = "waiting";
  await act(() => queryClient.invalidateQueries({ queryKey: ["threads"] }));
  await waitFor(() => expect(FakeNotification.shown).toHaveLength(1));
  expect(FakeNotification.shown[0].title).toBe("Input needed");
  expect(FakeNotification.shown[0].options).toMatchObject({ body: "Fix flaky auth test", tag: "t1" });
  focus.mockRestore();
});

test("off until you choose them in Settings → Notifications, which asks the browser first", async () => {
  setup();
  FakeNotification.permission = "default";
  FakeNotification.requestPermission.mockImplementationOnce(async () => (FakeNotification.permission = "granted"));
  renderApp("/settings/notifications");
  const select = await screen.findByRole("combobox", { name: "Thread notifications" });
  expect(select).toHaveTextContent("Off");
  fireEvent.click(select);
  await userEvent.setup().click(await screen.findByRole("option", { name: "Notifications with sound" }));
  await waitFor(() => expect(useSettings.getState().notificationMode).toBe("notifications-and-sound"));
  expect(FakeNotification.requestPermission).toHaveBeenCalled();
});

test("a browser that blocks them says so, and the mode stays as it was", async () => {
  setup();
  FakeNotification.permission = "denied";
  FakeNotification.requestPermission.mockImplementationOnce(async () => "denied");
  renderApp("/settings/notifications");
  fireEvent.click(await screen.findByRole("combobox", { name: "Thread notifications" }));
  await userEvent.setup().click(await screen.findByRole("option", { name: "Notifications only" }));
  expect(await screen.findByText(/Allow notifications in your browser's site settings/)).toBeInTheDocument();
  expect(useSettings.getState().notificationMode).toBe("off");
});

test("the tab's title counts the threads waiting on you", async () => {
  const set = setup();
  set("waiting");
  document.title = "Anastro";
  renderApp("/");
  await waitFor(() => expect(document.title).toBe("(1) Anastro"));
  expect(badgedTitle("(3) Anastro", 0)).toBe("Anastro");
});

test("a usage limit popup says when the thread is paused until", async () => {
  let limited = false;
  const reset = new Date(Date.now() + 3_600_000).toISOString();
  fakeApi({
    ...signedIn,
    "GET /v1/threads": (c: { query: URLSearchParams }) => c.query.get("project") === "p1" ? [thread({
      status: limited ? "failed" : "running",
      usage_limit: limited ? { id: "limit", reset_at: reset, auto_resume: false } : null,
    }).thread] : [],
  });
  useUi.getState().setNotifications(true);
  const focus = vi.spyOn(document, "hasFocus").mockReturnValue(false);
  const { queryClient } = renderApp("/settings");
  await waitFor(() => expect(queryClient.getQueryData(["threads", { project: "p1" }])).toBeDefined());
  limited = true;
  await act(() => queryClient.invalidateQueries({ queryKey: ["threads"] }));
  await waitFor(() => expect(FakeNotification.shown).toHaveLength(1));
  expect(FakeNotification.shown[0].title).toBe("Usage limit reached");
  expect(FakeNotification.shown[0].options.body).toContain("Paused until");
  expect(FakeNotification.shown[0].options.body).toContain("when the usage limit resets");
  await act(() => queryClient.invalidateQueries({ queryKey: ["threads"] }));
  expect(FakeNotification.shown).toHaveLength(1);
  focus.mockRestore();
});
