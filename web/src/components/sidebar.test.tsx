import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { activateAccountStorage, clearSensitiveAccountState } from "@/lib/account-storage";
import { useDrafts } from "@/lib/drafts";
import { useUi } from "@/lib/store";
import { undoLatest, useThreadSelection } from "@/lib/thread-actions";
import { notify } from "./notices";
import { useStepUp } from "./step-up";
import { type Call, FakeEventSource, fakeApi, renderApp, signedIn, thread } from "@/test/fake-api";

test("the mobile thread actions button opens its menu without opening the thread", async () => {
  fakeApi({ ...signedIn, "GET /v1/threads": [thread({ title: "Review mobile layout" }).thread] });
  const { router } = renderApp("/");
  fireEvent.click(await screen.findByRole("button", { name: "Actions for Review mobile layout" }));
  expect(await screen.findByRole("menuitem", { name: /Rename/ })).toBeInTheDocument();
  expect(router.state.location.pathname).toBe("/");
});

test("holding a thread opens its actions and releasing does not navigate", async () => {
  const api = threadsApi([thread({ title: "Review mobile layout" }).thread]);
  const { router } = renderApp("/");
  const link = await screen.findByRole("link", { name: /Review mobile layout/ });
  vi.useFakeTimers();
  try {
    fireEvent.touchStart(link, { touches: [{ clientX: 80, clientY: 120 }] });
    // Small finger movements should still count as a hold.
    fireEvent.touchMove(link, { touches: [{ clientX: 83, clientY: 122 }] });
    act(() => vi.advanceTimersByTime(500));
    expect(screen.queryByRole("menuitem", { name: /Rename/ })).not.toBeInTheDocument();
    expect(fireEvent.touchEnd(link)).toBe(false);
    act(() => vi.advanceTimersByTime(0));
    expect(fireEvent.click(link)).toBe(false);
  } finally {
    vi.useRealTimers();
  }
  expect(await screen.findByRole("menuitem", { name: /Rename/ })).toBeInTheDocument();
  expect(router.state.location.pathname).toBe("/");
  fireEvent.click(screen.getByRole("menuitem", { name: /^Pin/ }));
  await waitFor(() => expect(api.find("PATCH", "/v1/threads/t1/state")[0]?.body).toEqual({ pinned: true }));

  // The next ordinary tap still opens the thread.
  fireEvent.touchStart(link, { touches: [{ clientX: 80, clientY: 120 }] });
  fireEvent.touchEnd(link);
  fireEvent.click(link);
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p1/threads/t1"));
});

test.each(["tap", "scroll", "cancel", "multitouch"])("a %s cancels the thread long press", async (gesture) => {
  threadsApi([thread({ title: "Review mobile layout" }).thread]);
  const { router } = renderApp("/");
  const link = await screen.findByRole("link", { name: /Review mobile layout/ });
  vi.useFakeTimers();
  try {
    fireEvent.touchStart(link, { touches: [{ clientX: 80, clientY: 120 }] });
    act(() => vi.advanceTimersByTime(200));
    if (gesture === "tap") fireEvent.touchEnd(link);
    if (gesture === "scroll") fireEvent.touchMove(link, { touches: [{ clientX: 80, clientY: 150 }] });
    if (gesture === "cancel") fireEvent.touchCancel(link);
    if (gesture === "multitouch") fireEvent.touchStart(link, { touches: [{ clientX: 80, clientY: 120 }, { clientX: 100, clientY: 120 }] });
    act(() => vi.advanceTimersByTime(600));
  } finally {
    vi.useRealTimers();
  }
  expect(screen.queryByRole("menuitem", { name: /Rename/ })).not.toBeInTheDocument();
  expect(router.state.location.pathname).toBe("/");
});

