import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";
import type { InferenceAccount, InferenceLogin } from "@/api/types";
import { useUi } from "@/lib/store";
import { choose, fakeApi, problem, renderApp, signedIn } from "@/test/fake-api";

afterEach(() => vi.useRealTimers());

const now = new Date();

function account(over: Partial<InferenceAccount> = {}): InferenceAccount {
  return {
    id: "a1",
    org: "o2",
    kind: "codex-oauth",
    label: "Frank's Pro",
    status: "active",
    limits: {},
    credential_version: 1,
    default: true,
    linked_at: "2026-01-01T00:00:00Z",
    linked_by: "u1",
    plan: "pro",
    email: "frank@example.com",
    ...over,
  };
}

function login(over: Partial<InferenceLogin> = {}): InferenceLogin {
  return {
    id: "l1",
    org: "o2",
    kind: "codex-oauth",
    label: "Team plan",
    status: "pending",
    verification_uri: "https://auth.openai.com/codex/device",
    user_code: "ABCD-1234",
    expires_at: new Date(Date.now() + 15 * 60_000).toISOString(),
    ...over,
  };
}

function inAcme() {
  useUi.setState({ org: "o2" });
}

test("without inference on the cluster, it says what to set, not an error", async () => {
  inAcme();
  fakeApi({
    ...signedIn,
    "GET /v1/inference/accounts": () =>
      problem(503, "inference isn't enabled on this cluster ([inference] enabled, and the inference/kek and tokens/signing_key secrets)"),
  });
  renderApp("/settings/inference");
  const box = await screen.findByTestId("inference-disabled");
  expect(box).toHaveTextContent("inference isn't enabled on this cluster");
  expect(box).toHaveTextContent("[inference] enabled = true");
  expect(box).toHaveTextContent("anastroctl cluster bundle init");
  expect(screen.queryByRole("alert")).toBeNull();
  expect(screen.queryByRole("button", { name: /Add account/ })).toBeNull();
});

test("lists the org's accounts with status, plan, usage windows and usage", async () => {
  inAcme();
  const observed = now.toISOString();
  const api = fakeApi({
    ...signedIn,
    "GET /v1/inference/accounts": [
      account({
        limits: {
          "x-codex-primary-used-percent": "42",
          "x-codex-primary-window-minutes": "300",
          "x-codex-primary-reset-after-seconds": "3600",
          "x-codex-secondary-used-percent": "90",
          "x-codex-secondary-window-minutes": "10080",
          observed_at: observed,
        },
      }),
      account({
        id: "a2",
        kind: "openai-api-key",
        label: "OpenAI",
        default: false,
        status: "needs_reauth",
        status_detail: "the key was refused (401)",
        plan: null,
        email: null,
        base_url: "https://llm.internal.example/v1",
        daily_token_budget: 1000,
      }),
      account({ id: "a3", label: "Gone", default: false, status: "revoked" }),
    ],
    "GET /v1/inference/usage": [
      { day: now.toISOString().slice(0, 10), account: "a2", model: "gpt-5-mini", requests: 3, input_tokens: 400, output_tokens: 100, cached_tokens: 0 },
      { day: "2026-01-02", account: "a1", model: "gpt-5", requests: 10, input_tokens: 12_000, output_tokens: 3_000, cached_tokens: 2_000 },
    ],
  });
  renderApp("/settings/inference");
  const pro = await screen.findByTestId("account-Frank's Pro");
  expect(pro).toHaveTextContent("Default");
  expect(pro).toHaveTextContent("Active");
  expect(pro).toHaveTextContent("ChatGPT (Codex) · pro plan · frank@example.com");
  expect(pro).toHaveTextContent("linked");
  expect(await within(pro).findByText(/by frank/)).toBeInTheDocument();
  expect(within(pro).getByRole("meter", { name: "5-hour" })).toHaveAttribute("aria-valuenow", "42");
  expect(within(pro).getByRole("meter", { name: "Weekly" })).toHaveAttribute("aria-valuenow", "90");
  expect(await within(pro).findByText(/Last 30 days: 10 requests · 12k in · 3k out/)).toBeInTheDocument();

  const key = screen.getByTestId("account-OpenAI");
  expect(key).toHaveTextContent("Needs re-authentication");
  expect(key).toHaveTextContent("the key was refused (401)");
  expect(key).toHaveTextContent("https://llm.internal.example/v1");
  expect(within(key).getByRole("meter", { name: "Today's budget" })).toHaveAttribute("aria-valuenow", "50");
  expect(within(key).getByRole("button", { name: "Set default" })).toBeInTheDocument();
  expect(within(pro).queryByRole("button", { name: "Set default" })).toBeNull();
  expect(screen.queryByTestId("account-Gone")).toBeNull();

  expect(screen.getByTestId("usage-gpt-5")).toHaveTextContent("Frank's Pro");
  expect(api.calls.find((c) => c.path === "/v1/inference/accounts")?.query.get("org")).toBe("o2");

  await choose("Whose usage", "Everyone");
  await waitFor(() => expect(api.calls.some((c) => c.path === "/v1/inference/usage" && c.query.get("all") === "true")).toBe(true));
});

