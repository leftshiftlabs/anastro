import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";
import { fakeApi } from "@/test/fake-api";
import { McpInteractions } from "./mcp-interactions";
afterEach(() => vi.unstubAllGlobals());

test("identifies the requesting server and requires an explicit human elicitation response", async () => {
  const fake = fakeApi({
    "GET /v1/threads/:id/mcp/status": [],
    "GET /v1/threads/:id/mcp/interactions": [
      {
        id: "request",
        server: "helpdesk",
        method: "elicitation/create",
        params: {
          message: "Choose a name",
          requestedSchema: {
            type: "object",
            properties: { name: { type: "string" } },
          },
        },
      },
    ],
    "POST /v1/threads/:id/mcp/interactions/:interaction": () => undefined,
  });
  render(
    <QueryClientProvider
      client={
        new QueryClient({ defaultOptions: { queries: { retry: false } } })
      }
    >
      <McpInteractions thread="t1" />
    </QueryClientProvider>,
  );
  expect(
    await screen.findByText("helpdesk requests information"),
  ).toBeInTheDocument();
  expect(
    fake.find("POST", "/v1/threads/t1/mcp/interactions/request"),
  ).toHaveLength(0);
  fireEvent.change(screen.getByLabelText("name"), {
    target: { value: "Alice" },
  });
  fireEvent.click(screen.getByRole("button", { name: "Send" }));
  await waitFor(() =>
    expect(
      fake.find("POST", "/v1/threads/t1/mcp/interactions/request"),
    ).toHaveLength(1),
  );
  expect(
    fake.find("POST", "/v1/threads/t1/mcp/interactions/request")[0]?.body,
  ).toEqual({ action: "accept", content: { name: "Alice" } });
});
test("sampling output is reviewed before it is shared", async () => {
  const fake = fakeApi({
    "GET /v1/threads/:id/mcp/status": [],
    "GET /v1/threads/:id/mcp/interactions": [
      {
        id: "review",
        server: "helpdesk",
        method: "sampling/review",
        params: { content: { type: "text", text: "Generated" }, model: "test" },
      },
    ],
    "POST /v1/threads/:id/mcp/interactions/:interaction": () => undefined,
  });
  render(
    <QueryClientProvider
      client={
        new QueryClient({ defaultOptions: { queries: { retry: false } } })
      }
    >
      <McpInteractions thread="t1" />
    </QueryClientProvider>,
  );
  const output = await screen.findByLabelText("Response to share");
  fireEvent.change(output, { target: { value: "Edited response" } });
  fireEvent.click(screen.getByRole("button", { name: "Share response" }));
  await waitFor(() =>
    expect(
      fake.find("POST", "/v1/threads/t1/mcp/interactions/review"),
    ).toHaveLength(1),
  );
  expect(
    fake.find("POST", "/v1/threads/t1/mcp/interactions/review")[0]?.body,
  ).toEqual({ action: "accept", content: "Edited response" });
});

test("elicitation distinguishes an empty enum value from an unanswered choice", async () => {
  const fake = fakeApi({
    "GET /v1/threads/:id/mcp/status": [],
    "GET /v1/threads/:id/mcp/interactions": [
      {
        id: "empty",
        server: "helpdesk",
        method: "elicitation/create",
        params: {
          message: "Choose",
          requestedSchema: {
            type: "object",
            properties: {
              choice: {
                type: "string",
                enum: ["", " padded ", "__mcp_unset__"],
              },
            },
            required: ["choice"],
          },
        },
      },
    ],
    "POST /v1/threads/:id/mcp/interactions/:interaction": () => undefined,
  });
  render(
    <QueryClientProvider
      client={
        new QueryClient({ defaultOptions: { queries: { retry: false } } })
      }
    >
      <McpInteractions thread="t1" />
    </QueryClientProvider>,
  );
  const choice = await screen.findByRole("combobox", { name: "choice" });
  expect(choice).toHaveValue("__mcp_unset___");
  fireEvent.change(choice, { target: { value: "" } });
  fireEvent.click(screen.getByRole("button", { name: "Send" }));
  await waitFor(() =>
    expect(
      fake.find("POST", "/v1/threads/t1/mcp/interactions/empty"),
    ).toHaveLength(1),
  );
  expect(
    fake.find("POST", "/v1/threads/t1/mcp/interactions/empty")[0]?.body,
  ).toEqual({ action: "accept", content: { choice: "" } });
});
