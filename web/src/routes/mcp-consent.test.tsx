import { fireEvent, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";
import { fakeApi, me, renderApp, signedIn } from "@/test/fake-api";
afterEach(() => vi.unstubAllGlobals());

test("MCP consent discloses the client destination and grants only selected projects and tools", async () => {
  const fake = fakeApi({
    ...signedIn,
    "GET /v1/mcp/consent/:id": {
      id: "request-1",
      client_name: "External client",
      redirect_uri: "https://client.example/callback",
      scopes: ["get_project", "create_thread"],
    },
    "POST /v1/mcp/consent/:id": () =>
      new Response(JSON.stringify({ detail: "test response", status: 409 }), {
        status: 409,
        headers: { "content-type": "application/problem+json" },
      }),
  });
  renderApp("/mcp/consent?request=request-1");
  expect(await screen.findByText("External client")).toBeInTheDocument();
  expect(
    screen.getByText(/Returns to https:\/\/client.example\/callback/),
  ).toBeInTheDocument();
  expect(
    screen.getByRole("button", { name: "Allow selected access" }),
  ).toBeDisabled();
  fireEvent.click(screen.getByRole("checkbox", { name: "ios-app" }));
  fireEvent.click(screen.getByRole("checkbox", { name: "create_thread" }));
  fireEvent.click(
    screen.getByRole("button", { name: "Allow selected access" }),
  );
  await waitFor(() =>
    expect(fake.find("POST", "/v1/mcp/consent/request-1")).toHaveLength(1),
  );
  expect(fake.find("POST", "/v1/mcp/consent/request-1")[0]?.body).toMatchObject(
    { approve: true, scopes: ["get_project"] },
  );
  expect(
    (
      fake.find("POST", "/v1/mcp/consent/request-1")[0]?.body as {
        projects: string[];
      }
    ).projects,
  ).toHaveLength(1);
  expect(fake.find("GET", "/v1/mcp/consent/request-1")[0]?.headers.get("x-anastro-account-binding")).toBe(
    me.device,
  );
  expect(fake.find("POST", "/v1/mcp/consent/request-1")[0]?.headers.get("x-anastro-account-binding")).toBe(
    me.device,
  );
});