test("switches orgs, and shows the current org's projects", async () => {
  fakeApi(signedIn);
  const { router } = renderApp("/");
  const nav = await screen.findByRole("complementary", { name: "Navigation" });
  expect(await within(nav).findByRole("link", { name: /api-server/ })).toBeInTheDocument();
  expect(within(nav).queryByRole("link", { name: /ios-app/ })).not.toBeInTheDocument();

  fireEvent.click(within(nav).getByRole("button", { name: /^Org: / }));
  fireEvent.click(await screen.findByRole("menuitemradio", { name: /acme/ }));
  expect(await within(nav).findByRole("link", { name: /ios-app/ })).toBeInTheDocument();
  expect(within(nav).queryByRole("link", { name: /api-server/ })).not.toBeInTheDocument();
  expect(router.state.location.pathname).toBe("/");
});

test("follows the org of the project you open, and leaves it when you switch", async () => {
  fakeApi(signedIn);
  const { router } = renderApp("/projects/p2");
  const nav = await screen.findByRole("complementary", { name: "Navigation" });
  await within(nav).findByRole("button", { name: "Org: acme" });
  fireEvent.click(within(nav).getByRole("button", { name: "Org: acme" }));
  fireEvent.click(await screen.findByRole("menuitemradio", { name: /frank/ }));
  await waitFor(() => expect(router.state.location.pathname).toBe("/"));
  await within(nav).findByRole("button", { name: /^Org: frank/ });
  expect(await within(nav).findByRole("link", { name: /api-server/ })).toBeInTheDocument();
});

test("lists the project's threads and moves through them with j and k", async () => {
  fakeApi({
    ...signedIn,
    "GET /v1/threads": [
      thread({ id: "t1", title: "Fix flaky auth test", status: "waiting", waiting_on: "approval" }).thread,
      thread({ id: "t2", title: "Release notes", last_activity_at: new Date(Date.now() - 60_000).toISOString() }).thread,
    ],
    "GET /v1/threads/:id": (_: unknown, p: Record<string, string>) => thread({ id: p.id }),
    "GET /v1/threads/:id/entries": { entries: [], next_before: null },
  });
  const { router } = renderApp("/projects/p1/threads/t1");
  const nav = await screen.findByRole("complementary", { name: "Navigation" });
  expect(await within(nav).findByRole("link", { name: /Fix flaky auth test.*Approval/ })).toBeInTheDocument();
  fireEvent.keyDown(document.body, { key: "j" });
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p1/threads/t2"));
  fireEvent.keyDown(document.body, { key: "k" });
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p1/threads/t1"));
});

test("⌘⇧[ and ⌘⇧] move through the threads from anywhere, the composer too", async () => {
  fakeApi({
    ...signedIn,
    "GET /v1/threads": [thread({ id: "t1", title: "Fix flaky auth test" }).thread, thread({ id: "t2", title: "Release notes" }).thread],
    "GET /v1/threads/:id": (_: unknown, p: Record<string, string>) => thread({ id: p.id }),
    "GET /v1/threads/:id/entries": { entries: [], next_before: null },
  });
  const { router } = renderApp("/projects/p1");
  const nav = await screen.findByRole("complementary", { name: "Navigation" });
  await within(nav).findByRole("link", { name: /Release notes/ });
  const box = await screen.findByRole("textbox", { name: "Message" });
  // From the project's page, the next is the first.
  fireEvent.keyDown(box, { key: "}", code: "BracketRight", ctrlKey: true, shiftKey: true });
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p1/threads/t1"));
  fireEvent.keyDown(document.body, { key: "}", code: "BracketRight", ctrlKey: true, shiftKey: true });
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p1/threads/t2"));
  // No wrapping at the end.
  fireEvent.keyDown(document.body, { key: "}", code: "BracketRight", ctrlKey: true, shiftKey: true });
  fireEvent.keyDown(document.body, { key: "{", code: "BracketLeft", ctrlKey: true, shiftKey: true });
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p1/threads/t1"));
});

test("home opens the first project in the sidebar when you haven't been in one, with search and a new thread", async () => {
  useUi.setState({ lastProject: undefined });
  fakeApi({ ...signedIn, "GET /v1/threads": [thread({ id: "t1", title: "Fix flaky auth test" }).thread] });
  renderApp("/");
  const nav = await screen.findByRole("complementary", { name: "Navigation" });
  expect(await within(nav).findByRole("link", { name: /Fix flaky auth test/ })).toBeInTheDocument();
  expect(within(nav).getByRole("searchbox", { name: "Search threads" })).toBeInTheDocument();
  expect(within(nav).getByRole("button", { name: "New thread" })).toBeInTheDocument();
});

