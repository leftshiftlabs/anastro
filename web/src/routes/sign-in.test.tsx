import { act, fireEvent, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";
import { fakeApi, me, renderApp, signedIn } from "@/test/fake-api";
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
  expect(screen.getByText("anastroctl sessions approve KQ7-4MZ")).toBeInTheDocument();
  expect(router.state.location.pathname).toBe("/sign-in");

  await act(() => vi.advanceTimersByTimeAsync(2_100));
  expect(api.find("POST", "/v1/auth/web-logins/complete")[0].body).toEqual({ secret: "anastro_wl_s" });
  expect(router.state.location.pathname).toBe("/sign-in");

  approved = true;
  await act(() => vi.advanceTimersByTimeAsync(2_100));
  await waitFor(() => expect(router.state.location.pathname).toBe("/"));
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

test("a session that ends sends you back to sign in", async () => {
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
});

test("names the browser for the approver", () => {
  expect(
    browserName("Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0) AppleWebKit/605.1.15 (KHTML, like Gecko) Chrome/140.0 Safari/537.36"),
  ).toBe("Chrome on macOS");
  expect(browserName("Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0")).toBe("Firefox on Linux");
});
