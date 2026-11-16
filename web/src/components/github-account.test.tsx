import { fireEvent, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import type { GithubApp, GithubUserLink } from "@/api/types";
import { choose, fakeApi, problem, renderApp, signedIn } from "@/test/fake-api";

const native = vi.hoisted(() => ({ enabled: false, onReconnect: () => () => {}, onLink: () => () => {}, notify: () => {}, setWaiting: () => {}, openAuth: vi.fn() }));
vi.mock("@/lib/desktop", () => ({ get desktop() { return native.enabled ? native : null; } }));

beforeEach(() => {
  native.enabled = false;
  sessionStorage.clear();
});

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

const noreply = "1+frank@users.noreply.github.com";
const link: GithubUserLink = {
  login: "frank",
  github_id: 1,
  email: noreply,
  noreply_email: noreply,
  name: "Frank",
  profile_name: "Frank",
  linked_at: "2026-01-03T00:00:00Z",
};

const account = {
  ...signedIn,
  "GET /v1/integrations/github/app": app,
};

test("links your account from Settings → Account, and GitHub comes back there", async () => {
  const assign = vi.fn();
  vi.stubGlobal("location", { ...window.location, assign, hostname: "anastro.example.com", port: "", origin: "https://anastro.example.com" });
  const fake = fakeApi({
    ...account,
    "GET /v1/integrations/github/user": () => problem(404, "no GitHub account linked"),
    "POST /v1/integrations/github/user/authorize": { url: "https://github.com/login/oauth/authorize?x", state: "us" },
  });
  renderApp("/settings");
  expect(await screen.findByText(/commit as anastro-acme\[bot\]/)).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Link GitHub account" }));
  await waitFor(() => expect(assign).toHaveBeenCalledWith("https://github.com/login/oauth/authorize?x"));
  expect(fake.find("POST", "/v1/integrations/github/user/authorize")[0]!.body).toEqual({ redirect_uri: "https://anastro.example.com/settings" });
  vi.unstubAllGlobals();
});

test("comes back to the desktop and phone apps through their deep link", async () => {
  native.enabled = true;
  const assign = vi.fn();
  vi.stubGlobal("location", { ...window.location, assign, hostname: "0123abcd.anastro.localhost", port: "61091" });
  const fake = fakeApi({
    ...account,
    "GET /v1/integrations/github/user": () => problem(404, "no GitHub account linked"),
    "POST /v1/integrations/github/user/authorize": { url: "https://github.com/login/oauth/authorize?x", state: "us" },
  });
  renderApp("/settings");
  fireEvent.click(await screen.findByRole("button", { name: "Link GitHub account" }));
  // The app starts it where only it receives the `anastro://` link back.
  await waitFor(() => expect(native.openAuth).toHaveBeenCalledWith("https://github.com/login/oauth/authorize?x"));
  expect(assign).not.toHaveBeenCalled();
  expect(fake.find("POST", "/v1/integrations/github/user/authorize")[0]!.body).toEqual({ redirect_uri: "anastro://github/callback", client: "desktop" });
  vi.unstubAllGlobals();
});

test("links through the GitHub App's loopback callback from a local proxy", async () => {
  const assign = vi.fn();
  vi.stubGlobal("location", { ...window.location, assign, hostname: "0123abcd.anastro.localhost", port: "61091" });
  const fake = fakeApi({
    ...account,
    "GET /v1/integrations/github/user": () => problem(404, "no GitHub account linked"),
    "POST /v1/integrations/github/user/authorize": { url: "https://github.com/login/oauth/authorize?x", state: "us" },
  });
  renderApp("/settings");
  fireEvent.click(await screen.findByRole("button", { name: "Link GitHub account" }));
  await waitFor(() => expect(assign).toHaveBeenCalled());
  expect(fake.find("POST", "/v1/integrations/github/user/authorize")[0]!.body).toEqual({ redirect_uri: "http://127.0.0.1:61091/callback" });
  vi.unstubAllGlobals();
});

test("finishes a link GitHub sends back to Settings → Account", async () => {
  sessionStorage.setItem("anastro.github.pending", JSON.stringify({ kind: "user", state: "us" }));
  const fake = fakeApi({
    ...account,
    "GET /v1/integrations/github/user": link,
    "GET /v1/integrations/github/user/emails": [{ email: noreply, noreply: true, primary: false }],
    "POST /v1/integrations/github/user": link,
  });
  const { router } = renderApp("/settings?code=u5er&state=us");
  expect(await screen.findByTestId("github-link-outcome")).toHaveTextContent("Linked GitHub account frank.");
  expect(fake.find("POST", "/v1/integrations/github/user")[0]!.body).toEqual({ code: "u5er", state: "us" });
  await waitFor(() => expect(router.state.location.search).toEqual({}));
});

test("claims a link the tunnel's redirect store kept, from the app's return", async () => {
  sessionStorage.setItem("anastro.github.pending", JSON.stringify({ kind: "user", state: "us", claim: "k" }));
  const fake = fakeApi({
    ...account,
    "GET /v1/integrations/github/user": link,
    "GET /v1/integrations/github/user/emails": [{ email: noreply, noreply: true, primary: false }],
    "POST /v1/redirects/claim": { code: "fr0m-store" },
    "POST /v1/integrations/github/user": link,
  });
  renderApp("/settings?redirect_state=us&redirect_verifier=7K2Q-M9XD");
  expect(await screen.findByTestId("github-link-outcome")).toHaveTextContent("Linked GitHub account frank.");
  // With the landing's code, which binds the claim to this device's browser.
  expect(fake.find("POST", "/v1/redirects/claim")[0]!.body).toEqual({ state: "us", claim: "k", verifier: "7K2Q-M9XD" });
  expect(fake.find("POST", "/v1/integrations/github/user")[0]!.body).toEqual({ code: "fr0m-store", state: "us" });
});

test("a link this browser didn't start isn't finished", async () => {
  const fake = fakeApi({ ...account, "GET /v1/integrations/github/user": () => problem(404, "no GitHub account linked") });
  renderApp("/settings?code=0ther&state=other");
  expect(await screen.findByTestId("github-link-outcome")).toHaveTextContent("didn't start that link");
  expect(fake.find("POST", "/v1/integrations/github/user")).toHaveLength(0);
});

test("picks the email your commits use", async () => {
  const fake = fakeApi({
    ...account,
    "GET /v1/integrations/github/user": link,
    "GET /v1/integrations/github/user/emails": [
      { email: noreply, noreply: true, primary: false },
      { email: "frank@example.com", noreply: false, primary: true },
    ],
    "PATCH /v1/integrations/github/user": { ...link, email: "frank@example.com" },
  });
  renderApp("/settings");
  expect(await screen.findByTestId("github-user")).toHaveTextContent("frank");
  await choose("Commit email", "frank@example.com (primary)");
  await waitFor(() => expect(fake.find("PATCH", "/v1/integrations/github/user")[0]?.body).toEqual({ commit_email: "frank@example.com" }));
});

test("chooses the name your commits use, and empty goes back to GitHub's", async () => {
  const fake = fakeApi({
    ...account,
    "GET /v1/integrations/github/user": link,
    "GET /v1/integrations/github/user/emails": [{ email: noreply, noreply: true, primary: false }],
    "PATCH /v1/integrations/github/user": (req: { body: { commit_name: string | null } }) => ({ ...link, name: req.body.commit_name ?? link.profile_name }),
  });
  renderApp("/settings");
  const input = await screen.findByRole("textbox", { name: "Commit name" });
  expect(input).toHaveValue("");
  expect(input).toHaveAttribute("placeholder", "Frank");
  fireEvent.change(input, { target: { value: "  Frank C.  " } });
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(fake.find("PATCH", "/v1/integrations/github/user")[0]?.body).toEqual({ commit_name: "Frank C." }));
  await waitFor(() => expect(input).toHaveValue("Frank C."));
  expect(screen.queryByRole("button", { name: "Save" })).not.toBeInTheDocument();
  fireEvent.change(input, { target: { value: "" } });
  fireEvent.submit(input.closest("form")!);
  await waitFor(() => expect(fake.find("PATCH", "/v1/integrations/github/user")[1]?.body).toEqual({ commit_name: null }));
});

test("says why when GitHub won't list your emails", async () => {
  fakeApi({
    ...account,
    "GET /v1/integrations/github/user": link,
    "GET /v1/integrations/github/user/emails": () => problem(409, 'the app needs the "Email addresses: read" account permission'),
  });
  renderApp("/settings");
  expect(await screen.findByText(/Email addresses: read/)).toBeInTheDocument();
});

test("nothing to link when the cluster has GitHub off", async () => {
  fakeApi({ ...account, "GET /v1/integrations/github/app": () => problem(503, "GitHub is off") });
  renderApp("/settings");
  expect(await screen.findByRole("heading", { name: "Account" })).toBeInTheDocument();
  await waitFor(() => expect(screen.queryByRole("region", { name: "GitHub account" })).toBeNull());
});