test("tests, makes default and removes an account", async () => {
  inAcme();
  const api = fakeApi({
    ...signedIn,
    "GET /v1/inference/accounts": [account(), account({ id: "a2", kind: "anthropic-api-key", label: "Claude", default: false })],
    "GET /v1/inference/usage": [],
    "POST /v1/inference/accounts/:id/test": { ok: true, model: "claude-haiku-4-5", latency_ms: 420, account: account({ id: "a2" }) },
    "POST /v1/inference/accounts/:id/default": account({ id: "a2", default: true }),
    "DELETE /v1/inference/accounts/:id": undefined,
  });
  renderApp("/settings/inference");
  const claude = await screen.findByTestId("account-Claude");
  fireEvent.click(within(claude).getByRole("button", { name: /Test/ }));
  expect(await within(claude).findByText("Test passed: claude-haiku-4-5 answered in 420 ms.")).toBeInTheDocument();
  expect(api.find("POST", "/v1/inference/accounts/a2/test")[0].body).toEqual({});

  fireEvent.click(within(claude).getByRole("button", { name: "Set default" }));
  await waitFor(() => expect(api.find("POST", "/v1/inference/accounts/a2/default")).toHaveLength(1));

  fireEvent.click(within(claude).getByRole("button", { name: "Remove Claude" }));
  expect(await screen.findByRole("dialog")).toHaveTextContent("Its key is deleted");
  fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Remove" }));
  await waitFor(() => expect(api.find("DELETE", "/v1/inference/accounts/a2")).toHaveLength(1));
});

test("links a ChatGPT plan with a device code, polling until it's entered", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  inAcme();
  let entered = false;
  let accounts: InferenceAccount[] = [];
  const api = fakeApi({
    ...signedIn,
    "GET /v1/inference/accounts": () => accounts,
    "GET /v1/inference/usage": [],
    "POST /v1/inference/accounts": () =>
      new Response(JSON.stringify({ state: "pending", login: login() }), {
        status: 202,
        headers: { "content-type": "application/json" },
      }),
    "GET /v1/inference/logins/:id": () => (entered ? login({ status: "linked", account: "a9" }) : login()),
  });
  renderApp("/settings/inference");
  expect(await screen.findByText(/No accounts yet/)).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: /Add account/ }));
  fireEvent.click(await screen.findByRole("button", { name: /ChatGPT \(Codex\)/ }));
  fireEvent.change(screen.getByRole("textbox", { name: "Label" }), { target: { value: "Team plan" } });
  fireEvent.click(screen.getByRole("button", { name: "Get a code" }));

  expect(await screen.findByTestId("device-code")).toHaveTextContent("ABCD-1234");
  expect(screen.getByRole("link", { name: /auth\.openai\.com\/codex\/device/ })).toHaveAttribute(
    "href",
    "https://auth.openai.com/codex/device",
  );
  expect(api.find("POST", "/v1/inference/accounts")[0].body).toEqual({ kind: "codex-oauth", org: "o2", label: "Team plan" });

  await act(() => vi.advanceTimersByTimeAsync(2_100));
  expect(api.find("GET", "/v1/inference/logins/l1").length).toBeGreaterThan(0);
  expect(screen.getByTestId("device-code")).toBeInTheDocument();

  entered = true;
  accounts = [account({ id: "a9", label: "Team plan" })];
  await act(() => vi.advanceTimersByTimeAsync(2_100));
  expect(await screen.findByText(/Team plan is linked/)).toBeInTheDocument();
  expect(await screen.findByTestId("account-Team plan")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Done" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
});

