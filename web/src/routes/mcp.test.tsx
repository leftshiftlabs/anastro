import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";
import type { McpServer } from "@/api/types";
import { mcpTool } from "@/lib/mcp";
import { useUi } from "@/lib/store";
import { fakeApi, ios, problem, renderApp, signedIn } from "@/test/fake-api";

afterEach(() => vi.unstubAllGlobals());

function server(over: Partial<McpServer> = {}): McpServer {
  return {
    id: "s1",
    org: "o2",
    name: "linear",
    url: "https://mcp.linear.app/mcp",
    auth: "oauth",
    projects: [],
    status: "not_connected",
    created_at: "2026-01-01T00:00:00Z",
    ...over,
  };
}

const tools = [
  {
    name: "mcp__linear__create_issue",
    server: "linear",
    tool: "create_issue",
    description: "Create an issue.",
    input_schema: { type: "object" },
  },
];

test("lists the org's servers with your status on each, and their tools", async () => {
  useUi.setState({ org: "o2" });
  const api = fakeApi({
    ...signedIn,
    "GET /v1/orgs/:org/mcp-servers": [
      server(),
      server({
        id: "s2",
        name: "sentry",
        status: "connected",
        connected_at: "2026-01-02T00:00:00Z",
        server_name: "Sentry",
      }),
      server({
        id: "s3",
        name: "docs",
        auth: "none",
        status: "ready",
        projects: [ios.id],
      }),
      server({
        id: "s4",
        name: "gh",
        status: "needs_auth",
        status_detail: "invalid_grant",
      }),
    ],
    "GET /v1/mcp-servers/s2/tools": tools,
    "GET /v1/mcp-servers/s3/tools": () =>
      problem(502, "docs: couldn't reach the server"),
  });
  renderApp("/settings/mcp");
  const linear = await screen.findByTestId("mcp-linear");
  expect(linear).toHaveTextContent("Not connected");
  expect(linear).toHaveTextContent("OAuth, per user · every project");
  expect(
    within(linear).getByRole("button", { name: "Connect" }),
  ).toBeInTheDocument();
  expect(
    within(linear).queryByRole("button", { name: "Disconnect" }),
  ).toBeNull();

  const sentry = screen.getByTestId("mcp-sentry");
  expect(sentry).toHaveTextContent("Connected");
  expect(
    within(sentry).getByRole("button", { name: "Reconnect" }),
  ).toBeInTheDocument();
  fireEvent.click(
    await within(sentry).findByRole("button", { name: "Tools (1)" }),
  );
  expect(
    within(sentry).getByRole("list", { name: "sentry tools" }),
  ).toHaveTextContent("create_issue · Create an issue.");

  const docs = screen.getByTestId("mcp-docs");
  expect(docs).toHaveTextContent("for ios-app");
  expect(await within(docs).findByText("Error")).toBeInTheDocument();
  expect(docs).toHaveTextContent("couldn't reach the server");
  expect(within(docs).queryByRole("button", { name: "Connect" })).toBeNull();

  const gh = screen.getByTestId("mcp-gh");
  expect(gh).toHaveTextContent("Needs authorization");
  expect(gh).toHaveTextContent("invalid_grant");
  expect(api.calls.some((c) => c.path === "/v1/orgs/o2/mcp-servers")).toBe(
    true,
  );
});

test("connecting goes to the authorization server, and says how it went on return", async () => {
  useUi.setState({ org: "o2" });
  const assign = vi.fn();
  vi.stubGlobal("location", {
    ...window.location,
    assign,
    origin: window.location.origin,
  });
  const api = fakeApi({
    ...signedIn,
    "GET /v1/orgs/:org/mcp-servers": [server()],
    "POST /v1/mcp-servers/s1/connect": {
      authorization_url: "https://linear.app/oauth/authorize?state=x",
      redirect_uri: "http://localhost/v1/mcp/oauth/callback",
    },
  });
  renderApp("/settings/mcp?mcp_error=that+authorization+expired");
  expect(
    await screen.findByText(
      /Connecting didn't finish: that authorization expired/,
    ),
  ).toBeInTheDocument();
  fireEvent.click(await screen.findByRole("button", { name: "Connect" }));
  await waitFor(() =>
    expect(assign).toHaveBeenCalledWith(
      "https://linear.app/oauth/authorize?state=x",
    ),
  );
  expect(api.find("POST", "/v1/mcp-servers/s1/connect")[0]?.body).toEqual({
    return_to: "/settings/mcp",
  });
});

test("an admin adds a server: checked first, then named", async () => {
  useUi.setState({ org: "o2" });
  const api = fakeApi({
    ...signedIn,
    "GET /v1/orgs/:org/mcp-servers": [],
    "POST /v1/orgs/:org/mcp-servers/probe": {
      reachable: false,
      auth_required: true,
      oauth: true,
      registration: true,
      issuer: "https://linear.app",
      suggested_name: "linear",
      suggested_auth: "oauth",
    },
    "POST /v1/orgs/:org/mcp-servers": () => server(),
  });
  renderApp("/settings/mcp");
  fireEvent.click(await screen.findByRole("button", { name: /Add server/ }));
  fireEvent.change(screen.getByRole("textbox", { name: "URL" }), {
    target: { value: "https://mcp.linear.app/mcp" },
  });
  fireEvent.click(screen.getByRole("button", { name: "Check" }));
  expect(
    await screen.findByText(
      /It asks for authorization, from https:\/\/linear.app/,
    ),
  ).toBeInTheDocument();
  expect(screen.getByRole("textbox", { name: "Name" })).toHaveValue("linear");
  fireEvent.click(screen.getByRole("checkbox", { name: "ios-app" }));
  fireEvent.click(screen.getByRole("button", { name: "Add server" }));
  await waitFor(() =>
    expect(api.find("POST", "/v1/orgs/o2/mcp-servers")).toHaveLength(1),
  );
  expect(api.find("POST", "/v1/orgs/o2/mcp-servers")[0]?.body).toEqual({
    name: "linear",
    url: "https://mcp.linear.app/mcp",
    auth: "oauth",
    projects: [ios.id],
  });
});

