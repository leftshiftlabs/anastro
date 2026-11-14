import type { QueryClient } from "@tanstack/react-query";
import { act, fireEvent, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";
import { invalidateSensitiveStateLeases } from "@/lib/account-generation";
import { ACCOUNT_CHANGE_SIGNAL_KEY, accountStorageKey, activateAccountStorage } from "@/lib/account-storage";
import { useDrafts } from "@/lib/drafts";
import { useUi } from "@/lib/store";
import { type Call, fakeApi, me, problem, renderApp, signedIn } from "@/test/fake-api";
import { browserName } from "./sign-in";

afterEach(() => vi.useRealTimers());

const preservedQuery = ["preserved-after-web-login-unmount"] as const;

function expectSignedInEffectsBlocked(queryClient: QueryClient) {
  useUi.getState().setDraft("new-account-thread", "keep this draft");
  queryClient.setQueryData(preservedQuery, "keep this query");
  const accountSignal = localStorage.getItem(ACCOUNT_CHANGE_SIGNAL_KEY);
  return () => {
    expect(useUi.getState().drafts).toEqual({ "new-account-thread": "keep this draft" });
    expect(queryClient.getQueryData(preservedQuery)).toBe("keep this query");
    expect(localStorage.getItem(ACCOUNT_CHANGE_SIGNAL_KEY)).toBe(accountSignal);
  };
}

function deferred<T>() {
  let resolve!: (value: T | PromiseLike<T>) => void;
  const promise = new Promise<T>((r) => {
    resolve = r;
  });
  return { promise, resolve };
}

function delayedJsonResponse(body: unknown) {
  const gate = deferred<void>();
  const response = new Response(null, { headers: { "content-type": "application/json" } });
  const text = vi.fn(async () => {
    await gate.promise;
    return JSON.stringify(body);
  });
  Object.defineProperty(response, "text", { value: text });
  return { response, text, release: () => gate.resolve(undefined) };
}

function delayNextWebLoginCompletion() {
  const gate = deferred<void>();
  const fetch = vi.mocked(globalThis.fetch);
  const original = fetch.getMockImplementation()!;
  let request: Request | undefined;
  fetch.mockImplementation((input, init) => {
    const response = original(input, init);
    const candidate = input as Request;
    if (!request && new URL(candidate.url).pathname === "/v1/auth/web-logins/complete") {
      request = candidate;
      return gate.promise.then(() => response);
    }
    return response;
  });
  return {
    request: () => request,
    release: () => gate.resolve(undefined),
  };
}

test("signs in with a code a device approves", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  let approved = false;
  const api = fakeApi({
    ...signedIn,
    "GET /v1/auth/whoami": () => (approved ? me : { kind: "anonymous" }),
    "POST /v1/auth/web-logins": { secret: "anastro_wl_s", code: "KQ7-4MZ", expires_at: "2030-01-01T00:00:00Z" },
    "POST /v1/auth/web-logins/complete": () => ({ status: approved ? "signed_in" : "pending" }),
  });
  const { router, unmount } = renderApp("/");
  expect(await screen.findByTestId("login-code")).toHaveTextContent("KQ7-4MZ");
  expect(screen.getByText("anastroctl account session approve KQ7-4MZ")).toBeInTheDocument();
  expect(router.state.location.pathname).toBe("/sign-in");

  await act(() => vi.advanceTimersByTimeAsync(2_100));
  expect(api.find("POST", "/v1/auth/web-logins/complete")[0].body).toEqual({ secret: "anastro_wl_s" });
  expect(router.state.location.pathname).toBe("/sign-in");

  approved = true;
  const before = localStorage.getItem(ACCOUNT_CHANGE_SIGNAL_KEY);
  await act(() => vi.advanceTimersByTimeAsync(2_100));
  await waitFor(() => expect(router.state.location.pathname).toBe("/"));
  expect(localStorage.getItem(ACCOUNT_CHANGE_SIGNAL_KEY)).not.toBe(before);
  expect(await screen.findByRole("button", { name: /Sign out/ })).toBeInTheDocument();
  expect(api.find("POST", "/v1/auth/web-logins")).toHaveLength(1);
  unmount();
  await act(() => vi.advanceTimersByTimeAsync(10_000));
  expect(api.find("POST", "/v1/auth/web-logins/complete")).toHaveLength(2);
});

