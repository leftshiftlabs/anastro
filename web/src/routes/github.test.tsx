import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { GitSettings, GithubApp, GithubInstallation } from "@/api/types";
import { useUi } from "@/lib/store";
import { type Call, choose, fakeApi, ios, me, problem, renderApp, signedIn } from "@/test/fake-api";

const native = vi.hoisted(() => ({
  enabled: false,
  createGithubApp: vi.fn(),
  openExternal: vi.fn(),
  notify: vi.fn(),
  setWaiting: vi.fn(),
  onReconnect: () => () => {},
  onLink: () => () => {},
}));
vi.mock("@/lib/desktop", () => ({ get desktop() { return native.enabled ? native : null; } }));

beforeEach(() => {
  native.enabled = false;
  native.createGithubApp.mockReset();
  native.openExternal.mockReset();
  useUi.setState({ org: "o2" });
  sessionStorage.clear();
});
afterEach(() => vi.unstubAllGlobals());

const app: GithubApp = {
  app_id: 4242,
  slug: "anastro-acme",
  name: "Anastro acme",
  owner: "acme",
  html_url: "https://github.com/apps/anastro-acme",
  bot: "anastro-acme[bot]",
  user_authorization: true,
  webhooks: true,
  created_at: "2026-01-01T00:00:00Z",
};

function installation(over: Partial<GithubInstallation> = {}): GithubInstallation {
  return { id: 7, account: "acme", account_type: "Organization", repository_selection: "selected", org: "o2", suspended: false, removed: false, ...over };
}

const git: GitSettings = { author: "user", committer: "bot", trailers: [], branch_prefix: "anastro/", signing: "verified" };

const configured = {
  ...signedIn,
  "GET /v1/integrations/github/app": app,
  "GET /v1/orgs/:org/github/installations": [installation()],
  "GET /v1/integrations/github/installations": [installation(), installation({ id: 8, account: "stray", account_type: "User", org: null })],
  "GET /v1/projects/:project/repos": [{ repo: "acme/ios", installation_id: 7, write: true, added_at: "2026-01-02T00:00:00Z" }],
  "GET /v1/integrations/github/user": () => problem(404, "no GitHub account linked"),
  "GET /v1/orgs/:org/git": git,
};

test("shows the app, the org's installations and links to each project's repositories", async () => {
  fakeApi(configured);
  renderApp("/settings/github");
  expect(await screen.findByTestId("github-app")).toHaveTextContent("Anastro acme");
  expect(screen.getByTestId("github-app")).toHaveTextContent("commits as anastro-acme[bot]");
  expect(await screen.findByTestId("installation-acme")).toHaveTextContent("Organization · selected repositories");
  expect(await screen.findByTestId("unclaimed-stray")).toHaveTextContent("No org");
  expect(screen.getByRole("link", { name: `${ios.name} settings` })).toHaveAttribute("href", `/projects/${ios.id}/settings`);
  // Your own account is on Settings → Account.
  expect(screen.queryByRole("button", { name: "Link GitHub account" })).toBeNull();
});

test("the desktop and phone apps open links to other sites in the system browser", async () => {
  native.enabled = true;
  fakeApi(configured);
  renderApp("/settings/github");
  const link = (await screen.findByText("On GitHub")).closest("a")!;
  expect(fireEvent.click(link)).toBe(false);
  expect(native.openExternal).toHaveBeenCalledWith(app.html_url);
  expect(window.open("https://example.com/docs")).toBeNull();
  expect(native.openExternal).toHaveBeenLastCalledWith("https://example.com/docs");

  // The UI's own pages stay in the app.
  native.openExternal.mockReset();
  fireEvent.click(screen.getByRole("link", { name: "Account" }));
  expect(native.openExternal).not.toHaveBeenCalled();
});

test("a browser opens links to other sites itself", async () => {
  fakeApi(configured);
  renderApp("/settings/github");
  const link = (await screen.findByText("On GitHub")).closest("a")!;
  link.addEventListener("click", (e) => e.preventDefault());
  fireEvent.click(link);
  expect(native.openExternal).not.toHaveBeenCalled();
});

