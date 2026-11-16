import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { invalidateSensitiveStateLeases } from "@/lib/account-generation";
import { useUi } from "@/lib/store";
import { useDrafts } from "@/lib/drafts";
import { choose, fakeApi, renderApp, signedIn, thread } from "@/test/fake-api";

const methods = { passkeys: true, oidc: [{ name: "google" }] };

const account = {
  "GET /v1/auth/methods": methods,
  "GET /v1/auth/passkeys": [],
  "GET /v1/auth/identities": [],
  "GET /v1/auth/sessions": [],
  "GET /v1/auth/devices": [],
  "GET /v1/auth/tokens": [],
};

test("a phone can navigate settings by section name", async () => {
  vi.stubGlobal("matchMedia", vi.fn((query: string) => ({
    matches: query === "(max-width: 767px)" || query === "(max-width: 980px)",
    media: query,
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  })));
  fakeApi({ ...signedIn, ...account });
  const { router } = renderApp("/settings");
  await choose("Settings section", "Devices & sessions");
  await waitFor(() => expect(router.state.location.pathname).toBe("/settings/devices"));
  expect(await screen.findByRole("heading", { name: "Approve a device or browser" })).toBeInTheDocument();
});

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

test("settings has a section nav, for you and for the org", async () => {
  fakeApi({ ...signedIn, ...account });
  const { router } = renderApp("/settings");
  const nav = await screen.findByRole("navigation", { name: "Settings sections" });
  for (const name of ["Account", "Devices & sessions", "API tokens", "Interface", "Members", "Inference"])
    expect(within(nav).getByRole("link", { name })).toBeInTheDocument();
  expect(within(nav).getByRole("link", { name: "Account" })).toHaveAttribute("aria-current", "page");
  fireEvent.click(within(nav).getByRole("link", { name: "Devices & sessions" }));
  await waitFor(() => expect(router.state.location.pathname).toBe("/settings/devices"));
  expect(await screen.findByRole("heading", { name: "Approve a device or browser" })).toBeInTheDocument();
});

test("Interface: a diff's files can start collapsed", async () => {
  fakeApi({ ...signedIn });
  renderApp("/settings/interface");
  await choose("Default diff file state", "Collapsed");
  expect(useUi.getState().diffPrefs.collapsed).toBe(true);
  await choose("Default diff file state", "Expanded");
  expect(useUi.getState().diffPrefs.collapsed).toBe(false);
});

test("Threads: idle threads auto-settle after the days set, or never", async () => {
  fakeApi({ ...signedIn });
  renderApp("/settings/threads");
  const days = await screen.findByRole("spinbutton", { name: "Days before auto-settle" });
  expect(days).toHaveValue(7);
  fireEvent.change(days, { target: { value: "200" } });
  fireEvent.blur(days);
  expect(useUi.getState().autoSettleDays).toBe(90);
  fireEvent.click(screen.getByRole("switch", { name: "Auto-settle inactive threads" }));
  expect(useUi.getState().autoSettleDays).toBeNull();
  expect(screen.queryByRole("spinbutton", { name: "Days before auto-settle" })).not.toBeInTheDocument();
});

test("Archived threads: each project's, unarchived or deleted", async () => {
  let archived = [thread({ id: "t9", title: "Old work", status: "archived", archived_at: "2026-02-01T00:00:00Z" }).thread];
  const api = fakeApi({
    ...signedIn,
    "GET /v1/threads": (c: { query: URLSearchParams }) => (c.query.get("archived_only") === "true" ? archived : []),
    "POST /v1/threads/:id/unarchive": () => {
      archived = [];
      return thread({ id: "t9", title: "Old work" });
    },
  });
  renderApp("/settings/archived");
  const section = await screen.findByRole("region", { name: "api-server" });
  expect(await within(section).findByText("Old work")).toBeInTheDocument();
  expect(within(section).getByRole("button", { name: "Delete Old work" })).toBeInTheDocument();
  fireEvent.click(within(section).getByRole("button", { name: "Unarchive Old work" }));
  await waitFor(() => expect(api.find("POST", "/v1/threads/t9/unarchive")).toHaveLength(1));
  expect(await within(section).findByText("No archived threads.")).toBeInTheDocument();
});