test("offers a new code when one expires", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  const api = fakeApi({
    ...signedIn,
    "GET /v1/auth/whoami": { kind: "anonymous" },
    "POST /v1/auth/web-logins": { secret: "s", code: "KQ7-4MZ", expires_at: "2030-01-01T00:00:00Z" },
    "POST /v1/auth/web-logins/complete": { status: "expired" },
  });
  renderApp("/sign-in");
  await screen.findByTestId("login-code");
  await act(() => vi.advanceTimersByTimeAsync(2_100));
  fireEvent.click(await screen.findByRole("button", { name: "Get a new code" }));
  await waitFor(() => expect(api.find("POST", "/v1/auth/web-logins")).toHaveLength(2));
});

test("stops polling a web login after sensitive state changes", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  const api = fakeApi({
    ...signedIn,
    "GET /v1/auth/whoami": { kind: "anonymous" },
    "POST /v1/auth/web-logins": { secret: "stale-secret", code: "KQ7-4MZ", expires_at: "2030-01-01T00:00:00Z" },
    "POST /v1/auth/web-logins/complete": { status: "pending" },
  });
  renderApp("/sign-in");
  await screen.findByTestId("login-code");

  invalidateSensitiveStateLeases();
  await act(() => vi.advanceTimersByTimeAsync(2_100));

  expect(api.find("POST", "/v1/auth/web-logins/complete")).toHaveLength(0);
});

test("unmount before a web-login request cancels its timer and preserves state", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  const api = fakeApi({
    ...signedIn,
    "GET /v1/auth/whoami": { kind: "anonymous" },
    "POST /v1/auth/web-logins": { secret: "unmounted-secret", code: "KQ7-4MZ", expires_at: "2030-01-01T00:00:00Z" },
    "POST /v1/auth/web-logins/complete": { status: "signed_in" },
  });
  const view = renderApp("/sign-in");
  await screen.findByTestId("login-code");
  const expectPreserved = expectSignedInEffectsBlocked(view.queryClient);

  view.unmount();
  await act(() => vi.advanceTimersByTimeAsync(10_000));

  expect(api.find("POST", "/v1/auth/web-logins/complete")).toHaveLength(0);
  expect(view.router.state.location.pathname).toBe("/sign-in");
  expectPreserved();
});

test("unmount during an abort-ignored web-login request blocks its late response", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  const api = fakeApi({
    ...signedIn,
    "GET /v1/auth/whoami": { kind: "anonymous" },
    "POST /v1/auth/web-logins": { secret: "in-flight-secret", code: "KQ7-4MZ", expires_at: "2030-01-01T00:00:00Z" },
    "POST /v1/auth/web-logins/complete": { status: "signed_in" },
  });
  const delayed = delayNextWebLoginCompletion();
  const view = renderApp("/sign-in");
  await screen.findByTestId("login-code");
  await act(() => vi.advanceTimersByTimeAsync(2_100));
  await waitFor(() => expect(api.find("POST", "/v1/auth/web-logins/complete")).toHaveLength(1));
  const expectPreserved = expectSignedInEffectsBlocked(view.queryClient);

  view.unmount();
  expect(delayed.request()?.signal.aborted).toBe(true);
  delayed.release();
  await act(() => vi.advanceTimersByTimeAsync(0));

  expect(view.router.state.location.pathname).toBe("/sign-in");
  expectPreserved();
});