test("an expired code explains ChatGPT's device-code setting, and gets a new one", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  inAcme();
  const api = fakeApi({
    ...signedIn,
    "GET /v1/inference/accounts": [account({ status: "needs_reauth" })],
    "GET /v1/inference/usage": [],
    "POST /v1/inference/accounts/:id/reauth": () =>
      new Response(JSON.stringify({ state: "pending", login: login({ label: "Frank's Pro", account: "a1" }) }), {
        status: 202,
        headers: { "content-type": "application/json" },
      }),
    "GET /v1/inference/logins/:id": login({ status: "expired" }),
  });
  renderApp("/settings/inference");
  const pro = await screen.findByTestId("account-Frank's Pro");
  expect(pro).toHaveTextContent("threads using it pause until it's re-authenticated");
  fireEvent.click(within(pro).getByRole("button", { name: "Re-authenticate" }));
  expect(await screen.findByRole("dialog")).toHaveTextContent("Re-authenticate Frank's Pro");
  fireEvent.click(screen.getByRole("button", { name: "Get a code" }));
  expect(await screen.findByTestId("device-code")).toBeInTheDocument();
  expect(api.find("POST", "/v1/inference/accounts/a1/reauth")[0].body).toEqual({});

  await act(() => vi.advanceTimersByTimeAsync(2_100));
  expect(await screen.findByText("The code expired before it was entered")).toBeInTheDocument();
  expect(screen.getByRole("dialog")).toHaveTextContent("ChatGPT → Settings → Security");
  fireEvent.click(screen.getByRole("button", { name: /Get a new code/ }));
  await waitFor(() => expect(api.find("POST", "/v1/inference/accounts/a1/reauth")).toHaveLength(2));
});

test("links an OpenAI-compatible API key at its base URL", async () => {
  inAcme();
  const linked = account({ id: "a5", kind: "openai-api-key", label: "Local vLLM", default: false, base_url: "https://vllm.example/v1" });
  const api = fakeApi({
    ...signedIn,
    "GET /v1/inference/accounts": [],
    "GET /v1/inference/usage": [],
    "POST /v1/inference/accounts": () =>
      new Response(JSON.stringify({ state: "linked", account: linked }), { status: 201, headers: { "content-type": "application/json" } }),
  });
  renderApp("/settings/inference");
  fireEvent.click(await screen.findByRole("button", { name: /Add account/ }));
  fireEvent.click(await screen.findByRole("button", { name: /OpenAI API key/ }));
  const link = screen.getByRole("button", { name: "Link account" });
  expect(link).toBeDisabled();
  fireEvent.change(screen.getByRole("textbox", { name: "Label" }), { target: { value: "Local vLLM" } });
  fireEvent.change(screen.getByLabelText("API key"), { target: { value: "sk-test" } });
  fireEvent.change(screen.getByRole("textbox", { name: "Base URL" }), { target: { value: "https://vllm.example/v1" } });
  fireEvent.click(link);
  expect(await screen.findByText(/Local vLLM is linked/)).toBeInTheDocument();
  expect(api.find("POST", "/v1/inference/accounts")[0].body).toEqual({
    kind: "openai-api-key",
    org: "o2",
    label: "Local vLLM",
    api_key: "sk-test",
    base_url: "https://vllm.example/v1",
  });
});

test("links a Claude subscription using a masked setup token", async () => {
  inAcme();
  const api = fakeApi({
    ...signedIn,
    "GET /v1/inference/accounts": [],
    "GET /v1/inference/usage": [],
    "POST /v1/inference/accounts": { state: "linked", account: account({ kind: "claude-code", label: "My Claude" }) },
  });
  renderApp("/settings/inference");
  fireEvent.click(await screen.findByRole("button", { name: /Add account/ }));
  fireEvent.click(await screen.findByRole("button", { name: /Claude Code subscription/ }));
  expect(screen.queryByLabelText("Subscription token")).toBeNull();
  await choose("How to sign in", "Setup token");
  expect(screen.getByText("claude setup-token")).toBeInTheDocument();
  expect(screen.queryByLabelText("Base URL")).toBeNull();
  expect(screen.getByLabelText("Subscription token")).toHaveAttribute("type", "password");
  fireEvent.change(screen.getByLabelText("Label"), { target: { value: "My Claude" } });
  fireEvent.change(screen.getByLabelText("Subscription token"), { target: { value: "sk-ant-oat01-test-subscription" } });
  fireEvent.click(screen.getByRole("button", { name: "Link account" }));
  expect(await screen.findByText(/My Claude is linked/)).toBeInTheDocument();
  expect(api.find("POST", "/v1/inference/accounts")[0].body).toEqual({ kind: "claude-code", org: "o2", label: "My Claude", claude_token: "sk-ant-oat01-test-subscription" });
});

