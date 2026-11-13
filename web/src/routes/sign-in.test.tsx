import { act, fireEvent, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";
import { invalidateSensitiveStateLeases } from "@/lib/account-generation";
import { ACCOUNT_CHANGE_SIGNAL_KEY, accountStorageKey, activateAccountStorage } from "@/lib/account-storage";
import { useDrafts } from "@/lib/drafts";
import { useUi } from "@/lib/store";
import { fakeApi, me, problem, renderApp, signedIn } from "@/test/fake-api";
import { browserName } from "./sign-in";

afterEach(() => vi.useRealTimers());

test("signs in with a code a device approves", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  let approved = false;
  const api = fakeApi({
    ...signedIn,
    "GET /v1/auth/whoami": () => (approved ? me : { kind: "anonymous" }),
    "POST /v1/auth/web-logins": { secret: "anastro_wl_s", code: "KQ7-4MZ", expires_at: "2030-01-01T00:00:00Z" },
    "POST /v1/auth/web-logins/complete": () => ({ status: approved ? "signed_in" : "pending" }),
  });
  const { router } = renderApp("/");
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

test("a session that ends sends you back to sign in", async () => {
  activateAccountStorage(window.location.origin, me.id);
  useUi.getState().setDraft("t1", "session secret");
  useDrafts.getState().setFiles("t1", [{ name: "secret.txt", media_type: "text/plain", data: "c2VjcmV0" }]);
  const key = accountStorageKey(window.location.origin, me.id);
  fakeApi({
    ...signedIn,
    "GET /v1/projects": () =>
      new Response(JSON.stringify({ title: "Unauthorized", status: 401, detail: "sign in to use this operation" }), {
        status: 401,
        headers: { "content-type": "application/problem+json" },
      }),
    "POST /v1/auth/web-logins": { secret: "s", code: "KQ7-4MZ", expires_at: "2030-01-01T00:00:00Z" },
  });
  const { router } = renderApp("/");
  await waitFor(() => expect(router.state.location.pathname).toBe("/sign-in"));
  expect(useUi.getState().drafts).toEqual({});
  expect(useDrafts.getState().files).toEqual({});
  expect(localStorage.getItem(key)).toBeNull();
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
  const key = accountStorageKey(window.location.origin, me.id);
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

test("names the browser for the approver", () => {
  expect(
    browserName("Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0) AppleWebKit/605.1.15 (KHTML, like Gecko) Chrome/140.0 Safari/537.36"),
  ).toBe("Chrome on macOS");
  expect(browserName("Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0")).toBe("Firefox on Linux");
});