test("unmount between a web-login response and commit blocks signed-in effects", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  const delayed = delayedJsonResponse({ status: "signed_in" });
  const api = fakeApi({
    ...signedIn,
    "GET /v1/auth/whoami": { kind: "anonymous" },
    "POST /v1/auth/web-logins": { secret: "parsing-secret", code: "KQ7-4MZ", expires_at: "2030-01-01T00:00:00Z" },
    "POST /v1/auth/web-logins/complete": delayed.response,
  });
  const view = renderApp("/sign-in");
  await screen.findByTestId("login-code");
  await act(() => vi.advanceTimersByTimeAsync(2_100));
  await waitFor(() => expect(delayed.text).toHaveBeenCalledTimes(1));
  const request = vi.mocked(globalThis.fetch).mock.calls
    .map(([input]) => input as Request)
    .find((candidate) => new URL(candidate.url).pathname === "/v1/auth/web-logins/complete");
  const expectPreserved = expectSignedInEffectsBlocked(view.queryClient);

  view.unmount();
  expect(request?.signal.aborted).toBe(true);
  delayed.release();
  await act(() => vi.advanceTimersByTimeAsync(0));

  expect(api.find("POST", "/v1/auth/web-logins/complete")).toHaveLength(1);
  expect(view.router.state.location.pathname).toBe("/sign-in");
  expectPreserved();
});

test("unmount during retry sleep prevents another web-login request", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  const api = fakeApi({
    ...signedIn,
    "GET /v1/auth/whoami": { kind: "anonymous" },
    "POST /v1/auth/web-logins": { secret: "retry-secret", code: "KQ7-4MZ", expires_at: "2030-01-01T00:00:00Z" },
    "POST /v1/auth/web-logins/complete": () => problem(503, "restarting"),
  });
  const view = renderApp("/sign-in");
  await screen.findByTestId("login-code");
  await act(() => vi.advanceTimersByTimeAsync(2_100));
  await waitFor(() => expect(api.find("POST", "/v1/auth/web-logins/complete")).toHaveLength(1));
  const expectPreserved = expectSignedInEffectsBlocked(view.queryClient);

  view.unmount();
  await act(() => vi.advanceTimersByTimeAsync(10_000));

  expect(api.find("POST", "/v1/auth/web-logins/complete")).toHaveLength(1);
  expect(view.router.state.location.pathname).toBe("/sign-in");
  expectPreserved();
});

test("StrictMode polls once per mount and a stale mount cannot commit", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  const stale = delayedJsonResponse({ status: "signed_in" });
  let starts = 0;
  const api = fakeApi({
    ...signedIn,
    "GET /v1/auth/whoami": { kind: "anonymous" },
    "POST /v1/auth/web-logins": () => {
      starts++;
      return { secret: `secret-${starts}`, code: `CODE-${starts}`, expires_at: "2030-01-01T00:00:00Z" };
    },
    "POST /v1/auth/web-logins/complete": (call: Call) =>
      (call.body as { secret: string }).secret === "secret-1" ? stale.response : { status: "pending" },
  });
  const first = renderApp("/sign-in", true);
  expect(await screen.findByTestId("login-code")).toHaveTextContent("CODE-1");
  expect(api.find("POST", "/v1/auth/web-logins")).toHaveLength(1);
  await act(() => vi.advanceTimersByTimeAsync(2_100));
  await waitFor(() => expect(stale.text).toHaveBeenCalledTimes(1));

  first.unmount();
  const second = renderApp("/sign-in", true);
  expect(await screen.findByTestId("login-code")).toHaveTextContent("CODE-2");
  expect(api.find("POST", "/v1/auth/web-logins")).toHaveLength(2);
  const expectPreserved = expectSignedInEffectsBlocked(second.queryClient);

  stale.release();
  await act(() => vi.advanceTimersByTimeAsync(0));
  expect(first.router.state.location.pathname).toBe("/sign-in");
  expect(second.router.state.location.pathname).toBe("/sign-in");
  expectPreserved();

  await act(() => vi.advanceTimersByTimeAsync(2_100));
  expect(api.find("POST", "/v1/auth/web-logins/complete").map((call) => call.body)).toEqual([
    { secret: "secret-1" },
    { secret: "secret-2" },
  ]);
  second.unmount();
});

