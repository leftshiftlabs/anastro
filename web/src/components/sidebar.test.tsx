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
