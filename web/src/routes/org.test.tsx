import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { expect, test } from "vitest";
import { useUi } from "@/lib/store";
import { acme, fakeApi, personal, renderApp, signedIn } from "@/test/fake-api";

test("creates an org from the sidebar and switches into it", async () => {
  const made = { id: "o3", name: "new-team", personal: false, role: "owner", created_at: "2026-01-01T00:00:00Z" };
  let orgs = [personal, acme];
  const api = fakeApi({
    ...signedIn,
    "GET /v1/orgs": () => orgs,
    "POST /v1/orgs": () => {
      orgs = [...orgs, made];
      return made;
    },
  });
  const { router } = renderApp("/projects/p1");
  const nav = await screen.findByRole("complementary", { name: "Navigation" });
  fireEvent.click(await within(nav).findByRole("button", { name: /^Org: / }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "New org" }));
  fireEvent.change(await screen.findByRole("textbox", { name: "Org name" }), { target: { value: "New Team" } });
  fireEvent.click(screen.getByRole("button", { name: "Create org" }));
  await waitFor(() => expect(api.find("POST", "/v1/orgs")[0]?.body).toEqual({ name: "new-team" }));
  await waitFor(() => expect(useUi.getState().org).toBe("o3"));
  // An org with no projects yet opens on Welcome, to add one.
  await waitFor(() => expect(router.state.location.pathname).toBe("/welcome"));
  expect(await within(nav).findByRole("button", { name: "Org: new-team" })).toBeInTheDocument();
});

test("lists your orgs, renames and deletes the current shared one", async () => {
  const api = fakeApi({
    ...signedIn,
    "GET /v1/orgs": [personal, { ...acme, role: "owner" }],
    "PATCH /v1/orgs/:org": { ...acme, name: "acme-inc", role: "owner" },
    "DELETE /v1/orgs/:org": null,
  });
  useUi.setState({ org: "o2" });
  const { router } = renderApp("/settings/org");
  expect(await screen.findByTestId("org-frank")).toHaveTextContent("personal");
  expect(screen.getByTestId("org-acme")).toHaveTextContent("current");
  fireEvent.change(screen.getByRole("textbox", { name: "Org name" }), { target: { value: "acme-inc" } });
  fireEvent.click(screen.getByRole("button", { name: "Rename" }));
  await waitFor(() => expect(api.find("PATCH", "/v1/orgs/o2")[0]?.body).toEqual({ name: "acme-inc" }));

  fireEvent.click(screen.getByRole("button", { name: "Delete" }));
  const dialog = await screen.findByRole("dialog");
  fireEvent.click(within(dialog).getByRole("button", { name: "Delete" }));
  await waitFor(() => expect(api.find("DELETE", "/v1/orgs/o2")).toHaveLength(1));
  await waitFor(() => expect(router.state.location.pathname).toBe("/"));
  await waitFor(() => expect(useUi.getState().org).toBe("o1"));
});

test("a personal org can't be deleted", async () => {
  fakeApi(signedIn);
  useUi.setState({ org: "o1" });
  renderApp("/settings/org");
  expect(await screen.findByTestId("org-frank")).toHaveTextContent("current");
  expect(screen.queryByRole("button", { name: "Delete" })).toBeNull();
});
