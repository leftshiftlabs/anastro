import { act, fireEvent, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import type { Thread } from "@/api/types";
import { useUi } from "@/lib/store";
import { fakeApi, renderApp, signedIn, thread } from "@/test/fake-api";
import { threadNotice } from "./thread-notifications";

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

test("off until you turn them on in Settings, which asks the browser first", async () => {
  setup();
  FakeNotification.permission = "default";
  FakeNotification.requestPermission.mockImplementationOnce(async () => (FakeNotification.permission = "granted"));
  renderApp("/settings");
  const toggle = await screen.findByRole("switch", { name: "Desktop notifications" });
  expect(toggle).not.toBeChecked();
  fireEvent.click(toggle);
  await waitFor(() => expect(useUi.getState().notifications).toBe(true));
  expect(FakeNotification.requestPermission).toHaveBeenCalled();
  await waitFor(() => expect(toggle).toBeChecked());
});

test("a browser that blocks them says so", async () => {
  setup();
  FakeNotification.permission = "denied";
  renderApp("/settings");
  expect(await screen.findByText(/The browser blocks notifications from this site/)).toBeInTheDocument();
  expect(screen.getByRole("switch", { name: "Desktop notifications" })).toHaveAttribute("aria-disabled", "true");
});
