import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { useUi } from "@/lib/store";
import { acme, type Call, choose, fakeApi, ios, me, personal, renderApp, signedIn } from "@/test/fake-api";

beforeEach(() => useUi.setState({ org: "o2" }));
afterEach(() => vi.unstubAllGlobals());

const frank = { user_id: me.id, name: "frank", role: "owner", created_at: "2026-01-01T00:00:00Z" };
const dana = { user_id: "u2", name: "dana", role: "member", created_at: "2026-01-02T00:00:00Z" };

const routes = {
  ...signedIn,
  "GET /v1/orgs/:org/members": [frank, dana],
  "GET /v1/projects/:project/members": [frank],
  "GET /v1/projects/:project/repos": [{ repo: "acme/ios", installation_id: 7, write: true, added_at: "2026-01-02T00:00:00Z" }],
  "GET /v1/projects/:project/repos/available": [
    { repo: "acme/ios", installation_id: 7, private: true },
    { repo: "acme/web", installation_id: 7, private: true },
    { repo: "acme/docs", installation_id: 7, private: false },
  ],
  "GET /v1/projects/:project/secrets": { bindings: [], needed: [], settings: { allow_save: false, save_approval: "always" } },
  "GET /v1/projects/:project/secret-approvals": [],
  "GET /v1/projects/:project/secret-saves": [],
  "GET /v1/orgs/:org/secrets/connections": [],
  "GET /v1/projects/:project/inference": { machine_tokens: false, cluster_allows: true, can_edit: true },
  "GET /v1/projects/:project/machine-defaults": { environment: null, capabilities: null },
};