test("links an Antigravity plan by its Google sign-in and the code pasted back", async () => {
  inAcme();
  vi.useFakeTimers({ shouldAdvanceTime: true });
  const google = "https://accounts.google.com/o/oauth2/auth?client_id=x&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&state=s";
  const pending = login({ kind: "antigravity", label: "My Antigravity", verification_uri: google, user_code: "" });
  let status: InferenceLogin["status"] = "pending";
  const api = fakeApi({
    ...signedIn,
    "GET /v1/inference/accounts": [],
    "GET /v1/inference/usage": [],
    "POST /v1/inference/accounts": () =>
      new Response(JSON.stringify({ state: "pending", login: pending }), { status: 202, headers: { "content-type": "application/json" } }),
    "POST /v1/inference/logins/:id/code": () => {
      status = "linked";
      return new Response(JSON.stringify(pending), { status: 202, headers: { "content-type": "application/json" } });
    },
    "GET /v1/inference/logins/:id": () => ({ ...pending, status, account: "a9" }),
  });
  renderApp("/settings/inference");
  fireEvent.click(await screen.findByRole("button", { name: /Add account/ }));
  fireEvent.click(await screen.findByRole("button", { name: /^Antigravity/ }));
  expect(screen.queryByLabelText("API key")).toBeNull();
  expect(screen.getByText("Use your own plan, for your own threads")).toBeInTheDocument();
  fireEvent.change(screen.getByLabelText("Label"), { target: { value: "My Antigravity" } });
  fireEvent.click(screen.getByRole("button", { name: "Get a link" }));
  const link = await screen.findByRole("link", { name: new RegExp("accounts.google.com") });
  expect(link).toHaveAttribute("href", google);
  expect(api.find("POST", "/v1/inference/accounts")[0].body).toEqual({ kind: "antigravity", org: "o2", label: "My Antigravity" });
  const code = screen.getByLabelText("Code from Antigravity");
  expect(code).toHaveAttribute("type", "password");
  expect(screen.getByRole("button", { name: "Sign in" })).toBeDisabled();
  fireEvent.change(code, { target: { value: " 4/0Abc-def " } });
  fireEvent.click(screen.getByRole("button", { name: "Sign in" }));
  await waitFor(() => expect(api.find("POST", "/v1/inference/logins/l1/code")[0]?.body).toEqual({ code: "4/0Abc-def" }));
  await act(() => vi.advanceTimersByTimeAsync(2_100));
  expect(await screen.findByText(/My Antigravity is linked/)).toBeInTheDocument();
});

test("a phone can reach Claude subscription setup from the settings menu", async () => {
  vi.stubGlobal("matchMedia", vi.fn((query: string) => ({
    matches: query === "(max-width: 767px)" || query === "(max-width: 980px)",
    media: query,
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  })));
  inAcme();
  fakeApi({
    ...signedIn,
    "GET /v1/inference/accounts": [],
    "GET /v1/inference/usage": [],
  });
  const { router } = renderApp("/settings");
  await choose("Settings section", "Inference");
  await waitFor(() => expect(router.state.location.pathname).toBe("/settings/inference"));
  fireEvent.click(await screen.findByRole("button", { name: /Add account/ }));
  fireEvent.click(await screen.findByRole("button", { name: /Claude Code subscription/ }));
  expect(screen.getByRole("button", { name: "Get a link" })).toBeEnabled();
  await choose("How to sign in", "Setup token");
  expect(screen.getByText("claude setup-token")).toBeInTheDocument();
  expect(screen.getByLabelText("Subscription token")).toHaveAttribute("type", "password");
  expect(screen.getByRole("button", { name: "Link account" })).toBeDisabled();
});