test("a cluster admin creates the app through GitHub's manifest flow", async () => {
  const fake = fakeApi({
    ...signedIn,
    "GET /v1/integrations/github/app": () => problem(409, "this cluster has no GitHub App yet"),
    "POST /v1/integrations/github/app/manifest": {
      post_url: "https://github.com/settings/apps/new?state=st",
      manifest: { name: "Anastro" },
      state: "st",
    },
  });
  const submit = vi.spyOn(HTMLFormElement.prototype, "submit").mockImplementation(() => {});
  renderApp("/settings/github");
  fireEvent.click(await screen.findByRole("button", { name: "Create GitHub App" }));
  fireEvent.change(screen.getByRole("textbox", { name: "GitHub organization" }), { target: { value: "acme" } });
  fireEvent.click(screen.getByRole("button", { name: "Continue on GitHub" }));
  await waitFor(() => expect(submit).toHaveBeenCalled());
  const [req] = fake.find("POST", "/v1/integrations/github/app/manifest");
  expect(req!.body).toMatchObject({
    redirect_url: `${window.location.origin}/settings/github`,
    ui_url: window.location.origin,
    github_org: "acme",
  });
  const form = submit.mock.contexts[0] as HTMLFormElement;
  expect(form.action).toBe("https://github.com/settings/apps/new?state=st");
  expect((form.elements.namedItem("manifest") as HTMLInputElement).value).toBe('{"name":"Anastro"}');
  form.remove();
  submit.mockRestore();
});

test("the desktop app submits the manifest through its browser handoff and displays the registered app", async () => {
  native.enabled = true;
  let finish!: (app: GithubApp) => void;
  let created = false;
  native.createGithubApp.mockImplementation(() => new Promise<GithubApp>((resolve) => { finish = resolve; }));
  const fake = fakeApi({
    ...signedIn,
    "GET /v1/integrations/github/app": () => created ? app : problem(409, "no app"),
  });
  const submit = vi.spyOn(HTMLFormElement.prototype, "submit").mockImplementation(() => {});
  renderApp("/settings/github");
  fireEvent.click(await screen.findByRole("button", { name: "Create GitHub App" }));
  fireEvent.change(screen.getByRole("textbox", { name: "Name" }), { target: { value: "Anastro acme" } });
  fireEvent.change(screen.getByRole("textbox", { name: "GitHub organization" }), { target: { value: " acme " } });
  fireEvent.click(screen.getByRole("switch", { name: "Administration" }));
  fireEvent.click(screen.getByRole("button", { name: "Continue on GitHub" }));
  await waitFor(() => expect(native.createGithubApp).toHaveBeenCalledWith({
    name: "Anastro acme", github_org: "acme", administration: true, public: true,
    redirect_url: `${window.location.origin}/settings/github`, ui_url: window.location.origin,
  }));
  expect(await screen.findByRole("button", { name: /Waiting for GitHub/ })).toBeDisabled();
  expect(submit).not.toHaveBeenCalled();
  expect(fake.find("POST", "/v1/integrations/github/app/manifest")).toHaveLength(0);
  created = true;
  finish(app);
  expect(await screen.findByTestId("github-app")).toHaveTextContent("Anastro acme");
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  submit.mockRestore();
});

