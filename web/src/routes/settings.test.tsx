import { fireEvent, screen, waitFor } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { useUi } from "@/lib/store";
import { fakeApi, renderApp, signedIn } from "@/test/fake-api";

const methods = { passkeys: true, oidc: [{ name: "google" }] };

function stepUp() {
  return new Response(
    JSON.stringify({
      type: "urn:anastro:problem:step-up-required",
      title: "Forbidden",
      status: 403,
      detail: "this needs a passkey or OIDC sign-in in the last 5 min: sign in again to confirm it's you",
    }),
    { status: 403, headers: { "content-type": "application/problem+json" } },
  );
}

test("the sign-in page offers passkeys, OIDC providers and a device's code", async () => {
  vi.stubGlobal("PublicKeyCredential", function PublicKeyCredential() {});
  const assign = vi.fn();
  vi.stubGlobal("location", { ...window.location, assign, origin: window.location.origin });
  const api = fakeApi({
    ...signedIn,
    "GET /v1/auth/whoami": { kind: "anonymous" },
    "GET /v1/auth/methods": methods,
    "POST /v1/auth/web-logins": { secret: "s", code: "KQ7-4MZ", expires_at: "2030-01-01T00:00:00Z" },
    "POST /v1/auth/oidc/:provider/sign-in": { url: "https://accounts.example/authorize?state=x" },
  });
  renderApp("/sign-in?auth_error=no%20Anastro%20user%20for%20bob%40other.com");
  expect(await screen.findByRole("alert")).toHaveTextContent("no Anastro user for bob@other.com");
  expect(await screen.findByRole("button", { name: /Sign in with a passkey/ })).toBeInTheDocument();
  expect(await screen.findByTestId("login-code")).toHaveTextContent("KQ7-4MZ");
  fireEvent.click(screen.getByRole("button", { name: "Continue with Google" }));
  await waitFor(() => expect(assign).toHaveBeenCalledWith("https://accounts.example/authorize?state=x"));
  expect(api.find("POST", "/v1/auth/oidc/google/sign-in")[0].body).toMatchObject({ return_to: "/" });
  vi.unstubAllGlobals();
});

test("API tokens: made, shown once, listed and revoked", async () => {
  type Token = Record<string, unknown>;
  let tokens: Token[] = [];
  const made: Token = {
    id: "at1",
    name: "ci",
    prefix: "anastro_at_1a2b3c4d",
    projects: ["p1"],
    scopes: ["read"],
    created_at: "2026-01-01T00:00:00Z",
    expires_at: "2030-01-01T00:00:00Z",
    last_used_at: null,
  };
  const api = fakeApi({
    ...signedIn,
    "GET /v1/auth/methods": methods,
    "GET /v1/auth/passkeys": [],
    "GET /v1/auth/identities": [],
    "GET /v1/auth/sessions": [],
    "GET /v1/auth/tokens": () => tokens,
    "POST /v1/auth/tokens": () => {
      tokens = [made];
      return { ...made, token: "anastro_at_secret" };
    },
    "DELETE /v1/auth/tokens/:id": () => {
      tokens = [];
      return undefined;
    },
  });
  renderApp("/settings");
  expect(await screen.findByText("No API tokens.")).toBeInTheDocument();
  fireEvent.change(screen.getByRole("textbox", { name: "Token name" }), { target: { value: "ci" } });
  fireEvent.change(screen.getByRole("combobox", { name: "Expires in" }), { target: { value: "7" } });
  fireEvent.change(await screen.findByRole("combobox", { name: "Token project" }), { target: { value: "p1" } });
  fireEvent.click(screen.getByRole("checkbox", { name: "Read-only" }));
  fireEvent.click(screen.getByRole("button", { name: "Create token" }));
  expect(await screen.findByTestId("new-token")).toHaveTextContent("anastro_at_secret");
  expect(screen.getByText(/won't be shown again/)).toBeInTheDocument();
  expect(api.find("POST", "/v1/auth/tokens")[0].body).toEqual({
    name: "ci",
    ttl_seconds: 7 * 86_400,
    scopes: ["read"],
    projects: ["p1"],
  });
  const row = await screen.findByTestId("token-ci");
  expect(row).toHaveTextContent("anastro_at_1a2b3c4d");
  expect(row).toHaveTextContent("api-server");
  fireEvent.click(screen.getByRole("button", { name: "Revoke" }));
  await waitFor(() => expect(screen.queryByTestId("new-token")).toBeNull());
  expect(api.find("DELETE", "/v1/auth/tokens/at1")).toHaveLength(1);
  expect(await screen.findByText("No API tokens.")).toBeInTheDocument();
});

test("owners can be invited", async () => {
  fakeApi({
    ...signedIn,
    "GET /v1/auth/methods": methods,
    "GET /v1/auth/passkeys": [],
    "GET /v1/auth/identities": [],
    "GET /v1/auth/sessions": [],
    "GET /v1/auth/tokens": [],
  });
  useUi.setState({ org: "o2" });
  renderApp("/settings");
  const role = await screen.findByRole("combobox", { name: "Role" });
  expect([...(role as HTMLSelectElement).options].map((o) => o.value)).toEqual(["owner", "admin", "member", "viewer"]);
  useUi.setState({ org: undefined });
});

test("a sensitive action that wants a fresh sign-in asks to confirm it's you", async () => {
  const api = fakeApi({
    ...signedIn,
    "GET /v1/auth/methods": methods,
    "GET /v1/auth/passkeys": [
      { id: "pk1", name: "MacBook", rp_id: "localhost", created_at: "2026-01-01T00:00:00Z", last_used_at: null },
    ],
    "GET /v1/auth/identities": [],
    "GET /v1/auth/sessions": [],
    "POST /v1/auth/device-logins/approve": stepUp,
  });
  renderApp("/settings");
  expect(await screen.findByTestId("passkey-MacBook")).toHaveTextContent("localhost");
  expect(await screen.findByRole("button", { name: "Link Google" })).toBeInTheDocument();
  fireEvent.change(screen.getByRole("textbox", { name: "Code" }), { target: { value: "kq7-4mz" } });
  fireEvent.click(screen.getByRole("button", { name: "Approve device" }));
  const dialog = await screen.findByRole("dialog");
  expect(dialog).toHaveTextContent("Confirm it's you");
  expect(dialog).toHaveTextContent("in the last 5 min");
  expect(screen.getByRole("button", { name: /Use a passkey/ })).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Continue with Google" })).toBeInTheDocument();
  expect(api.find("POST", "/v1/auth/device-logins/approve")[0].body).toEqual({ code: "kq7-4mz" });
  fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
});