test("replaces a Claude subscription token on the existing account", async () => {
  inAcme();
  const claude = account({ kind: "claude-code", label: "My Claude", status: "needs_reauth" });
  const api = fakeApi({
    ...signedIn,
    "GET /v1/inference/accounts": [claude],
    "GET /v1/inference/usage": [],
    "POST /v1/inference/accounts/:id/reauth": { state: "linked", account: { ...claude, status: "active", credential_version: 2 } },
  });
  renderApp("/settings/inference");
  const row = await screen.findByTestId("account-My Claude");
  fireEvent.click(within(row).getByRole("button", { name: "Re-authenticate" }));
  expect(await screen.findByRole("dialog")).toHaveTextContent("Re-authenticate My Claude");
  expect(screen.queryByLabelText("API key")).toBeNull();
  expect(screen.queryByLabelText("Base URL")).toBeNull();
  await choose("How to sign in", "Setup token");
  const replace = screen.getByRole("button", { name: "Replace token" });
  expect(replace).toBeDisabled();
  fireEvent.change(screen.getByLabelText("Subscription token"), { target: { value: "  sk-ant-oat01-replacement  " } });
  fireEvent.click(replace);
  expect(await screen.findByText("My Claude is re-authenticated.")).toBeInTheDocument();
  expect(api.find("POST", "/v1/inference/accounts/a1/reauth")[0].body).toEqual({ claude_token: "sk-ant-oat01-replacement" });
  expect(api.find("POST", "/v1/inference/accounts")).toHaveLength(0);
});

test("members see the accounts but can't change them", async () => {
  useUi.setState({ org: "o2" });
  fakeApi({
    ...signedIn,
    "GET /v1/orgs": [{ id: "o2", name: "acme", personal: false, role: "member", created_at: "2026-01-01T00:00:00Z" }],
    "GET /v1/inference/accounts": [account()],
    "GET /v1/inference/usage": [],
  });
  renderApp("/settings/inference");
  const pro = await screen.findByTestId("account-Frank's Pro");
  expect(within(pro).getAllByRole("button").map((b) => b.textContent)).toEqual([" Refresh usage"]);
  expect(screen.queryByRole("button", { name: /Add account/ })).toBeNull();
  expect(screen.getByText(/Owners and admins of acme link/)).toBeInTheDocument();
});

test("each project's machine tokens are in its settings", async () => {
  inAcme();
  fakeApi({ ...signedIn, "GET /v1/inference/accounts": [account()], "GET /v1/inference/usage": [] });
  renderApp("/settings/inference");
  expect(await screen.findByRole("link", { name: "ios-app settings" })).toHaveAttribute("href", "/projects/p2/settings");
  expect(screen.queryByRole("link", { name: "api-server settings" })).toBeNull();
});

test("shows the plan's usage the control plane read, and refreshes it", async () => {
  inAcme();
  const later = new Date(Date.now() + 3 * 3_600_000).toISOString();
  let used = 42;
  const api = fakeApi({
    ...signedIn,
    "GET /v1/inference/accounts": () => [
      account({
        limits: { "x-codex-primary-used-percent": "5", "x-codex-primary-window-minutes": "300", observed_at: now.toISOString() },
        usage: {
          windows: [
            { id: "primary", kind: "session", label: "5-hour", used_percent: used, resets_at: later, window_minutes: 300 },
            { id: "secondary", kind: "weekly", label: "Weekly", used_percent: 0 },
          ],
          checked_at: new Date(Date.now() - 5 * 60_000).toISOString(),
          probe: "failed",
          detail: "the usage endpoint answered 500",
        },
      }),
    ],
    "GET /v1/inference/usage": [],
    "POST /v1/inference/accounts/:id/usage": () => {
      used = 60;
      return account();
    },
  });
  renderApp("/settings/inference");
  const pro = await screen.findByTestId("account-Frank's Pro");
  expect(within(pro).getByRole("meter", { name: "5-hour" })).toHaveAttribute("aria-valuenow", "42");
  expect(within(pro).getByRole("meter", { name: "Weekly" })).toHaveAttribute("aria-valuenow", "0");
  expect(pro).toHaveTextContent(/42% used · resets/);
  expect(pro).toHaveTextContent("Usage checked 5m ago");
  expect(pro).toHaveTextContent("Couldn't check it: the usage endpoint answered 500.");

  fireEvent.click(within(pro).getByRole("button", { name: "Refresh usage" }));
  await waitFor(() => expect(api.find("POST", "/v1/inference/accounts/a1/usage")).toHaveLength(1));
  await waitFor(() => expect(within(pro).getByRole("meter", { name: "5-hour" })).toHaveAttribute("aria-valuenow", "60"));
});

