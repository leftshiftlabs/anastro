import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { invalidateSensitiveStateLeases } from "@/lib/account-generation";
import { useUi } from "@/lib/store";
import { choose, fakeApi, renderApp, signedIn, thread } from "@/test/fake-api";

const account = {
  "GET /v1/auth/devices": [],
  "GET /v1/auth/keys": [],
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
  await choose("Settings section", "Devices");
  await waitFor(() => expect(router.state.location.pathname).toBe("/settings/devices"));
  expect(await screen.findByRole("heading", { name: "Approve a device" })).toBeInTheDocument();
});

test("settings has a section nav, for you and for the org", async () => {
  fakeApi({ ...signedIn, ...account });
  const { router } = renderApp("/settings");
  const nav = await screen.findByRole("navigation", { name: "Settings sections" });
  for (const name of ["Account", "Devices", "API keys", "Interface", "Members", "Inference"])
    expect(within(nav).getByRole("link", { name })).toBeInTheDocument();
  expect(within(nav).getByRole("link", { name: "Account" })).toHaveAttribute("aria-current", "page");
  fireEvent.click(within(nav).getByRole("link", { name: "Devices" }));
  await waitFor(() => expect(router.state.location.pathname).toBe("/settings/devices"));
  expect(await screen.findByRole("heading", { name: "Approve a device" })).toBeInTheDocument();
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

test("API keys: made here, only the public key sent, shown once, revoked", async () => {
  type Key = Record<string, unknown>;
  let keys: Key[] = [];
  const endpointId = "ab".repeat(32);
  const made: Key = {
    id: "k1",
    name: "ci",
    endpoint_id: endpointId,
    projects: ["p1"],
    scopes: ["read"],
    created_at: "2026-01-01T00:00:00Z",
    expires_at: "2030-01-01T00:00:00Z",
    last_used_at: null,
  };
  const publicKey = {};
  const privateKey = {};
  const subtle = {
    generateKey: vi.fn(async () => ({ publicKey, privateKey })),
    exportKey: vi.fn(async (format: string) =>
      format === "raw" ? new Uint8Array(32).fill(0xab).buffer : new Uint8Array(48).fill(7).buffer,
    ),
  };
  vi.stubGlobal("crypto", { subtle });
  const api = fakeApi({
    ...signedIn,
    ...account,
    "GET /v1/auth/keys": () => keys,
    "POST /v1/auth/keys": () => {
      keys = [made];
      return made;
    },
    "DELETE /v1/auth/keys/:id": () => {
      keys = [];
      return undefined;
    },
  });
  renderApp("/settings/keys");
  expect(await screen.findByText("No API keys.")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: /New key/ }));
  fireEvent.change(await screen.findByRole("textbox", { name: "Key name" }), { target: { value: "ci" } });
  await choose("Expires in", "7 days");
  await choose("Key project", "api-server");
  fireEvent.click(screen.getByRole("switch", { name: "Read-only" }));
  fireEvent.click(screen.getByRole("button", { name: "Create key" }));
  // The seed (32 bytes of 7) becomes the secret here; only the public key is sent.
  const secret = `anastro_sk_${"a4dqobyha4dqobyha4dqobyha4dqobyha4dqobyha4dqobyha4dq"}`;
  expect(await screen.findByTestId("new-key")).toHaveTextContent(secret);
  expect(screen.getByText(/won't be shown again/)).toBeInTheDocument();
  const body = api.find("POST", "/v1/auth/keys")[0].body;
  expect(body).toEqual({
    name: "ci",
    endpoint_id: endpointId,
    ttl_seconds: 7 * 86_400,
    scopes: ["read"],
    projects: ["p1"],
  });
  expect(JSON.stringify(body)).not.toContain(secret.slice(11, 30));
  const row = await screen.findByTestId("key-ci");
  expect(row).toHaveTextContent(endpointId.slice(0, 10));
  expect(row).toHaveTextContent("api-server");
  fireEvent.click(within(row).getByRole("button", { name: "Revoke" }));
  fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Revoke" }));
  await waitFor(() => expect(screen.queryByTestId("new-key")).toBeNull());
  expect(api.find("DELETE", "/v1/auth/keys/k1")).toHaveLength(1);
  expect(await screen.findByText("No API keys.")).toBeInTheDocument();
  vi.unstubAllGlobals();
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