test("a web-login response invalidated before its commit cannot navigate", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  const api = fakeApi({
    ...signedIn,
    "GET /v1/auth/whoami": { kind: "anonymous" },
    "POST /v1/auth/web-logins": { secret: "stale-secret", code: "KQ7-4MZ", expires_at: "2030-01-01T00:00:00Z" },
    "POST /v1/auth/web-logins/complete": () => {
      queueMicrotask(invalidateSensitiveStateLeases);
      return { status: "signed_in" };
    },
  });
  const { router } = renderApp("/sign-in");
  await screen.findByTestId("login-code");

  await act(() => vi.advanceTimersByTimeAsync(2_100));

  expect(api.find("POST", "/v1/auth/web-logins/complete")).toHaveLength(1);
  expect(router.state.location.pathname).toBe("/sign-in");
});

test("a session that ends clears caches and routes when draft removal throws", async () => {
  activateAccountStorage(window.location.origin, me.id, me.device);
  useUi.getState().setDraft("t1", "session secret");
  useDrafts.getState().setFiles("t1", [{ name: "secret.txt", media_type: "text/plain", data: "c2VjcmV0" }]);
  const key = accountStorageKey(window.location.origin, me.id, me.device);
  fakeApi({
    ...signedIn,
    "GET /v1/projects": () =>
      new Response(JSON.stringify({ title: "Unauthorized", status: 401, detail: "sign in to use this operation" }), {
        status: 401,
        headers: { "content-type": "application/problem+json" },
      }),
    "POST /v1/auth/web-logins": { secret: "s", code: "KQ7-4MZ", expires_at: "2030-01-01T00:00:00Z" },
  });
  const remove = vi.spyOn(Storage.prototype, "removeItem").mockImplementation(() => {
    throw new DOMException("storage disabled", "SecurityError");
  });
  try {
    const { queryClient, router } = renderApp("/");
    await waitFor(() => expect(router.state.location.pathname).toBe("/sign-in"));
    expect(queryClient.getQueryData(["whoami"])).toEqual({ kind: "anonymous" });
    expect(useUi.getState().drafts).toEqual({});
    expect(useDrafts.getState().files).toEqual({});
    expect(remove).toHaveBeenCalledWith(key);
  } finally {
    remove.mockRestore();
  }
  expect(localStorage.getItem(key)).toContain("session secret");
});

test("signing out clears the active account draft", async () => {
  fakeApi({ ...signedIn, "POST /v1/auth/sign-out": {} });
  const { router } = renderApp("/");
  const signOut = await screen.findByRole("button", { name: "Sign out" });
  useUi.getState().setDraft("t1", "logout secret");
  fireEvent.click(signOut);
  await waitFor(() => expect(router.state.location.pathname).toBe("/sign-in"));
  expect(useUi.getState().drafts).toEqual({});
});

test("signing out signals other tabs without a persisted draft", async () => {
  fakeApi({ ...signedIn, "POST /v1/auth/sign-out": {} });
  const { router } = renderApp("/");
  const signOut = await screen.findByRole("button", { name: "Sign out" });
  const key = accountStorageKey(window.location.origin, me.id, me.device);
  expect(localStorage.getItem(key)).toBeNull();
  const before = localStorage.getItem(ACCOUNT_CHANGE_SIGNAL_KEY);

  fireEvent.click(signOut);

  await waitFor(() => expect(router.state.location.pathname).toBe("/sign-in"));
  expect(localStorage.getItem(ACCOUNT_CHANGE_SIGNAL_KEY)).not.toBe(before);
});

test("an OIDC sign-in is finished from the UI, then goes where it was headed", async () => {
  let finished = false;
  const api = fakeApi({
    ...signedIn,
    "GET /v1/auth/whoami": () => (finished ? me : { kind: "anonymous" }),
    "POST /v1/auth/oidc/finish": () => {
      finished = true;
      return { user: "u1", name: "frank", return_to: "/settings?tab=1" };
    },
    "GET /v1/auth/methods": { passkeys: true, oidc: [] },
    "GET /v1/auth/passkeys": [],
    "GET /v1/auth/sessions": [],
    "GET /v1/auth/tokens": [],
  });
  const { router } = renderApp("/sign-in/finish");
  await waitFor(() => expect(router.state.location.pathname).toBe("/settings"));
  expect(router.state.location.search).toEqual({ tab: 1 });
  expect(api.find("POST", "/v1/auth/oidc/finish")).toHaveLength(1);
});