test("Interface: the chat's timestamps, width, tool calls, code wrapping and math, and what sends", async () => {
  fakeApi({ ...signedIn });
  renderApp("/settings/interface");
  await choose("Timestamp format", "24-hour");
  expect(useUi.getState().timestampFormat).toBe("24-hour");
  await choose("Chat width", "Wide");
  expect(useUi.getState().chatWidth).toBe("wide");
  expect(document.querySelector("main")).toHaveAttribute("data-chat-width", "wide");
  await choose("Tool calls in chat", "Zen");
  expect(useUi.getState().toolCalls).toBe("zen");
  await choose("Send shortcut", /when multiline/);
  expect(useUi.getState().sendKey).toBe("mod-enter-multiline");
  fireEvent.click(screen.getByRole("switch", { name: "Wrap code lines" }));
  expect(useUi.getState().wordWrap).toBe(true);
  fireEvent.click(screen.getByRole("switch", { name: "Render math" }));
  expect(useUi.getState().math).toBe(true);
  act(() => useUi.getState().setTimestampFormat("locale"));
});

test("Interface: the terminal's font size", async () => {
  fakeApi({ ...signedIn });
  renderApp("/settings/interface");
  await choose("Terminal font size", "15 px");
  expect(useUi.getState().terminalFontSize).toBe(15);
  act(() => useUi.getState().setTerminalFontSize(40));
  expect(useUi.getState().terminalFontSize).toBe(20);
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
    ...account,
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
  renderApp("/settings/tokens");
  expect(await screen.findByText("No API tokens.")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: /New token/ }));
  fireEvent.change(await screen.findByRole("textbox", { name: "Token name" }), { target: { value: "ci" } });
  await choose("Expires in", "7 days");
  await choose("Token project", "api-server");
  fireEvent.click(screen.getByRole("switch", { name: "Read-only" }));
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
  fireEvent.click(within(row).getByRole("button", { name: "Revoke" }));
  fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Revoke" }));
  await waitFor(() => expect(screen.queryByTestId("new-token")).toBeNull());
  expect(api.find("DELETE", "/v1/auth/tokens/at1")).toHaveLength(1);
  expect(await screen.findByText("No API tokens.")).toBeInTheDocument();
});

