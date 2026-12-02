import { fireEvent, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import type { InferenceAccount } from "@/api/types";
import { FakeEventSource, fakeApi, problem, renderApp, signedIn, thread } from "@/test/fake-api";

beforeEach(() => {
  FakeEventSource.instances = [];
  vi.stubGlobal("EventSource", FakeEventSource);
});

const entries = { entries: [], next_before: null };
const reset = new Date(Date.now() + 3_600_000).toISOString();
const limit = { id: "limit-1", reset_at: reset, auto_resume: false, account: "a1" };

function account(available: number): InferenceAccount {
  return {
    id: "a1",
    org: "o2",
    kind: "claude-code",
    label: "My Claude",
    status: "limited",
    limits: {},
    credential_version: 1,
    default: true,
    linked_at: "2026-01-01T00:00:00Z",
    usage: {
      windows: [{ id: "five_hour", kind: "session", label: "5-hour", used_percent: 100, resets_at: reset }],
      probe: "ok",
      reset_credits: available ? { available, next: "c1", options: [] } : null,
    },
  };
}

test("a limit with reset credits offers using one, and the thread is asked for again", async () => {
  let paused = true;
  const api = fakeApi({
    ...signedIn,
    "GET /v1/threads/:id": () => thread({ status: "failed", usage_limit: paused ? limit : null }, { run_failure: "model_error" }),
    "GET /v1/threads/:id/entries": entries,
    "GET /v1/inference/accounts/:id": account(2),
    "POST /v1/inference/accounts/:id/reset": () => {
      paused = false;
      return { outcome: "reset", account: { ...account(1), status: "active" } };
    },
  });
  renderApp("/projects/p1/threads/t1");
  fireEvent.click(await screen.findByRole("button", { name: "Use a reset (2 left)" }));
  fireEvent.click(await screen.findByRole("button", { name: "Use reset" }));
  await waitFor(() => expect(api.find("POST", "/v1/inference/accounts/a1/reset")).toHaveLength(1));
  expect(api.find("POST", "/v1/inference/accounts/a1/reset")[0].body).toEqual({});
  expect(await screen.findByText("Limits refilled. Threads it paused resume.")).toBeInTheDocument();
  await waitFor(() => expect(screen.queryByText("Usage limit reached")).toBeNull());
});

test("without reset credits there's no reset to use", async () => {
  const api = fakeApi({
    ...signedIn,
    "GET /v1/threads/:id": () => thread({ status: "failed", usage_limit: limit }, { run_failure: "model_error" }),
    "GET /v1/threads/:id/entries": entries,
    "GET /v1/inference/accounts/:id": account(0),
  });
  renderApp("/projects/p1/threads/t1");
  expect(await screen.findByRole("button", { name: "Resume at reset" })).toBeInTheDocument();
  await waitFor(() => expect(api.find("GET", "/v1/inference/accounts/a1")).toHaveLength(1));
  expect(screen.queryByRole("button", { name: /Use a reset/ })).toBeNull();
});

test("a member who can't spend the credit is told why", async () => {
  fakeApi({
    ...signedIn,
    "GET /v1/threads/:id": () => thread({ status: "failed", usage_limit: limit }, { run_failure: "model_error" }),
    "GET /v1/threads/:id/entries": entries,
    "GET /v1/inference/accounts/:id": account(1),
    "POST /v1/inference/accounts/:id/reset": () => problem(403, "only the org's owners and admins can redeem resets"),
  });
  renderApp("/projects/p1/threads/t1");
  fireEvent.click(await screen.findByRole("button", { name: "Use a reset (1 left)" }));
  fireEvent.click(await screen.findByRole("button", { name: "Use reset" }));
  expect(await screen.findByText("Using a reset: only the org's owners and admins can redeem resets")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Resume at reset" })).toBeInTheDocument();
});
