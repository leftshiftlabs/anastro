import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { expect, test } from "vitest";
import { fakeApi, renderApp, signedIn, thread } from "@/test/fake-api";

test("switches orgs, and shows the current org's projects", async () => {
  fakeApi(signedIn);
  const { router } = renderApp("/");
  const nav = await screen.findByRole("complementary", { name: "Navigation" });
  expect(await within(nav).findByRole("link", { name: /api-server/ })).toBeInTheDocument();
  expect(within(nav).queryByRole("link", { name: /ios-app/ })).not.toBeInTheDocument();

  fireEvent.change(within(nav).getByRole("combobox", { name: "Org" }), { target: { value: "o2" } });
  expect(await within(nav).findByRole("link", { name: /ios-app/ })).toBeInTheDocument();
  expect(within(nav).queryByRole("link", { name: /api-server/ })).not.toBeInTheDocument();
  expect(router.state.location.pathname).toBe("/");
});

test("follows the org of the project you open, and leaves it when you switch", async () => {
  fakeApi(signedIn);
  const { router } = renderApp("/projects/p2");
  const nav = await screen.findByRole("complementary", { name: "Navigation" });
  const org = await within(nav).findByRole("combobox", { name: "Org" });
  await waitFor(() => expect(org).toHaveValue("o2"));
  fireEvent.change(org, { target: { value: "o1" } });
  await waitFor(() => expect(router.state.location.pathname).toBe("/"));
  await waitFor(() => expect(org).toHaveValue("o1"));
  expect(await within(nav).findByRole("link", { name: /api-server/ })).toBeInTheDocument();
});

test("lists the project's threads and moves through them with j and k", async () => {
  fakeApi({
    ...signedIn,
    "GET /v1/threads": [thread({ id: "t1", title: "Fix flaky auth test", status: "running" }).thread, thread({ id: "t2", title: "Release notes" }).thread],
    "GET /v1/threads/:id": (_: unknown, p: Record<string, string>) => thread({ id: p.id }),
    "GET /v1/threads/:id/entries": { entries: [], next_before: null },
  });
  const { router } = renderApp("/projects/p1/threads/t1");
  const nav = await screen.findByRole("complementary", { name: "Navigation" });
  expect(await within(nav).findByRole("link", { name: /Fix flaky auth test/ })).toBeInTheDocument();
  expect(within(nav).getByRole("img", { name: "running" })).toBeInTheDocument();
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

test("⌘⇧O starts a thread: in the org's one project, or picked in the palette", async () => {
  const docs = { id: "p3", org_id: "o1", name: "docs", created_at: "2026-01-01T00:00:00Z" };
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
    "GET /v1/threads": () => list,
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
    "POST /v1/projects": { id: "p9", org_id: "o1", name: "new-one", created_at: "2026-01-01T00:00:00Z" },
  });
  renderApp("/");
  fireEvent.click(await screen.findByRole("button", { name: /New project/ }));
  const name = screen.getByRole("textbox", { name: "Project name" });
  fireEvent.change(name, { target: { value: "new-one" } });
  fireEvent.submit(name);
  await waitFor(() => expect(api.find("POST", "/v1/projects")).toHaveLength(1));
  expect(api.find("POST", "/v1/projects")[0].body).toEqual({ org: "o1", name: "new-one" });
});