test("a setup-token Claude account says it can't read usage, and offers signing in", async () => {
  inAcme();
  const claude = account({
    kind: "claude-code",
    label: "My Claude",
    usage: {
      windows: [],
      probe: "unsupported",
      detail: "a claude setup-token token can't read the plan's usage or redeem resets; sign in to Claude on this account for both",
    },
  });
  fakeApi({ ...signedIn, "GET /v1/inference/accounts": [claude], "GET /v1/inference/usage": [] });
  renderApp("/settings/inference");
  const row = await screen.findByTestId("account-My Claude");
  expect(row).toHaveTextContent("A claude setup-token token can't read the plan's usage or redeem resets; sign in to Claude on this account for both.");
  expect(within(row).queryByRole("button", { name: "Refresh usage" })).toBeNull();
  fireEvent.click(within(row).getByRole("button", { name: "Sign in with Claude" }));
  expect(await screen.findByRole("dialog")).toHaveTextContent("Re-authenticate My Claude");
  expect(screen.getByRole("combobox", { name: "How to sign in" })).toHaveTextContent("Sign in with Claude");
});

const credits = {
  available: 3,
  next: "five_hour",
  next_expires_at: "2027-01-15T00:00:00Z",
  options: [
    { id: "five_hour", label: "5-hour reset", description: "Refills the 5-hour window.", available: 2, expires_at: "2027-01-15T00:00:00Z" },
    { id: "weekly", label: "Weekly reset", description: "Refills the weekly window.", available: 1 },
  ],
};

test("an admin chooses which reset to use, and hears what it did", async () => {
  inAcme();
  const limited = account({ status: "limited", limited_until: new Date(Date.now() + 3_600_000).toISOString(), usage: { windows: [], probe: "ok", reset_credits: credits } });
  const api = fakeApi({
    ...signedIn,
    "GET /v1/inference/accounts": [limited],
    "GET /v1/inference/usage": [],
    "POST /v1/inference/accounts/:id/reset": { outcome: "nothing_to_reset", account: limited },
  });
  renderApp("/settings/inference");
  const resets = await screen.findByTestId("resets-Frank's Pro");
  expect(resets).toHaveTextContent("3 resets available · next expires");
  fireEvent.click(within(resets).getByRole("button", { name: "Use a reset" }));
  const dialog = await screen.findByRole("dialog");
  expect(dialog).toHaveTextContent("Refills the 5-hour window.");
  expect(dialog).toHaveTextContent("2 left · expires");
  fireEvent.click(within(dialog).getByRole("button", { name: /Weekly reset/ }));
  await waitFor(() => expect(api.find("POST", "/v1/inference/accounts/a1/reset")).toHaveLength(1));
  expect(api.find("POST", "/v1/inference/accounts/a1/reset")[0].body).toEqual({ credit: "weekly" });
  expect(await screen.findByText("Nothing was used up, so the credit was kept.")).toBeInTheDocument();
  await waitFor(() => expect(api.find("GET", "/v1/inference/accounts").length).toBeGreaterThan(1));
});

test("a single reset is used after confirming, and a refusal is reported", async () => {
  inAcme();
  const one = account({ usage: { windows: [], probe: "ok", reset_credits: { available: 1, next: "c1", options: [] } } });
  let refused = false;
  const api = fakeApi({
    ...signedIn,
    "GET /v1/inference/accounts": [one],
    "GET /v1/inference/usage": [],
    "POST /v1/inference/accounts/:id/reset": () =>
      refused ? problem(409, "the account is cooling down after a reset") : { outcome: "reset", account: one },
  });
  renderApp("/settings/inference");
  const resets = await screen.findByTestId("resets-Frank's Pro");
  expect(resets).toHaveTextContent("1 reset available");
  fireEvent.click(within(resets).getByRole("button", { name: "Use a reset" }));
  fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Use a reset" }));
  expect(await screen.findByText("Limits refilled. Threads it paused resume.")).toBeInTheDocument();
  expect(api.find("POST", "/v1/inference/accounts/a1/reset")[0].body).toEqual({});

  refused = true;
  fireEvent.click(within(resets).getByRole("button", { name: "Use a reset" }));
  fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Use a reset" }));
  expect(await screen.findByText("Using a reset on Frank's Pro: the account is cooling down after a reset")).toBeInTheDocument();
});

