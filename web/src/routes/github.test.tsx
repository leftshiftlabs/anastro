import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { GitSettings, GithubApp, GithubInstallation } from "@/api/types";
import { useUi } from "@/lib/store";
import { type Call, choose, fakeApi, ios, me, problem, renderApp, signedIn } from "@/test/fake-api";

beforeEach(() => {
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

test("shows the app, the org's installations, each project's repositories and your account", async () => {
  fakeApi(configured);
  renderApp("/settings/github");
  expect(await screen.findByTestId("github-app")).toHaveTextContent("Anastro acme");
  expect(screen.getByTestId("github-app")).toHaveTextContent("commits as anastro-acme[bot]");
  expect(await screen.findByTestId("installation-acme")).toHaveTextContent("Organization · selected repositories");
  expect(await screen.findByTestId("unclaimed-stray")).toHaveTextContent("No org");
  const repos = await screen.findByRole("list", { name: `${ios.name} repositories` });
  expect(repos).toHaveTextContent("acme/ios");
  expect(repos).toHaveTextContent("Read-write");
  expect(await screen.findByRole("button", { name: "Link GitHub account" })).toBeInTheDocument();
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
  submit.mockRestore();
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

test("an install links to the org it began in, and an account link finishes", async () => {
  sessionStorage.setItem("anastro.github.pending", JSON.stringify({ kind: "install", state: "is", org: "o2" }));
  const fake = fakeApi({ ...configured, "POST /v1/orgs/:org/github/installations": installation() });
  const view = renderApp("/settings/github?installation_id=7&setup_action=install&state=is");
  expect(await screen.findByTestId("github-outcome")).toHaveTextContent("Installed on acme and linked to the org.");
  expect(fake.find("POST", "/v1/orgs/o2/github/installations")[0]!.body).toEqual({ installation_id: 7, state: "is" });
  view.unmount();

  sessionStorage.setItem("anastro.github.pending", JSON.stringify({ kind: "user", state: "us" }));
  const linked = fakeApi({
    ...configured,
    "POST /v1/integrations/github/user": { login: "frank", github_id: 1, email: "1+frank@users.noreply.github.com", linked_at: "2026-01-03T00:00:00Z" },
  });
  renderApp("/settings/github?code=u5er&state=us");
  expect(await screen.findByTestId("github-outcome")).toHaveTextContent("Linked GitHub account frank.");
  expect(linked.find("POST", "/v1/integrations/github/app/conversions")).toHaveLength(0);
});

test("a project owner adds and removes repositories", async () => {
  const fake = fakeApi({
    ...configured,
    "POST /v1/projects/:project/repos": (c: Call) => ({ ...(c.body as object), installation_id: 7, added_at: "2026-01-04T00:00:00Z" }),
    "DELETE /v1/projects/:project/repos/:owner/:name": undefined,
  });
  renderApp("/settings/github");
  const row = await screen.findByTestId(`repos-${ios.name}`);
  const input = within(row).getByRole("textbox", { name: `Add a repository to ${ios.name}` });
  fireEvent.change(input, { target: { value: "acme/web" } });
  fireEvent.click(within(row).getByRole("switch", { name: "Read-write" }));
  fireEvent.click(within(row).getByRole("button", { name: "Add" }));
  await waitFor(() => expect(fake.find("POST", "/v1/projects/p2/repos")[0]?.body).toEqual({ repo: "acme/web", write: false }));

  fireEvent.click(await within(row).findByRole("button", { name: "Remove acme/ios" }));
  fireEvent.click(await screen.findByRole("button", { name: "Remove" }));
  await waitFor(() => expect(fake.find("DELETE", "/v1/projects/p2/repos/acme/ios")).toHaveLength(1));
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
