import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";
import { StatusBadge } from "./status-badge";

afterEach(() => vi.unstubAllGlobals());

test("shows health and version from apid", async () => {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (req: Request) => {
      const path = new URL(req.url).pathname;
      const body = path === "/healthz" ? { status: "ok", database: "ok" } : { version: "0.1.0", git_sha: null };
      return new Response(JSON.stringify(body), { headers: { "content-type": "application/json" } });
    }),
  );
  render(
    <QueryClientProvider client={new QueryClient()}>
      <StatusBadge />
    </QueryClientProvider>,
  );
  expect(await screen.findByText("apid ok · db ok")).toBeInTheDocument();
  expect(await screen.findByText("v0.1.0")).toBeInTheDocument();
});
