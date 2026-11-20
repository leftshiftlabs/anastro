import { fireEvent, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { useUi } from "@/lib/store";
import { updateSettings } from "@/lib/settings";
import { FakeEventSource, fakeApi, renderApp, signedIn } from "@/test/fake-api";

const toasts = vi.hoisted(() => ({ show: vi.fn() }));
vi.mock("./ui/toast", async (actual) => ({ ...(await actual<object>()), showToast: toasts.show }));

beforeEach(() => {
  useUi.setState({ org: "o2" });
  toasts.show.mockReset();
  FakeEventSource.live = [];
  vi.stubGlobal("EventSource", FakeEventSource);
});
afterEach(() => vi.unstubAllGlobals());

const notice = (id: string, title: string) => ({
  id,
  kind: "review",
  title,
  body: "Ship · Review",
  link: "/projects/p1/boards/b1",
  project: "p1",
  created_at: "2026-11-18T00:00:00Z",
});

test("a new board notice shows as a toast; those there already don't", async () => {
  updateSettings({ inAppNotifications: true });
  const list = [notice("n1", "Review waiting: Old")];
  const api = fakeApi({ ...signedIn, "GET /v1/board-notices": () => list });
  renderApp("/");
  await waitFor(() => expect(api.find("GET", "/v1/board-notices")).toHaveLength(1));
  expect(toasts.show).not.toHaveBeenCalled();
  list.unshift(notice("n2", "Review waiting: Release notes"));
  const live = FakeEventSource.live.at(-1)!;
  live.emit("ready", {});
  live.emit("notices", { project: "p1", ids: ["n2"] });
  await waitFor(() => expect(toasts.show).toHaveBeenCalledWith("Review waiting: Release notes", "Ship · Review"));
  expect(toasts.show).toHaveBeenCalledTimes(1);
});

test("Settings → Notifications turns board notices on and off", async () => {
  const api = fakeApi({
    ...signedIn,
    "GET /v1/board-notices/settings": { review: true, review_any: false, changes: true, step: true, trigger: true, source: true },
    "PATCH /v1/board-notices/settings": { review: true, review_any: true, changes: true, step: true, trigger: true, source: true },
  });
  renderApp("/settings/notifications");
  const any = await screen.findByRole("switch", { name: "Reviews any editor can do" });
  expect(any).not.toBeChecked();
  fireEvent.click(any);
  await waitFor(() => expect(api.find("PATCH", "/v1/board-notices/settings")).toHaveLength(1));
  expect(api.find("PATCH", "/v1/board-notices/settings")[0].body).toEqual({ review_any: true });
  await waitFor(() => expect(screen.getByRole("switch", { name: "Reviews any editor can do" })).toBeChecked());
});