test("⌘⇧O starts a thread: in the org's one project, or picked in the palette", async () => {
  const docs = { id: "p3", org_id: "o1", name: "docs", display_name: "docs", created_at: "2026-01-01T00:00:00Z" };
  fakeApi(signedIn);
  const { router, unmount } = renderApp("/settings");
  await screen.findByRole("complementary", { name: "Navigation" });
  await screen.findByRole("link", { name: /api-server/ });
  fireEvent.keyDown(document.body, { key: "O", code: "KeyO", ctrlKey: true, shiftKey: true });
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p1"));
  unmount();

  fakeApi({ ...signedIn, "GET /v1/projects": [...signedIn["GET /v1/projects"], docs] });
  const second = renderApp("/");
  await within(await screen.findByRole("complementary", { name: "Navigation" })).findByRole("link", { name: /docs/ });
  fireEvent.keyDown(document.body, { key: "O", code: "KeyO", ctrlKey: true, shiftKey: true });
  const dialog = await screen.findByRole("dialog", { name: "Command palette" });
  fireEvent.click(await within(dialog).findByRole("option", { name: "docs" }));
  await waitFor(() => expect(second.router.state.location.pathname).toBe("/projects/p3"));
});

test("a thread row's context menu archives or deletes it; deleting the one you're on leaves it", async () => {
  let list = [thread({ id: "t1", title: "Fix flaky auth test" }).thread, thread({ id: "t2", title: "Release notes" }).thread];
  const api = fakeApi({
    ...signedIn,
    "GET /v1/threads": (c: Call) => list.filter((t) => t.project === c.query.get("project")),
    "GET /v1/threads/:id": (_: unknown, p: Record<string, string>) => thread({ id: p.id }),
    "GET /v1/threads/:id/entries": { entries: [], next_before: null },
    "GET /v1/machines": [],
    "POST /v1/threads/:id/archive": thread({ id: "t2", status: "archived" }),
    "DELETE /v1/threads/:id": (_: unknown, p: Record<string, string>) => {
      list = list.filter((t) => t.id !== p.id);
      return { id: p.id, detached: [], destroyed: [] };
    },
  });
  const { router } = renderApp("/projects/p1/threads/t1");
  const nav = await screen.findByRole("complementary", { name: "Navigation" });

  fireEvent.contextMenu(await within(nav).findByRole("link", { name: /Release notes/ }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Archive thread" }));
  fireEvent.click(within(await screen.findByRole("dialog", { name: "Archive this thread?" })).getByRole("button", { name: "Archive" }));
  await waitFor(() => expect(api.find("POST", "/v1/threads/t2/archive")).toHaveLength(1));

  fireEvent.contextMenu(within(nav).getByRole("link", { name: /Fix flaky auth test/ }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Delete thread" }));
  const dialog = await screen.findByRole("dialog", { name: 'Delete thread "Fix flaky auth test"?' });
  expect(within(dialog).queryByRole("switch")).not.toBeInTheDocument();
  fireEvent.click(within(dialog).getByRole("button", { name: "Delete" }));
  await waitFor(() => expect(api.find("DELETE", "/v1/threads/t1")).toHaveLength(1));
  expect(api.find("DELETE", "/v1/threads/t1")[0].query.get("destroy_machines")).toBe("false");
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p1/threads/t2"));
  await waitFor(() => expect(within(nav).queryByRole("link", { name: /Fix flaky auth test/ })).not.toBeInTheDocument());
});

test("creates a project in the current org", async () => {
  const api = fakeApi({
    ...signedIn,
    "POST /v1/projects": { id: "p9", org_id: "o1", name: "new-one", display_name: "new-one", created_at: "2026-01-01T00:00:00Z" },
  });
  renderApp("/");
  fireEvent.click(await screen.findByRole("button", { name: /New project/ }));
  const name = screen.getByRole("textbox", { name: "Project name" });
  fireEvent.change(name, { target: { value: "New One" } });
  fireEvent.submit(name);
  await waitFor(() => expect(api.find("POST", "/v1/projects")).toHaveLength(1));
  expect(api.find("POST", "/v1/projects")[0].body).toEqual({ org: "o1", name: "new-one", display_name: "New One" });
});

const DAY = 86_400_000;
const daysAgo = (n: number) => new Date(Date.now() - n * DAY).toISOString();

/** The fake's threads, changed by `PATCH …/state` as apid changes them. */
function threadsApi(list: ReturnType<typeof thread>["thread"][], extra: Record<string, unknown> = {}) {
  return fakeApi({
    ...signedIn,
    ...extra,
    "GET /v1/threads": (c: Call) => list.filter((t) => t.project === c.query.get("project")),
    "PATCH /v1/threads/:id": (c: Call, p: Record<string, string>) => {
      list = list.map((t) => (t.id === p.id ? { ...t, ...(c.body as object) } : t));
      return thread(list.find((t) => t.id === p.id));
    },
    "GET /v1/threads/:id": (_: unknown, p: Record<string, string>) => thread(list.find((t) => t.id === p.id) ?? { id: p.id }),
    "GET /v1/threads/:id/entries": { entries: [], next_before: null },
    "PATCH /v1/threads/:id/state": (c: Call, p: Record<string, string>) => {
      const body = c.body as Record<string, unknown>;
      list = list.map((t) => {
        if (t.id !== p.id) return t;
        const n = { ...t };
        if (body.pinned !== undefined) Object.assign(n, { pinned: body.pinned, pin_order: body.pinned ? ((body.pin_order as number) ?? 9) : null });
        else if (body.pin_order !== undefined) n.pin_order = body.pin_order as number;
        if (body.settled === true) Object.assign(n, { settled_at: new Date().toISOString(), snoozed_until: null });
        if (body.settled === false) Object.assign(n, { settled_at: null, unsettled_at: new Date().toISOString() });
        if ("snoozed_until" in body) n.snoozed_until = body.snoozed_until as string | null;
        if (body.seen !== undefined) n.unread = !body.seen;
        return n;
      });
      return list.find((t) => t.id === p.id);
    },
  });
}

test("shelves pinned threads first, then the active ones, then Working, Snoozed and Settled, closed until opened", async () => {
  const settled = Array.from({ length: 12 }, (_, i) => thread({ id: `s${i}`, title: `Old ${i}:`, last_activity_at: daysAgo(10 + i) }).thread);
  threadsApi([
    thread({ id: "a", title: "Active one" }).thread,
    thread({ id: "p", title: "Pinned one", pinned: true, pin_order: 1, last_activity_at: daysAgo(30) }).thread,
    thread({ id: "w", title: "Working one", status: "running" }).thread,
    thread({ id: "z", title: "Snoozed one", snoozed_until: new Date(Date.now() + 3 * 3_600_000 - 60_000).toISOString() }).thread,
    thread({ id: "d", title: "Done one", unread: true }).thread,
    ...settled,
  ]);
  renderApp("/projects/p1");
  const nav = await screen.findByRole("complementary", { name: "Navigation" });
  const list = await within(nav).findByRole("list", { name: "api-server threads" });
  await within(list).findByRole("link", { name: /Pinned one/ });
  const titles = () => within(list).getAllByRole("link").map((l) => l.textContent);
  expect(titles()).toEqual([expect.stringMatching(/^Pinned one/), expect.stringMatching(/^Active one/), expect.stringMatching(/^Done one.*Done$/)]);
  expect(within(list).getByRole("img", { name: "Pinned" })).toBeInTheDocument();

  fireEvent.click(within(list).getByRole("button", { name: /Working\s*1/ }));
  expect(await within(list).findByRole("link", { name: /Working one.*Working/ })).toBeInTheDocument();
  fireEvent.click(within(list).getByRole("button", { name: /Snoozed\s*1/ }));
  expect(await within(list).findByRole("link", { name: /Snoozed one.*3h/ })).toBeInTheDocument();
  // Idle 7 days, a thread settles; the shelf shows 10, then more.
  const shelf = within(nav).getByRole("list", { name: "Settled threads" });
  expect(within(list).queryByRole("button", { name: /Settled/ })).not.toBeInTheDocument();
  fireEvent.click(within(shelf).getByRole("button", { name: /Settled\s*12/ }));
  expect(await within(shelf).findByRole("link", { name: /Old 9:/ })).toBeInTheDocument();
  expect(within(shelf).queryByRole("link", { name: /Old 10:/ })).not.toBeInTheDocument();
  fireEvent.click(within(shelf).getByRole("button", { name: "Show 2 more" }));
  expect(await within(shelf).findByRole("link", { name: /Old 11:/ })).toBeInTheDocument();
});

test("renaming a project keeps its ID in step with the display name", async () => {
  const api = fakeApi({
    ...signedIn,
    "PATCH /v1/projects/:id": { ...signedIn["GET /v1/projects"][0], name: "api-gateway", display_name: "API Gateway" },
  });
  renderApp("/");
  const nav = await screen.findByRole("complementary", { name: "Navigation" });
  fireEvent.doubleClick(await within(nav).findByRole("link", { name: "api-server" }));
  const name = within(nav).getByRole("textbox", { name: "Project name" });
  expect(name).toHaveValue("api-server");
  fireEvent.change(name, { target: { value: " API Gateway " } });
  fireEvent.keyDown(name, { key: "Enter" });
  await waitFor(() => expect(api.find("PATCH", "/v1/projects/p1")).toHaveLength(1));
  expect(api.find("PATCH", "/v1/projects/p1")[0].body).toEqual({ name: "api-gateway", display_name: "API Gateway" });
});

test("collects settled threads from every project and one-offs in one shelf, scoped to the org", async () => {
  vi.stubGlobal("EventSource", FakeEventSource);
  const second = { ...signedIn["GET /v1/projects"][0], id: "p3", name: "website", display_name: "Website" };
  const oneOff = { ...second, id: "one-off", name: "One-offs", display_name: "One-offs", one_off_for: "u1" };
  threadsApi([
    thread({ id: "active", title: "Active work" }).thread,
    thread({ id: "old", title: "Old project work", settled_at: daysAgo(3) }).thread,
    thread({ id: "other", project: second.id, title: "Website shipped", settled_at: daysAgo(1) }).thread,
    thread({ id: "once", project: oneOff.id, title: "One-off done", settled_at: daysAgo(2) }).thread,
    thread({ id: "foreign", project: "p2", title: "Another org", settled_at: daysAgo(1) }).thread,
  ], { "GET /v1/projects": [...signedIn["GET /v1/projects"], second, oneOff] });
  const { router } = renderApp("/projects/p1");
  const nav = await screen.findByRole("complementary", { name: "Navigation" });
  const shelf = await within(nav).findByRole("list", { name: "Settled threads" });
  const toggle = await within(shelf).findByRole("button", { name: /Settled\s*3/ });
  expect(within(nav).getAllByRole("button", { name: /Settled\s*3/ })).toHaveLength(1);
  expect(toggle).toHaveAttribute("aria-expanded", "false");
  fireEvent.click(toggle);
  const links = within(shelf).getAllByRole("link");
  expect(links.map((l) => l.textContent)).toEqual([
    expect.stringMatching(/^Website shipped/), expect.stringMatching(/^One-off done/), expect.stringMatching(/^Old project work/),
  ]);
  expect(links[0]).toHaveAttribute("href", "/projects/p3/threads/other");
  expect(within(shelf).queryByRole("link", { name: /Active work|Another org/ })).not.toBeInTheDocument();
  expect(within(nav).getByRole("link", { name: "Website" }).compareDocumentPosition(shelf) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

  // Navigation follows the row's own project, and collapsing retains the open thread.
  fireEvent.keyDown(document.body, { key: "j" });
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p1/threads/active"));
  fireEvent.keyDown(document.body, { key: "j" });
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p3/threads/other"));
  fireEvent.click(toggle);
  expect(within(shelf).getAllByRole("link")).toHaveLength(1);
  expect(within(shelf).getByRole("link", { name: /Website shipped/ })).toHaveAttribute("aria-current", "page");
});

test("a settled thread beyond the first page stays visible, and un-settling returns it to its project", async () => {
  const settled = Array.from({ length: 12 }, (_, i) => thread({ id: `s${i}`, title: `Settled ${i}:`, settled_at: daysAgo(i + 1) }).thread);
  vi.stubGlobal("EventSource", FakeEventSource);
  const api = threadsApi(settled);
  renderApp("/projects/p1/threads/s11");
  const nav = await screen.findByRole("complementary", { name: "Navigation" });
  const shelf = await within(nav).findByRole("list", { name: "Settled threads" });
  const route = await within(shelf).findByRole("link", { name: /Settled 11:/ });
  expect(within(shelf).getAllByRole("link")).toEqual([route]);
  fireEvent.click(within(shelf).getByRole("button", { name: /Settled\s*12/ }));
  expect(within(shelf).getAllByRole("link")).toHaveLength(11);
  fireEvent.click(within(shelf).getByRole("button", { name: "Show 1 more" }));
  expect(within(shelf).getAllByRole("link")).toHaveLength(12);
  fireEvent.click(within(route.closest("li")!).getByRole("button", { name: "Un-settle thread" }));
  await waitFor(() => expect(api.find("PATCH", "/v1/threads/s11/state").map((c) => c.body)).toContainEqual({ settled: false }));
  const projectList = within(nav).getByRole("list", { name: "api-server threads" });
  expect(await within(projectList).findByRole("link", { name: /Settled 11:/ })).toBeInTheDocument();
  expect(within(shelf).queryByRole("link", { name: /Settled 11:/ })).not.toBeInTheDocument();
});

test("a row's buttons settle, pin and snooze it; ⌘Z undoes the settle", async () => {
  const api = threadsApi([thread({ id: "t1", title: "Fix flaky auth test" }).thread, thread({ id: "t2", title: "Release notes" }).thread]);
  renderApp("/projects/p1");
  const nav = await screen.findByRole("complementary", { name: "Navigation" });
  const row = (await within(nav).findByRole("link", { name: /Release notes/ })).closest("li")!;

  fireEvent.click(within(row).getByRole("button", { name: "Settle thread" }));
  await waitFor(() => expect(api.find("PATCH", "/v1/threads/t2/state")[0]?.body).toEqual({ settled: true }));
  expect(await within(nav).findByRole("status")).toHaveTextContent("Settled,");
  await waitFor(() => expect(within(nav).queryByRole("link", { name: /Release notes/ })).not.toBeInTheDocument());
  fireEvent.keyDown(document.body, { key: "z", code: "KeyZ", ctrlKey: true });
  await waitFor(() => expect(api.find("PATCH", "/v1/threads/t2/state")[1]?.body).toEqual({ settled: false }));
  expect(await within(nav).findByRole("link", { name: /Release notes/ })).toBeInTheDocument();

  const first = (await within(nav).findByRole("link", { name: /Fix flaky auth test/ })).closest("li")!;
  fireEvent.click(within(first).getByRole("button", { name: "Pin thread" }));
  await waitFor(() => expect(api.find("PATCH", "/v1/threads/t1/state")[0]?.body).toEqual({ pinned: true }));
  expect(await within(first).findByRole("button", { name: "Unpin thread" })).toBeInTheDocument();

  fireEvent.click(within(first).getByRole("button", { name: "Snooze thread" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: /In 1 hour/ }));
  await waitFor(() => expect(api.find("PATCH", "/v1/threads/t1/state")[1]?.body).toHaveProperty("snoozed_until"));
  const until = Date.parse((api.find("PATCH", "/v1/threads/t1/state")[1].body as { snoozed_until: string }).snoozed_until);
  expect(Math.abs(until - (Date.now() + 3_600_000))).toBeLessThan(60_000);
});

test("pinned rows reorder by dragging one onto another", async () => {
  const api = threadsApi([
    thread({ id: "t1", title: "First", pinned: true, pin_order: 0 }).thread,
    thread({ id: "t2", title: "Second", pinned: true, pin_order: 1 }).thread,
  ]);
  renderApp("/projects/p1");
  const nav = await screen.findByRole("complementary", { name: "Navigation" });
  const second = await within(nav).findByRole("link", { name: /Second/ });
  const first = within(nav).getByRole("link", { name: /First/ });
  const data = new Map<string, string>();
  const dataTransfer = {
    setData: (k: string, v: string) => data.set(k, v),
    getData: (k: string) => data.get(k) ?? "",
    get types() {
      return [...data.keys()];
    },
  };
  fireEvent.dragStart(second, { dataTransfer });
  fireEvent.dragOver(first.closest("li")!, { dataTransfer });
  fireEvent.drop(first.closest("li")!, { dataTransfer });
  await waitFor(() => expect(api.find("PATCH", "/v1/threads/t2/state")[0]?.body).toEqual({ pinned: true, pin_order: 0 }));
  expect(api.find("PATCH", "/v1/threads/t1/state")[0]?.body).toEqual({ pinned: true, pin_order: 1 });
});

test("double-click renames a row in place; an unsent draft shows and can be discarded", async () => {
  const api = threadsApi([thread({ id: "t1", title: "Fix flaky auth test" }).thread]);
  renderApp("/projects/p1");
  const nav = await screen.findByRole("complementary", { name: "Navigation" });
  const link = await within(nav).findByRole("link", { name: /Fix flaky auth test/ });
  act(() => {
    useUi.getState().setDraft("t1", "half a thought");
    useDrafts.getState().setFiles("t1", [{ name: "thought.txt", media_type: "text/plain", data: btoa("half a thought") }]);
  });
  const li = link.closest("li")!;
  expect(within(li).getByRole("img", { name: "Unsent draft" })).toBeInTheDocument();
  fireEvent.click(within(li).getByRole("button", { name: "Discard draft" }));
  expect(useUi.getState().drafts.t1).toBeUndefined();
  expect(within(nav).getByRole("status")).toHaveTextContent("Discarded,");
  fireEvent.click(within(nav).getByRole("button", { name: /to undo/ }));
  expect(useUi.getState().drafts.t1).toBe("half a thought");
  expect(useDrafts.getState().files.t1).toEqual([{ name: "thought.txt", media_type: "text/plain", data: btoa("half a thought") }]);

  fireEvent.doubleClick(within(nav).getByRole("link", { name: /Fix flaky auth test/ }));
  const box = within(nav).getByRole("textbox", { name: "Thread title" });
  fireEvent.change(box, { target: { value: "Auth flake" } });
  fireEvent.keyDown(box, { key: "Enter" });
  await waitFor(() => expect(api.find("PATCH", "/v1/threads/t1")[0]?.body).toEqual({ title: "Auth flake" }));
  expect(await within(nav).findByRole("link", { name: /Auth flake/ })).toBeInTheDocument();
});

test("discard undo cannot restore account A's draft or attachment after account B activates", async () => {
  threadsApi([thread({ id: "t1", title: "Private draft" }).thread]);
  renderApp("/projects/p1");
  const nav = await screen.findByRole("complementary", { name: "Navigation" });
  const link = await within(nav).findByRole("link", { name: /Private draft/ });
  act(() => {
    useUi.getState().setDraft("t1", "ALICE SECRET");
    useDrafts.getState().setFiles("t1", [{ name: "secret.txt", media_type: "text/plain", data: btoa("ALICE SECRET") }]);
  });

  fireEvent.click(within(link.closest("li")!).getByRole("button", { name: "Discard draft" }));
  expect(useUi.getState().drafts.t1).toBeUndefined();
  expect(useDrafts.getState().files.t1).toBeUndefined();

  act(() => {
    useThreadSelection.setState({ ids: ["t1"], anchor: "t1" });
    useStepUp.getState().request("ALICE step-up reason");
    notify("ALICE notice");
  });
  fireEvent.keyDown(document.body, { key: "k", code: "KeyK", ctrlKey: true });
  expect(await screen.findByRole("dialog", { name: "Command palette" })).toBeInTheDocument();

  act(() => {
    clearSensitiveAccountState();
    activateAccountStorage(window.location.origin, "account-b");
  });
  expect(undoLatest()).toBe(false);
  expect(useThreadSelection.getState()).toEqual({ ids: [], anchor: undefined });
  expect(useStepUp.getState()).toMatchObject({ reason: undefined, done: false });
  expect(useUi.getState().drafts.t1).toBeUndefined();
  expect(useDrafts.getState().files.t1).toBeUndefined();
  await waitFor(() => expect(screen.queryByRole("dialog", { name: "Command palette" })).not.toBeInTheDocument());
  expect(screen.queryByText("ALICE step-up reason")).not.toBeInTheDocument();
  expect(screen.queryByText("ALICE notice")).not.toBeInTheDocument();
});

test("a row's menu marks it unread; picked rows get the bulk menu", async () => {
  const api = threadsApi([
    thread({ id: "t1", title: "Fix flaky auth test", latest_entry: 5 }).thread,
    thread({ id: "t2", title: "Release notes", latest_entry: 3 }).thread,
  ]);
  renderApp("/projects/p1");
  const nav = await screen.findByRole("complementary", { name: "Navigation" });
  fireEvent.contextMenu(await within(nav).findByRole("link", { name: /Release notes/ }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Mark unread" }));
  await waitFor(() => expect(api.find("PATCH", "/v1/threads/t2/state")[0]?.body).toEqual({ seen: false }));
  expect(await within(nav).findByRole("link", { name: /Release notes.*Done/ })).toBeInTheDocument();

  fireEvent.click(within(nav).getByRole("link", { name: /Fix flaky auth test/ }), { ctrlKey: true });
  fireEvent.click(within(nav).getByRole("link", { name: /Release notes/ }), { shiftKey: true });
  fireEvent.contextMenu(within(nav).getByRole("link", { name: /Release notes/ }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Pin (2)" }));
  await waitFor(() => expect(api.find("PATCH", "/v1/threads/t1/state").at(-1)?.body).toEqual({ pinned: true }));
  expect(api.find("PATCH", "/v1/threads/t2/state").at(-1)?.body).toEqual({ pinned: true });
});

test("the search finds titles and messages; a message's match opens find on it", async () => {
  vi.stubGlobal("EventSource", FakeEventSource);
  threadsApi([thread({ id: "t1", title: "Fix flaky auth test" }).thread, thread({ id: "t2", title: "Release notes" }).thread], {
    "GET /v1/threads/search": [{ thread: "t2", title: false, entry: 7, role: "assistant", excerpt: "the token expired" }],
  });
  const { router } = renderApp("/projects/p1");
  const nav = await screen.findByRole("complementary", { name: "Navigation" });
  fireEvent.change(await within(nav).findByRole("searchbox", { name: "Search threads" }), { target: { value: "token" } });
  const results = await within(nav).findByRole("region", { name: "Thread search results" });
  const hit = await within(results).findByRole("link", { name: /Release notes.*Agent: the token expired/ });
  fireEvent.click(hit);
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p1/threads/t2"));
  expect(await screen.findByDisplayValue("token")).toBeInTheDocument();
});

test("⌘B hides the sidebar and brings it back", async () => {
  fakeApi(signedIn);
  renderApp("/");
  await screen.findByRole("complementary", { name: "Navigation" });
  fireEvent.keyDown(document.body, { key: "b", code: "KeyB", ctrlKey: true });
  await waitFor(() => expect(screen.queryByRole("complementary", { name: "Navigation" })).not.toBeInTheDocument());
  fireEvent.click(screen.getByRole("button", { name: "Show the sidebar" }));
  expect(await screen.findByRole("complementary", { name: "Navigation" })).toBeInTheDocument();
});

test("+ by Projects opens the add-project dialog, not a field over the list", async () => {
  fakeApi(signedIn);
  renderApp("/");
  const nav = await screen.findByRole("complementary", { name: "Navigation" });
  await within(nav).findByRole("link", { name: /api-server/ });
  fireEvent.click(within(nav).getByRole("button", { name: "New project" }));
  expect(await screen.findByRole("dialog", { name: "Add project" })).toBeInTheDocument();
  expect(within(nav).queryByRole("textbox", { name: "Project name" })).not.toBeInTheDocument();
});