test("an invalidated OIDC finish response cannot clear queries or change route", async () => {
  const api = fakeApi({
    ...signedIn,
    "GET /v1/auth/whoami": { kind: "anonymous" },
    "POST /v1/auth/oidc/finish": () => {
      queueMicrotask(invalidateSensitiveStateLeases);
      return { user: "u1", name: "frank", return_to: "/settings" };
    },
  });
  const { router } = renderApp("/sign-in/finish");

  await waitFor(() => expect(api.find("POST", "/v1/auth/oidc/finish")).toHaveLength(1));
  await act(() => Promise.resolve());
  expect(router.state.location.pathname).toBe("/sign-in/finish");
});

test("an invalid stored OIDC return path falls back to the home page", async () => {
  let finished = false;
  const api = fakeApi({
    ...signedIn,
    "GET /v1/auth/whoami": () => (finished ? me : { kind: "anonymous" }),
    "POST /v1/auth/oidc/finish": () => {
      finished = true;
      return { user: "u1", name: "frank", return_to: "/%252fattacker.example" };
    },
  });
  const { router } = renderApp("/sign-in/finish");
  await waitFor(() => expect(api.find("POST", "/v1/auth/oidc/finish")).toHaveLength(1));
  await waitFor(() => expect(router.state.location.pathname).toBe("/"));
});

test("a finish that fails says so", async () => {
  fakeApi({ ...signedIn, "POST /v1/auth/oidc/finish": () => problem(404, "that sign-in expired; try again") });
  renderApp("/sign-in/finish");
  expect(await screen.findByRole("alert")).toHaveTextContent("that sign-in expired");
  expect(screen.getByRole("link", { name: "Back to sign in" })).toHaveAttribute("href", "/sign-in");
});

test("behind Cloudflare Access, the sign-in page signs in by itself", async () => {
  let signed = false;
  const api = fakeApi({
    ...signedIn,
    "GET /v1/auth/whoami": () => (signed ? me : { kind: "anonymous" }),
    "GET /v1/auth/methods": { passkeys: false, oidc: [], cloudflare_access: true },
    "POST /v1/auth/web-logins": { secret: "s", code: "KQ7-4MZ", expires_at: "2030-01-01T00:00:00Z" },
    "POST /v1/auth/cloudflare-access/sign-in": () => {
      signed = true;
      return { user: "u1", name: "frank" };
    },
  });
  const { router } = renderApp("/sign-in");
  await waitFor(() => expect(router.state.location.pathname).toBe("/"));
  expect(api.find("POST", "/v1/auth/cloudflare-access/sign-in")[0].body).toMatchObject({ name: expect.any(String) });
});

test("an invalidated Cloudflare Access response cannot sign in", async () => {
  const api = fakeApi({
    ...signedIn,
    "GET /v1/auth/whoami": { kind: "anonymous" },
    "GET /v1/auth/methods": { passkeys: false, oidc: [], cloudflare_access: true },
    "POST /v1/auth/web-logins": { secret: "s", code: "KQ7-4MZ", expires_at: "2030-01-01T00:00:00Z" },
    "POST /v1/auth/cloudflare-access/sign-in": () => {
      queueMicrotask(invalidateSensitiveStateLeases);
      return { user: "u1", name: "frank" };
    },
  });
  const { router } = renderApp("/sign-in");

  await waitFor(() => expect(api.find("POST", "/v1/auth/cloudflare-access/sign-in")).toHaveLength(1));
  await act(() => Promise.resolve());
  expect(router.state.location.pathname).toBe("/sign-in");
});