test("a failed native GitHub handoff shows an error and allows retrying", async () => {
  native.enabled = true;
  native.createGithubApp.mockRejectedValue("Could not open the browser");
  fakeApi({ ...signedIn, "GET /v1/integrations/github/app": () => problem(409, "no app") });
  renderApp("/settings/github");
  fireEvent.click(await screen.findByRole("button", { name: "Create GitHub App" }));
  fireEvent.click(screen.getByRole("button", { name: "Continue on GitHub" }));
  expect(await screen.findByText("Could not open the browser")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Continue on GitHub" })).toBeEnabled();
});

test("removing the app requires confirmation and allows creating a replacement", async () => {
  let removed = false;
  const fake = fakeApi({
    ...configured,
    "GET /v1/integrations/github/app": () => (removed ? problem(409, "no app") : app),
    "DELETE /v1/integrations/github/app": () => {
      removed = true;
    },
  });
  const { queryClient } = renderApp("/settings/github");
  queryClient.setQueryData(["project", "other", "repos"], [{ repo: "acme/old" }]);
  const row = await screen.findByTestId("github-app");
  await screen.findByRole("link", { name: `${ios.name} settings` });
  fireEvent.click(within(row).getByRole("button", { name: "Remove" }));
  let dialog = await screen.findByRole("dialog", { name: "Remove Anastro acme?" });
  expect(dialog).toHaveTextContent("everyone's linked GitHub accounts");
  expect(fake.find("DELETE", "/v1/integrations/github/app")).toHaveLength(0);
  fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(fake.find("DELETE", "/v1/integrations/github/app")).toHaveLength(0);

  fireEvent.click(within(row).getByRole("button", { name: "Remove" }));
  dialog = await screen.findByRole("dialog", { name: "Remove Anastro acme?" });
  fireEvent.click(within(dialog).getByRole("button", { name: "Remove" }));
  expect(await screen.findByRole("button", { name: "Create GitHub App" })).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Use an existing app" })).toBeInTheDocument();
  expect(screen.queryByTestId("github-app")).toBeNull();
  expect(fake.find("DELETE", "/v1/integrations/github/app")).toHaveLength(1);
  expect(queryClient.getQueryData(["project", "other", "repos"])).toBeUndefined();
});

test("a failed app removal keeps the app and displays the error", async () => {
  fakeApi({ ...configured, "DELETE /v1/integrations/github/app": () => problem(500, "could not remove app") });
  renderApp("/settings/github");
  fireEvent.click(within(await screen.findByTestId("github-app")).getByRole("button", { name: "Remove" }));
  const dialog = await screen.findByRole("dialog", { name: "Remove Anastro acme?" });
  fireEvent.click(within(dialog).getByRole("button", { name: "Remove" }));
  expect(await screen.findByText("could not remove app")).toBeInTheDocument();
  expect(screen.getByTestId("github-app")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Create GitHub App" })).toBeNull();
});

test("an org admin cannot remove the cluster's app", async () => {
  fakeApi({ ...configured, "GET /v1/auth/whoami": { ...me, cluster_role: null } });
  renderApp("/settings/github");
  const row = await screen.findByTestId("github-app");
  expect(within(row).getByRole("link", { name: "On GitHub" })).toBeInTheDocument();
  expect(within(row).queryByRole("button", { name: "Remove" })).toBeNull();
});

test("someone who isn't a cluster admin is told who registers the app", async () => {
  fakeApi({
    ...signedIn,
    "GET /v1/auth/whoami": { ...me, cluster_role: null },
    "GET /v1/integrations/github/app": () => problem(409, "no app"),
  });
  renderApp("/settings/github");
  expect(await screen.findByText(/A cluster admin creates it/)).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Create GitHub App" })).toBeNull();
});

test("GitHub coming back from the manifest flow registers the app", async () => {
  sessionStorage.setItem("anastro.github.pending", JSON.stringify({ kind: "app", state: "st" }));
  const fake = fakeApi({ ...configured, "POST /v1/integrations/github/app/conversions": app });
  const { router } = renderApp("/settings/github?code=c0de&state=st");
  expect(await screen.findByTestId("github-outcome")).toHaveTextContent("Registered the GitHub App Anastro acme");
  expect(fake.find("POST", "/v1/integrations/github/app/conversions")[0]!.body).toEqual({ code: "c0de", state: "st" });
  await waitFor(() => expect(router.state.location.search).toEqual({}));
});

test("an install links to the org it began in", async () => {
  sessionStorage.setItem("anastro.github.pending", JSON.stringify({ kind: "install", state: "is", org: "o2" }));
  const fake = fakeApi({ ...configured, "POST /v1/orgs/:org/github/installations": installation() });
  renderApp("/settings/github?installation_id=7&setup_action=install&state=is");
  expect(await screen.findByTestId("github-outcome")).toHaveTextContent("Installed on acme and linked to the org.");
  expect(fake.find("POST", "/v1/orgs/o2/github/installations")[0]!.body).toEqual({ installation_id: 7, state: "is" });
});

test("an install in the system browser finishes when the app is back in front", async () => {
  native.enabled = true;
  let linked: GithubInstallation[] = [];
  const fake = fakeApi({
    ...configured,
    "POST /v1/orgs/:org/github/install": { url: "https://github.com/apps/anastro-acme/installations/new?state=is", state: "is" },
    "POST /v1/orgs/:org/github/installations/claim": () => ({ linked }),
  });
  renderApp("/settings/github");
  fireEvent.click(await screen.findByRole("button", { name: "Install on GitHub" }));
  await waitFor(() => expect(native.openExternal).toHaveBeenCalledWith("https://github.com/apps/anastro-acme/installations/new?state=is"));
  expect(await screen.findByTestId("github-installing")).toHaveTextContent("come back here");

  // GitHub has nothing yet: still waiting.
  await waitFor(() => expect(fake.find("POST", "/v1/orgs/o2/github/installations/claim").length).toBeGreaterThan(0));
  expect(fake.find("POST", "/v1/orgs/o2/github/installations/claim")[0]!.body).toEqual({ state: "is" });
  expect(screen.getByTestId("github-installing")).toBeInTheDocument();

  linked = [installation({ id: 9, account: "leftshift" })];
  fireEvent(window, new Event("focus"));
  expect(await screen.findByTestId("github-claimed")).toHaveTextContent("Installed on leftshift and linked to the org.");
  expect(screen.queryByTestId("github-installing")).toBeNull();
  expect(sessionStorage.getItem("anastro.github.installing")).toBeNull();
});

test("in a browser, GitHub opens in a new tab and a spent state ends the wait", async () => {
  const tab = { opener: {} as unknown, location: { href: "" }, close: vi.fn() };
  vi.stubGlobal("open", vi.fn(() => tab));
  fakeApi({
    ...configured,
    "POST /v1/orgs/:org/github/install": { url: "https://github.com/apps/anastro-acme/installations/new?state=is", state: "is" },
    "POST /v1/orgs/:org/github/installations/claim": () => problem(400, "unknown or expired state: install again"),
  });
  renderApp("/settings/github");
  fireEvent.click(await screen.findByRole("button", { name: "Install on GitHub" }));
  await waitFor(() => expect(tab.location.href).toBe("https://github.com/apps/anastro-acme/installations/new?state=is"));
  expect(tab.opener).toBeNull();
  await waitFor(() => expect(screen.queryByTestId("github-installing")).toBeNull());
});

test("says how to turn GitHub on when the cluster has it off", async () => {
  fakeApi({ ...signedIn, "GET /v1/integrations/github/app": () => problem(503, "GitHub isn't enabled on this cluster") });
  renderApp("/settings/github");
  expect(await screen.findByTestId("github-disabled")).toHaveTextContent("GitHub isn't enabled on this cluster");
});

test("an org admin sets a fixed commit author, the branch prefix and a trailer", async () => {
  const fake = fakeApi({ ...configured, "PUT /v1/orgs/:org/git": (c: Call) => c.body });
  renderApp("/settings/github");
  await choose("Commit author", "A fixed name and email");
  fireEvent.change(await screen.findByRole("textbox", { name: "Author name" }), { target: { value: "Acme Bot" } });
  fireEvent.change(screen.getByRole("textbox", { name: "Author email" }), { target: { value: "bot@acme.dev" } });
  fireEvent.change(screen.getByRole("textbox", { name: "Branch prefix" }), { target: { value: "agents/" } });
  fireEvent.change(screen.getByRole("textbox", { name: "Trailers" }), { target: { value: "Co-authored-by: {user.name} <{user.github_email}>\n\n" } });
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() =>
    expect(fake.find("PUT", "/v1/orgs/o2/git")[0]?.body).toEqual({
      ...git,
      author: "fixed",
      author_name: "Acme Bot",
      author_email: "bot@acme.dev",
      branch_prefix: "agents/",
      trailers: ["Co-authored-by: {user.name} <{user.github_email}>"],
    }),
  );
  await waitFor(() => expect(screen.queryByRole("button", { name: "Save" })).toBeNull());
});