test("members see reset credits but can't use them", async () => {
  useUi.setState({ org: "o2" });
  fakeApi({
    ...signedIn,
    "GET /v1/orgs": [{ id: "o2", name: "acme", personal: false, role: "member", created_at: "2026-01-01T00:00:00Z" }],
    "GET /v1/inference/accounts": [account({ usage: { windows: [], probe: "ok", reset_credits: credits } })],
    "GET /v1/inference/usage": [],
  });
  renderApp("/settings/inference");
  expect(await screen.findByTestId("resets-Frank's Pro")).toHaveTextContent("3 resets available");
  expect(screen.queryByRole("button", { name: "Use a reset" })).toBeNull();
});

test("links a Claude plan by signing in with Claude and pasting back its code", async () => {
  inAcme();
  vi.useFakeTimers({ shouldAdvanceTime: true });
  const claude = "https://claude.ai/oauth/authorize?code=true&client_id=x&state=s";
  const pending = login({ kind: "claude-code", label: "My Claude", verification_uri: claude, user_code: "" });
  let status: InferenceLogin["status"] = "pending";
  const api = fakeApi({
    ...signedIn,
    "GET /v1/inference/accounts": [],
    "GET /v1/inference/usage": [],
    "POST /v1/inference/accounts": () =>
      new Response(JSON.stringify({ state: "pending", login: pending }), { status: 202, headers: { "content-type": "application/json" } }),
    "POST /v1/inference/logins/:id/code": () => {
      status = "linked";
      return new Response(JSON.stringify(pending), { status: 202, headers: { "content-type": "application/json" } });
    },
    "GET /v1/inference/logins/:id": () => ({ ...pending, status, account: "a9" }),
  });
  renderApp("/settings/inference");
  fireEvent.click(await screen.findByRole("button", { name: /Add account/ }));
  fireEvent.click(await screen.findByRole("button", { name: /Claude Code subscription/ }));
  expect(screen.getByRole("dialog")).toHaveTextContent("Recommended: it shows the plan's usage");
  expect(screen.queryByLabelText("Subscription token")).toBeNull();
  fireEvent.change(screen.getByLabelText("Label"), { target: { value: "My Claude" } });
  fireEvent.click(screen.getByRole("button", { name: "Get a link" }));
  expect(await screen.findByRole("link", { name: /claude\.ai\/oauth/ })).toHaveAttribute("href", claude);
  expect(api.find("POST", "/v1/inference/accounts")[0].body).toEqual({ kind: "claude-code", org: "o2", label: "My Claude" });
  expect(screen.getByRole("dialog")).toHaveTextContent("sign in with the Claude account to use");
  fireEvent.change(screen.getByLabelText("Code from Claude"), { target: { value: " abc123#state456 " } });
  fireEvent.click(screen.getByRole("button", { name: "Sign in" }));
  await waitFor(() => expect(api.find("POST", "/v1/inference/logins/l1/code")[0]?.body).toEqual({ code: "abc123#state456" }));
  await act(() => vi.advanceTimersByTimeAsync(2_100));
  expect(await screen.findByText(/My Claude is linked/)).toBeInTheDocument();
});

test("re-authenticating a Claude account starts a new sign-in", async () => {
  inAcme();
  const claude = account({ kind: "claude-code", label: "My Claude" });
  const api = fakeApi({
    ...signedIn,
    "GET /v1/inference/accounts": [claude],
    "GET /v1/inference/usage": [],
    "POST /v1/inference/accounts/:id/reauth": () =>
      new Response(
        JSON.stringify({ state: "pending", login: login({ kind: "claude-code", label: "My Claude", account: "a1", user_code: "", verification_uri: "https://claude.ai/oauth/authorize" }) }),
        { status: 202, headers: { "content-type": "application/json" } },
      ),
  });
  renderApp("/settings/inference");
  fireEvent.click(within(await screen.findByTestId("account-My Claude")).getByRole("button", { name: "Re-authenticate" }));
  expect(await screen.findByRole("dialog")).toHaveTextContent("You'll get a new Claude sign-in link");
  fireEvent.click(screen.getByRole("button", { name: "Get a link" }));
  expect(await screen.findByLabelText("Code from Claude")).toBeInTheDocument();
  expect(api.find("POST", "/v1/inference/accounts/a1/reauth")[0].body).toEqual({});
});
