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

function stepUp() {
  return new Response(
    JSON.stringify({
      type: "urn:anastro:problem:step-up-required",
      title: "Forbidden",
      status: 403,
      detail: "this needs a passkey or OIDC sign-in in the last 5 min",
    }),
    { status: 403, headers: { "content-type": "application/problem+json" } },
  );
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

test("linking asks to confirm it's you inside the dialog", async () => {
  inAcme();
  fakeApi({
    ...signedIn,
    "GET /v1/auth/methods": { passkeys: true, oidc: [] },
    "GET /v1/inference/accounts": [],
    "GET /v1/inference/usage": [],
    "POST /v1/inference/accounts": stepUp,
  });
  renderApp("/settings/inference");
  fireEvent.click(await screen.findByRole("button", { name: /Add account/ }));
  fireEvent.click(await screen.findByRole("button", { name: /Anthropic API key/ }));
  fireEvent.change(screen.getByLabelText("API key"), { target: { value: "sk-ant" } });
  fireEvent.click(screen.getByRole("button", { name: "Link account" }));
  const confirm = await screen.findByTestId("step-up");
  expect(confirm).toHaveTextContent("Confirm it's you");
  expect(within(confirm).getByRole("button", { name: /Use a passkey/ })).toBeInTheDocument();
  // Only the dialog's own prompt, not the page-wide one behind it.
  expect(screen.getAllByRole("dialog")).toHaveLength(1);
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
  expect(screen.getByText("claude setup-token")).toBeInTheDocument();
  expect(screen.queryByLabelText("Base URL")).toBeNull();
  expect(screen.getByLabelText("Subscription token")).toHaveAttribute("type", "password");
  fireEvent.change(screen.getByLabelText("Label"), { target: { value: "My Claude" } });
  fireEvent.change(screen.getByLabelText("Subscription token"), { target: { value: "sk-ant-oat01-test-subscription" } });
  fireEvent.click(screen.getByRole("button", { name: "Link account" }));
  expect(await screen.findByText(/My Claude is linked/)).toBeInTheDocument();
  expect(api.find("POST", "/v1/inference/accounts")[0].body).toEqual({ kind: "claude-code", org: "o2", label: "My Claude", claude_token: "sk-ant-oat01-test-subscription" });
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
    "GET /v1/auth/methods": { passkeys: true, oidc: [] },
    "GET /v1/auth/passkeys": [],
    "GET /v1/auth/identities": [],
    "GET /v1/inference/accounts": [],
    "GET /v1/inference/usage": [],
  });
  const { router } = renderApp("/settings");
  await choose("Settings section", "Inference");
  await waitFor(() => expect(router.state.location.pathname).toBe("/settings/inference"));
  fireEvent.click(await screen.findByRole("button", { name: /Add account/ }));
  fireEvent.click(await screen.findByRole("button", { name: /Claude Code subscription/ }));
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
  expect(within(pro).queryByRole("button")).toBeNull();
  expect(screen.queryByRole("button", { name: /Add account/ })).toBeNull();
  expect(screen.getByText(/Owners and admins of acme link/)).toBeInTheDocument();
});

test("a project owner lets agents in its machines use the accounts", async () => {
  inAcme();
  const api = fakeApi({
    ...signedIn,
    "GET /v1/inference/accounts": [account()],
    "GET /v1/inference/usage": [],
    "GET /v1/projects/:project/inference": { machine_tokens: false, cluster_allows: true, can_edit: true },
    "PATCH /v1/projects/:project/inference": { machine_tokens: true, cluster_allows: true, can_edit: true },
  });
  renderApp("/settings/inference");
  const row = await screen.findByTestId("machine-tokens-ios-app");
  const toggle = within(row).getByRole("switch", { name: "Machine tokens for ios-app" });
  await waitFor(() => expect(toggle).not.toHaveAttribute("data-disabled"));
  expect(toggle).not.toBeChecked();
  fireEvent.click(toggle);
  await waitFor(() => expect(toggle).toBeChecked());
  const patch = api.calls.find((c) => c.method === "PATCH");
  expect(patch?.path).toBe("/v1/projects/p2/inference");
  expect(patch?.body).toEqual({ machine_tokens: true });
  expect(screen.queryByTestId("machine-tokens-api-server")).toBeNull();
});

test("machine tokens say when the cluster or the project's owners decide", async () => {
  inAcme();
  fakeApi({
    ...signedIn,
    "GET /v1/inference/accounts": [account()],
    "GET /v1/inference/usage": [],
    "GET /v1/projects/:project/inference": { machine_tokens: true, cluster_allows: false, can_edit: false },
  });
  renderApp("/settings/inference");
  const row = await screen.findByTestId("machine-tokens-ios-app");
  await waitFor(() => expect(row).toHaveTextContent("allow_machine_tokens"));
  const toggle = within(row).getByRole("switch", { name: "Machine tokens for ios-app" });
  expect(toggle).toBeChecked();
  expect(toggle).toHaveAttribute("data-disabled");
});