test("passkeys are listed, renamed in a dialog and removed after confirming", async () => {
  const api = fakeApi({
    ...signedIn,
    ...account,
    "GET /v1/auth/passkeys": [
      { id: "pk1", name: "MacBook", rp_id: "localhost", created_at: "2026-01-01T00:00:00Z", last_used_at: null },
    ],
    "PATCH /v1/auth/passkeys/:id": { id: "pk1", name: "Work laptop" },
    "DELETE /v1/auth/passkeys/:id": undefined,
  });
  renderApp("/settings");
  const row = await screen.findByTestId("passkey-MacBook");
  expect(row).toHaveTextContent("localhost");
  expect(row).toHaveTextContent("never used");
  fireEvent.click(within(row).getByRole("button", { name: "Rename" }));
  const name = within(await screen.findByRole("dialog")).getByRole("textbox", { name: "Name" });
  fireEvent.change(name, { target: { value: "Work laptop" } });
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(api.find("PATCH", "/v1/auth/passkeys/pk1")[0]?.body).toEqual({ name: "Work laptop" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  fireEvent.click(within(row).getByRole("button", { name: "Remove" }));
  expect(await screen.findByRole("dialog")).toHaveTextContent("Remove MacBook?");
  fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Remove" }));
  await waitFor(() => expect(api.find("DELETE", "/v1/auth/passkeys/pk1")).toHaveLength(1));
});

test("devices are listed and revoked", async () => {
  const api = fakeApi({
    ...signedIn,
    ...account,
    "GET /v1/auth/devices": [
      {
        endpoint_id: "e1aaaaaaaaaaaaaaaa",
        name: "laptop",
        approved_at: "2026-01-01T00:00:00Z",
        current: true,
        info: { kind: "computer", model: "MacBookPro18,3", os: "macos", os_version: "26.1", hostname: "studio" },
      },
      {
        endpoint_id: "e4cccccccccccccccc",
        name: "Anastro app",
        approved_at: "2026-01-01T00:00:00Z",
        current: false,
        info: { kind: "phone", model: "iPhone17,1", os: "ios", os_version: "26.1" },
      },
      { endpoint_id: "e2bbbbbbbbbbbbbbbb", name: "ci-box", approved_at: "2026-01-01T00:00:00Z", current: false },
      { endpoint_id: "e3", name: "old", approved_at: "2026-01-01T00:00:00Z", current: false, revoked_at: "2026-02-01T00:00:00Z" },
    ],
    "DELETE /v1/auth/devices/:id": undefined,
  });
  renderApp("/settings/devices");
  expect(await screen.findByTestId("device-laptop")).toHaveTextContent("this device");
  expect(screen.getByTestId("device-laptop")).toHaveTextContent("MacBook Pro · macOS 26.1 · studio");
  expect(within(screen.getByTestId("device-Anastro app")).getByLabelText("phone")).toBeInTheDocument();
  expect(screen.getByTestId("device-Anastro app")).toHaveTextContent("iPhone · iOS 26.1");
  expect(screen.queryByTestId("device-old")).toBeNull();
  fireEvent.click(within(screen.getByTestId("device-ci-box")).getByRole("button", { name: "Revoke" }));
  fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Revoke" }));
  await waitFor(() => expect(api.find("DELETE", "/v1/auth/devices/e2bbbbbbbbbbbbbbbb")).toHaveLength(1));
});

test("a sensitive action that wants a fresh sign-in asks to confirm it's you", async () => {
  const api = fakeApi({
    ...signedIn,
    ...account,
    "POST /v1/auth/devices": stepUp,
  });
  renderApp("/settings/devices");
  fireEvent.change(await screen.findByRole("textbox", { name: "Device" }), { target: { value: "anastro-device:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa?name=work%20laptop" } });
  fireEvent.click(screen.getByRole("button", { name: "Approve device" }));
  const dialog = await screen.findByRole("dialog");
  expect(dialog).toHaveTextContent("Confirm it's you");
  expect(dialog).toHaveTextContent("in the last 5 min");
  expect(screen.getByRole("button", { name: /Use a passkey/ })).toBeInTheDocument();
  expect(await screen.findByRole("button", { name: "Continue with Google" })).toBeInTheDocument();
  expect(api.find("POST", "/v1/auth/devices")[0].body).toEqual({ endpoint_id: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", name: "work laptop", pairing: false });
  fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
});

test("a failed reauthentication clears account-owned drafts and attachments", async () => {
  fakeApi({
    ...signedIn,
    ...account,
    "POST /v1/auth/devices": stepUp,
    "POST /v1/auth/passkeys/reauths": () =>
      new Response(JSON.stringify({ title: "Reauthentication failed", status: 400, detail: "that passkey could not confirm the account" }), {
        status: 400,
        headers: { "content-type": "application/problem+json" },
      }),
  });
  renderApp("/settings/devices");
  fireEvent.change(await screen.findByRole("textbox", { name: "Device" }), { target: { value: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" } });
  fireEvent.click(screen.getByRole("button", { name: "Approve device" }));
  await screen.findByRole("dialog");
  useUi.getState().setDraft("t1", "reauth secret");
  useDrafts.getState().setFiles("t1", [{ name: "secret.txt", media_type: "text/plain", data: "c2VjcmV0" }]);
  fireEvent.click(screen.getByRole("button", { name: /Use a passkey/ }));
  await waitFor(() => expect(useUi.getState().drafts).toEqual({}));
  expect(useDrafts.getState().files).toEqual({});
});

test("sign-in identities link and unlink", async () => {
  const assign = vi.fn();
  vi.stubGlobal("location", { ...window.location, assign, origin: window.location.origin });
  const api = fakeApi({
    ...signedIn,
    ...account,
    "GET /v1/auth/identities": [
      { id: "i1", provider: "google", subject: "123", email: "frank@example.com", created_at: "2026-01-01T00:00:00Z" },
    ],
    "POST /v1/auth/oidc/:provider/link": { url: "https://accounts.example/authorize?state=l" },
  });
  renderApp("/settings");
  expect(await screen.findByText("Google · frank@example.com")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Link Google" }));
  await waitFor(() => expect(assign).toHaveBeenCalledWith("https://accounts.example/authorize?state=l"));
  expect(api.find("POST", "/v1/auth/oidc/google/link")[0].body).toMatchObject({ return_to: "/settings" });
});

test("an invalidated identity-link response cannot redirect", async () => {
  const assign = vi.fn();
  vi.stubGlobal("location", { ...window.location, assign, origin: window.location.origin });
  const api = fakeApi({
    ...signedIn,
    ...account,
    "POST /v1/auth/oidc/:provider/link": () => {
      queueMicrotask(invalidateSensitiveStateLeases);
      return { url: "https://accounts.example/authorize?state=stale" };
    },
  });
  renderApp("/settings");
  fireEvent.click(await screen.findByRole("button", { name: "Link Google" }));

  await waitFor(() => expect(api.find("POST", "/v1/auth/oidc/google/link")).toHaveLength(1));
  await act(() => Promise.resolve());
  expect(assign).not.toHaveBeenCalled();
  vi.unstubAllGlobals();
});

test("invalidated phone enrollment cannot invalidate queries or construct a pairing link", async () => {
  const publicKey = {} as CryptoKey;
  const privateKey = {} as CryptoKey;
  const subtle = {
    generateKey: vi.fn(async () => ({ publicKey, privateKey })),
    exportKey: vi.fn(async (format: string) =>
      format === "raw" ? new Uint8Array(32).fill(1).buffer : new Uint8Array(48).fill(2).buffer,
    ),
  };
  vi.stubGlobal("crypto", { subtle });
  const api = fakeApi({
    ...signedIn,
    ...account,
    "POST /v1/auth/devices": () => {
      queueMicrotask(invalidateSensitiveStateLeases);
      return { nodes: [{ name: "cp1", node_id: "node1", relay: "https://relay.example" }] };
    },
  });
  renderApp("/settings/devices");
  fireEvent.click(await screen.findByRole("button", { name: "Connect a device" }));

  await waitFor(() => expect(api.find("POST", "/v1/auth/devices")).toHaveLength(1));
  await act(() => Promise.resolve());
  expect(api.find("GET", "/v1/auth/devices")).toHaveLength(1);
  expect(api.find("GET", "/.anastroctl/nodes")).toHaveLength(0);
  expect(screen.queryByRole("img", { name: "QR code to connect a phone or computer" })).toBeNull();
  expect(screen.queryByRole("alert")).toBeNull();
  vi.unstubAllGlobals();
});

test("members: roles changed, people removed and invited by admins", async () => {
  type M = { user_id: string; name: string; role: string; created_at: string };
  let members: M[] = [
    { user_id: "u1", name: "frank", role: "admin", created_at: "2026-01-01T00:00:00Z" },
    { user_id: "u2", name: "dana", role: "member", created_at: "2026-01-01T00:00:00Z" },
  ];
  const api = fakeApi({
    ...signedIn,
    ...account,
    "GET /v1/orgs/:org/members": () => members,
    "PUT /v1/orgs/:org/members/:user": (c: { body: unknown }) => {
      members = members.map((m) => (m.user_id === "u2" ? { ...m, role: (c.body as { role: string }).role } : m));
      return members;
    },
    "GET /v1/orgs/:org/invites": [
      { id: "iv1", email: "old@example.com", role: "viewer", created_at: "2026-01-01T00:00:00Z", expires_at: "2030-01-01T00:00:00Z" },
    ],
    "DELETE /v1/orgs/:org/invites/:id": undefined,
    "POST /v1/orgs/:org/invites": {
      id: "iv2",
      email: "alice@example.com",
      role: "member",
      created_at: "2026-01-01T00:00:00Z",
      expires_at: "2030-01-01T00:00:00Z",
      nodes: [{ name: "cp1", node_id: "b".repeat(64), relay: "https://relay.example.com/" }],
    },
  });
  useUi.setState({ org: "o2" });
  renderApp("/settings/members");
  const dana = await screen.findByTestId("member-dana");
  expect(within(await screen.findByTestId("member-frank")).getByText("you")).toBeInTheDocument();
  await choose("Role of dana", "Viewer");
  await waitFor(() => expect(api.find("PUT", "/v1/orgs/o2/members/u2")[0]?.body).toEqual({ role: "viewer" }));
  // An admin can't make owners.
  fireEvent.click(within(dana).getByRole("combobox", { name: "Role of dana" }));
  expect(screen.queryByRole("option", { name: "Owner" })).toBeNull();
  fireEvent.keyDown(document.activeElement!, { key: "Escape" });

  expect(await screen.findByTestId("invite-old@example.com")).toHaveTextContent("viewer");
  fireEvent.click(within(screen.getByTestId("invite-old@example.com")).getByRole("button", { name: "Withdraw" }));
  await waitFor(() => expect(api.find("DELETE", "/v1/orgs/o2/invites/iv1")).toHaveLength(1));

  fireEvent.click(screen.getByRole("button", { name: /Invite$/ }));
  fireEvent.change(await screen.findByRole("textbox", { name: "Email" }), { target: { value: "alice@example.com" } });
  fireEvent.click(screen.getByRole("button", { name: "Create invite" }));
  // The link carries a key this browser made; the cluster gets only its public half.
  expect(await screen.findByTestId("invite-link")).toHaveTextContent(/^anastro:\/\/enroll#/);
  const body = api.find("POST", "/v1/orgs/o2/invites")[0].body as { endpoint_id: string };
  expect(body).toEqual({ email: "alice@example.com", role: "member", endpoint_id: expect.stringMatching(/^[0-9a-f]{64}$/) });
  const payload = JSON.parse(atob(screen.getByTestId("invite-link").textContent!.split("#")[1].replace(/-/g, "+").replace(/_/g, "/")));
  expect(payload.nodes[0].relay).toBe("https://relay.example.com/");
  expect(payload.key).not.toContain(body.endpoint_id);
});

test("a personal org has no invites", async () => {
  const api = fakeApi({ ...signedIn, ...account });
  renderApp("/settings/members");
  expect(await screen.findByText(/Your personal org/)).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: /Invite/ })).toBeNull();
  expect(api.find("GET", "/v1/orgs/o1/invites")).toHaveLength(0);
});