test("names MCP tools by server and tool", () => {
  expect(mcpTool("mcp__linear__create_issue")).toEqual({
    server: "linear",
    tool: "create_issue",
  });
  expect(mcpTool("machine_create")).toBeUndefined();
});

test("edits a server in place without reading back its stored credentials", async () => {
  useUi.setState({ org: "o2" });
  const api = fakeApi({
    ...signedIn,
    "GET /v1/orgs/:org/mcp-servers": [
      server({ auth: "header", status: "ready" }),
    ],
    "GET /v1/mcp-servers/:id/tools": tools,
    "PATCH /v1/mcp-servers/:id": () =>
      server({ name: "renamed", auth: "header", status: "ready" }),
  });
  renderApp("/settings/mcp");
  fireEvent.click(await screen.findByRole("button", { name: "Edit" }));
  expect(screen.getByRole("textbox", { name: "URL" })).toHaveValue(
    "https://mcp.linear.app/mcp",
  );
  fireEvent.change(screen.getByRole("textbox", { name: "Name" }), {
    target: { value: "renamed" },
  });
  fireEvent.click(screen.getByRole("button", { name: "Save changes" }));
  await waitFor(() =>
    expect(api.find("PATCH", "/v1/mcp-servers/s1")).toHaveLength(1),
  );
  expect(api.find("PATCH", "/v1/mcp-servers/s1")[0]?.body).toEqual({
    name: "renamed",
    url: "https://mcp.linear.app/mcp",
    auth: "header",
    projects: [],
  });
  expect(api.find("POST", "/v1/orgs/o2/mcp-servers")).toHaveLength(0);
});

test("connects a per-user header and browses resources as that person", async () => {
  useUi.setState({ org: "o2" });
  const api = fakeApi({
    ...signedIn,
    "GET /v1/orgs/:org/mcp-servers": [
      server({ auth: "user_header", status: "ready" }),
    ],
    "GET /v1/mcp-servers/:id/tools": tools,
    "PUT /v1/mcp-servers/:id/connection": () => undefined,
    "POST /v1/mcp-servers/:id/catalog": ({ body }: { body: unknown }) =>
      (body as { method: string }).method === "resources/list"
        ? { resources: [{ name: "Notice", uri: "opaque://notice" }] }
        : { contents: [{ text: "Remote content" }] },
  });
  renderApp("/settings/mcp");
  fireEvent.click(
    await screen.findByRole("button", { name: "Change credential" }),
  );
  fireEvent.change(screen.getByLabelText("Your header value"), {
    target: { value: "Bearer personal" },
  });
  fireEvent.click(screen.getByRole("button", { name: "Connect" }));
  await waitFor(() =>
    expect(api.find("PUT", "/v1/mcp-servers/s1/connection")).toHaveLength(1),
  );
  expect(api.find("PUT", "/v1/mcp-servers/s1/connection")[0]?.body).toEqual({
    name: "Authorization",
    value: "Bearer personal",
  });
  fireEvent.click(screen.getByRole("button", { name: /Tools/ }));
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  fireEvent.click(await screen.findByRole("button", { name: "Read Notice" }));
  expect(await screen.findByText(/Remote content/)).toBeInTheDocument();
  expect(api.find("POST", "/v1/mcp-servers/s1/catalog")[1]?.body).toMatchObject(
    { method: "resources/read", params: { uri: "opaque://notice" } },
  );
});

test("an app back from the tunnel's redirect store claims the connection it started", async () => {
  useUi.setState({ org: "o2" });
  sessionStorage.setItem("anastro.connector.pending", JSON.stringify({ state: "st", claim: "k" }));
  const fake = fakeApi({
    ...signedIn,
    "GET /v1/orgs/:org/mcp-servers": [server({ status: "connected" })],
    "GET /v1/mcp-servers/s1/tools": tools,
    "POST /v1/mcp/oauth/claim": { server: "linear" },
  });
  renderApp("/settings/mcp?redirect_state=st&redirect_verifier=7K2Q-M9XD");
  expect(await screen.findByText(/Connected linear/)).toBeInTheDocument();
  expect(fake.find("POST", "/v1/mcp/oauth/claim")[0]!.body).toEqual({ state: "st", claim: "k", verifier: "7K2Q-M9XD" });
});

test("a return this app didn't start claims nothing", async () => {
  useUi.setState({ org: "o2" });
  const fake = fakeApi({
    ...signedIn,
    "GET /v1/orgs/:org/mcp-servers": [server()],
  });
  renderApp("/settings/mcp?redirect_state=other");
  expect(await screen.findByText(/didn't start that connection/)).toBeInTheDocument();
  expect(fake.find("POST", "/v1/mcp/oauth/claim")).toHaveLength(0);
});