test("without Access's assertion, it offers the button and stays quiet", async () => {
  const api = fakeApi({
    ...signedIn,
    "GET /v1/auth/whoami": { kind: "anonymous" },
    "GET /v1/auth/methods": { passkeys: false, oidc: [], cloudflare_access: true },
    "POST /v1/auth/web-logins": { secret: "s", code: "KQ7-4MZ", expires_at: "2030-01-01T00:00:00Z" },
    "POST /v1/auth/cloudflare-access/sign-in": () => problem(401, "no Cloudflare Access assertion"),
  });
  renderApp("/sign-in");
  expect(await screen.findByRole("button", { name: "Continue with Cloudflare Access" })).toBeInTheDocument();
  await waitFor(() => expect(api.find("POST", "/v1/auth/cloudflare-access/sign-in")).toHaveLength(1));
  expect(screen.queryByText(/no Cloudflare Access assertion/)).toBeNull();
});

test("an invite is accepted by signing in with a provider", async () => {
  const assign = vi.fn();
  vi.stubGlobal("location", { ...window.location, assign, hash: "#anastro_en_abc", origin: window.location.origin });
  const api = fakeApi({
    ...signedIn,
    "GET /v1/auth/whoami": { kind: "anonymous" },
    "GET /v1/auth/methods": { passkeys: true, oidc: [{ name: "google" }] },
    "POST /v1/auth/enrollments/lookup": {
      kind: "invite",
      email: "dana@example.com",
      org: "acme",
      role: "member",
      expires_at: "2030-01-01T00:00:00Z",
    },
    "POST /v1/auth/enrollments/oidc": { url: "https://accounts.example/authorize?state=y" },
  });
  renderApp("/enroll");
  fireEvent.change(await screen.findByRole("textbox", { name: "Your name" }), { target: { value: "Dana" } });
  fireEvent.click(screen.getByRole("button", { name: "Continue with Google" }));
  await waitFor(() => expect(assign).toHaveBeenCalledWith("https://accounts.example/authorize?state=y"));
  expect(api.find("POST", "/v1/auth/enrollments/oidc")[0].body).toMatchObject({
    token: "anastro_en_abc",
    provider: "google",
    user_name: "Dana",
  });
  expect(window.sessionStorage.getItem("anastro_enroll_token")).toBe("anastro_en_abc");
  vi.unstubAllGlobals();

  // The provider sends it back with an error and no fragment: the invite is still there.
  renderApp("/enroll?auth_error=that%20name%20is%20taken");
  expect(await screen.findByRole("alert")).toHaveTextContent("that name is taken");
  await waitFor(() => expect(api.find("POST", "/v1/auth/enrollments/lookup").at(-1)?.body).toEqual({ token: "anastro_en_abc" }));
  window.sessionStorage.clear();
});

test("an invalidated enrollment OIDC response stores no token and does not redirect", async () => {
  const assign = vi.fn();
  vi.stubGlobal("location", { ...window.location, assign, hash: "#anastro_en_stale", origin: window.location.origin });
  const api = fakeApi({
    ...signedIn,
    "GET /v1/auth/whoami": { kind: "anonymous" },
    "GET /v1/auth/methods": { passkeys: true, oidc: [{ name: "google" }] },
    "POST /v1/auth/enrollments/lookup": {
      kind: "invite",
      email: "dana@example.com",
      org: "acme",
      role: "member",
      expires_at: "2030-01-01T00:00:00Z",
    },
    "POST /v1/auth/enrollments/oidc": () => {
      queueMicrotask(invalidateSensitiveStateLeases);
      return { url: "https://accounts.example/authorize?state=stale" };
    },
  });
  renderApp("/enroll");
  fireEvent.click(await screen.findByRole("button", { name: "Continue with Google" }));

  await waitFor(() => expect(api.find("POST", "/v1/auth/enrollments/oidc")).toHaveLength(1));
  await act(() => Promise.resolve());
  expect(assign).not.toHaveBeenCalled();
  expect(window.sessionStorage.getItem("anastro_enroll_token")).toBeNull();
  vi.unstubAllGlobals();
});

test("names the browser for the approver", () => {
  expect(
    browserName("Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0) AppleWebKit/605.1.15 (KHTML, like Gecko) Chrome/140.0 Safari/537.36"),
  ).toBe("Chrome on macOS");
  expect(browserName("Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0")).toBe("Firefox on Linux");
});