test("the sidebar's project menu opens the project's settings", async () => {
  fakeApi(routes);
  const { router } = renderApp("/");
  fireEvent.click(await screen.findByRole("button", { name: `${ios.display_name} actions` }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Project settings" }));
  await waitFor(() => expect(router.state.location.pathname).toBe(`/projects/${ios.id}/settings`));
  expect(await screen.findByTestId("repo-acme/ios")).toHaveTextContent("Read-write");
});

test("adds a repository picked from the org's installations, and removes one", async () => {
  const fake = fakeApi({
    ...routes,
    "POST /v1/projects/:project/repos": (c: Call) => ({ ...(c.body as object), installation_id: 7, added_at: "2026-01-04T00:00:00Z" }),
    "DELETE /v1/projects/:project/repos/:owner/:name": undefined,
  });
  renderApp(`/projects/${ios.id}/settings`);
  await screen.findByTestId("repo-acme/ios");
  // GitHub is read only once the picker opens.
  expect(fake.find("GET", `/v1/projects/${ios.id}/repos/available`)).toHaveLength(0);
  fireEvent.click(screen.getByRole("switch", { name: "Read-write" }));
  fireEvent.click(screen.getByRole("combobox", { name: "Add repository" }));
  expect(await screen.findByRole("option", { name: /acme\/docs/ })).toHaveTextContent("Public");
  expect(screen.queryByRole("option", { name: /acme\/ios/ })).toBeNull();
  fireEvent.change(screen.getByRole("combobox", { name: "Search repositories" }), { target: { value: "web" } });
  await waitFor(() => expect(screen.queryByRole("option", { name: /acme\/docs/ })).toBeNull());
  fireEvent.click(screen.getByRole("option", { name: /acme\/web/ }));
  await waitFor(() => expect(fake.find("POST", `/v1/projects/${ios.id}/repos`)[0]?.body).toEqual({ repo: "acme/web", write: false }));

  fireEvent.click(within(screen.getByTestId("repo-acme/ios")).getByRole("button", { name: "Remove acme/ios" }));
  fireEvent.click(await screen.findByRole("button", { name: "Remove" }));
  await waitFor(() => expect(fake.find("DELETE", `/v1/projects/${ios.id}/repos/acme/ios`)).toHaveLength(1));
});

test("reads the installations' repositories again on reopen and on Refresh", async () => {
  let repos = [{ repo: "acme/web", installation_id: 7, private: true }];
  const fake = fakeApi({ ...routes, "GET /v1/projects/:project/repos/available": () => repos });
  renderApp(`/projects/${ios.id}/settings`);
  await screen.findByTestId("repo-acme/ios");
  const picker = screen.getByRole("combobox", { name: "Add repository" });
  fireEvent.click(picker);
  await screen.findByRole("option", { name: /acme\/web/ });

  repos = [...repos, { repo: "acme/api", installation_id: 7, private: true }];
  fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
  await screen.findByRole("option", { name: /acme\/api/ });
  expect(fake.find("GET", `/v1/projects/${ios.id}/repos/available`)).toHaveLength(2);

  fireEvent.keyDown(screen.getByRole("combobox", { name: "Search repositories" }), { key: "Escape" });
  await waitFor(() => expect(screen.queryByRole("option", { name: /acme\/api/ })).toBeNull());
  fireEvent.click(picker);
  await waitFor(() => expect(fake.find("GET", `/v1/projects/${ios.id}/repos/available`)).toHaveLength(3));
});

test("adds an org member to the project and changes their role", async () => {
  const added = { ...dana, role: "viewer", created_at: "2026-01-05T00:00:00Z" };
  const fake = fakeApi({
    ...routes,
    "PUT /v1/projects/:project/members/:user": (c: Call) => [frank, { ...added, role: (c.body as { role: string }).role }],
  });
  renderApp(`/projects/${ios.id}/settings`);
  expect(await screen.findByTestId("project-member-frank")).toHaveTextContent("you");
  await choose("Member to add", "dana");
  await choose("Role for the new member", "Viewer");
  fireEvent.click(screen.getByRole("button", { name: "Add" }));
  await waitFor(() => expect(fake.find("PUT", `/v1/projects/${ios.id}/members/u2`)[0]?.body).toEqual({ role: "viewer" }));
  await screen.findByTestId("project-member-dana");
  await choose("Role of dana", "Editor");
  await waitFor(() => expect(fake.find("PUT", `/v1/projects/${ios.id}/members/u2`)[1]?.body).toEqual({ role: "editor" }));
});

test("saves the project's machine defaults", async () => {
  const fake = fakeApi({
    ...routes,
    "GET /v1/projects/:project/machine-defaults": { environment: { kind: "macos" }, capabilities: ["xcode"] },
    "PUT /v1/projects/:project/machine-defaults": { environment: { kind: "macos" }, capabilities: ["xcode", "ios-simulator"] },
  });
  renderApp(`/projects/${ios.id}/settings`);
  const caps = await screen.findByRole("textbox", { name: "Default capabilities" });
  fireEvent.change(caps, { target: { value: "xcode, ios-simulator" } });
  fireEvent.click(screen.getByRole("button", { name: "Save defaults" }));
  await waitFor(() =>
    expect(fake.find("PUT", `/v1/projects/${ios.id}/machine-defaults`)[0]?.body).toEqual({ environment: { kind: "macos" }, capabilities: ["xcode", "ios-simulator"] }),
  );
});

test("a project owner lets agents in its machines use the org's accounts", async () => {
  const fake = fakeApi({
    ...routes,
    "PATCH /v1/projects/:project/inference": { machine_tokens: true, cluster_allows: true, can_edit: true },
  });
  renderApp(`/projects/${ios.id}/settings`);
  const row = await screen.findByTestId("machine-tokens-ios-app");
  const toggle = within(row).getByRole("switch", { name: "Machine tokens for ios-app" });
  await waitFor(() => expect(toggle).not.toHaveAttribute("data-disabled"));
  fireEvent.click(toggle);
  await waitFor(() => expect(toggle).toBeChecked());
  expect(fake.find("PATCH", `/v1/projects/${ios.id}/inference`)[0]?.body).toEqual({ machine_tokens: true });
});

test("machine tokens say when the cluster or the project's owners decide", async () => {
  fakeApi({ ...routes, "GET /v1/projects/:project/inference": { machine_tokens: true, cluster_allows: false, can_edit: false } });
  renderApp(`/projects/${ios.id}/settings`);
  const row = await screen.findByTestId("machine-tokens-ios-app");
  await waitFor(() => expect(row).toHaveTextContent("allow_machine_tokens"));
  const toggle = within(row).getByRole("switch", { name: "Machine tokens for ios-app" });
  expect(toggle).toBeChecked();
  expect(toggle).toHaveAttribute("data-disabled");
});

test("a project editor sees the settings but can't change them", async () => {
  fakeApi({
    ...routes,
    "GET /v1/orgs": [personal, { ...acme, role: "member" }],
    "GET /v1/projects/:project/members": [{ ...frank, role: "editor" }, { ...dana, role: "owner" }],
  });
  renderApp(`/projects/${ios.id}/settings`);
  const row = await screen.findByTestId("repo-acme/ios");
  expect(within(row).queryByRole("button", { name: "Remove acme/ios" })).toBeNull();
  expect(screen.queryByRole("combobox", { name: "Add repository" })).toBeNull();
  expect(await screen.findByTestId("project-member-dana")).toHaveTextContent("owner");
  expect(screen.queryByRole("combobox", { name: "Role of dana" })).toBeNull();
  expect(await screen.findByRole("textbox", { name: "Default capabilities" })).toBeDisabled();
  expect(screen.queryByRole("button", { name: "Save defaults" })).toBeNull();
});

test("with boards on, the project's owners add Linear teams and see its triggers", async () => {
  const fake = fakeApi({
    ...routes,
    "GET /v1/projects": [{ ...ios, boards: true }],
    "GET /v1/projects/:project/linear-teams": [{ id: "team-ops", key: "OPS", name: "Operations", workspace: "w1" }],
    "GET /v1/orgs/:org/linear": [
      { id: "w1", name: "Acme", url_key: "acme", client_id: "c", webhook: "registered", connected_at: "2026-01-01T00:00:00Z" },
    ],
    "GET /v1/orgs/:org/linear/:workspace/teams": [
      { id: "team-ops", key: "OPS", name: "Operations", workspace: "w1" },
      { id: "team-eng", key: "ENG", name: "Engineering", workspace: "w1" },
    ],
    "POST /v1/projects/:project/linear-teams": { id: "team-eng", key: "ENG", name: "Engineering", workspace: "w1" },
    "GET /v1/projects/:project/triggers": [],
    "GET /v1/projects/:project/boards": [],
  });
  renderApp(`/projects/${ios.id}/settings`);
  expect(await screen.findByText("Operations")).toBeInTheDocument();
  expect(await screen.findByText("No triggers yet.")).toBeInTheDocument();
  fireEvent.click(await screen.findByRole("button", { name: /Add team/ }));
  await waitFor(() => expect(fake.find("POST", `/v1/projects/${ios.id}/linear-teams`)).toHaveLength(1));
  expect(fake.find("POST", `/v1/projects/${ios.id}/linear-teams`)[0].body).toEqual({ workspace: "w1", team: "team-eng" });
});
