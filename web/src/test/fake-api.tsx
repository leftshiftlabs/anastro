import { QueryClientProvider } from "@tanstack/react-query";
import { RouterProvider, createMemoryHistory } from "@tanstack/react-router";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { StrictMode } from "react";
import { vi } from "vitest";
import type { Machine, Org, Project, ThreadDetail } from "@/api/types";
import { createApp } from "@/router";
import { TEST_ACCOUNT_BINDING, TEST_ACCOUNT_ID } from "@/test/account-fixture";

export type Call = { method: string; path: string; query: URLSearchParams; body: unknown; headers: Headers };
type Reply = unknown | ((call: Call, params: Record<string, string>) => unknown);

/**
 * A stand-in for apid: `"GET /v1/threads/:id"` → a JSON body (or a function
 * of the call), every request recorded. Unknown routes are 404 problems.
 */
export function fakeApi(routes: Record<string, Reply>) {
  const calls: Call[] = [];
  const table = Object.entries(routes).map(([k, reply]) => {
    const [method, pattern] = k.split(" ");
    const names: string[] = [];
    const re = new RegExp(
      `^${pattern.replace(/:(\w+)/g, (_, n: string) => {
        names.push(n);
        return "([^/]+)";
      })}$`,
    );
    return { method, re, names, reply };
  });
  vi.stubGlobal(
    "fetch",
    vi.fn(async (req: Request) => {
      const url = new URL(req.url);
      const text = await req.text();
      const call: Call = {
        method: req.method,
        path: url.pathname,
        query: url.searchParams,
        body: text ? JSON.parse(text) : undefined,
        headers: req.headers,
      };
      calls.push(call);
      for (const r of table) {
        const m = r.method === req.method && url.pathname.match(r.re);
        if (!m) continue;
        const params = Object.fromEntries(r.names.map((n, i) => [n, decodeURIComponent(m[i + 1])]));
        // A promise answers when it settles: a reply still on its way.
        const body = await (typeof r.reply === "function" ? r.reply(call, params) : r.reply);
        if (body instanceof Response) return body;
        return new Response(body === undefined ? null : JSON.stringify(body), {
          status: body === undefined ? 204 : 200,
          headers: { "content-type": "application/json" },
        });
      }
      return new Response(JSON.stringify({ title: "Not Found", status: 404, detail: `no route ${req.method} ${url.pathname}` }), {
        status: 404,
        headers: { "content-type": "application/problem+json" },
      });
    }),
  );
  return {
    calls,
    find: (method: string, path: string) => calls.filter((c) => c.method === method && c.path === path),
  };
}

export function problem(status: number, detail: string, type = "about:blank") {
  return new Response(JSON.stringify({ type, title: "error", status, detail }), {
    status,
    headers: { "content-type": "application/problem+json" },
  });
}

/** An `EventSource` the test drives. The org's live stream (`lib/live.ts`) is in `live`, not `instances`. */
export class FakeEventSource {
  static instances: FakeEventSource[] = [];
  static live: FakeEventSource[] = [];
  listeners = new Map<string, ((e: MessageEvent) => void)[]>();
  closed = false;
  onerror: (() => void) | null = null;
  constructor(readonly url: string) {
    (/^\/v1\/orgs\/[^/]+\/events$/.test(url) ? FakeEventSource.live : FakeEventSource.instances).push(this);
  }
  addEventListener(type: string, fn: (e: MessageEvent) => void) {
    this.listeners.set(type, [...(this.listeners.get(type) ?? []), fn]);
  }
  close() {
    this.closed = true;
  }
  emit(type: string, data: unknown) {
    for (const fn of this.listeners.get(type) ?? []) fn(new MessageEvent(type, { data: JSON.stringify(data) }));
  }
}

export function renderApp(path: string, strict = false) {
  const history = createMemoryHistory({ initialEntries: [path] });
  const { queryClient, router } = createApp(history);
  const app = (
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  );
  const view = render(strict ? <StrictMode>{app}</StrictMode> : app);
  return { ...view, router, queryClient };
}

/** Pick an option of a Base UI select by the select's label. */
export async function choose(name: string, option: string | RegExp) {
  const user = userEvent.setup();
  await user.click(await screen.findByRole("combobox", { name }));
  await user.click(await screen.findByRole("option", { name: option }));
}

// Fixtures, shaped as apid answers.

/** A thread's latest activity: recent, so it isn't settled for being idle. */
const RECENT = new Date().toISOString();

export const me = { kind: "user", id: TEST_ACCOUNT_ID, name: "frank", cluster_role: "cluster:admin", device: TEST_ACCOUNT_BINDING };
export const personal: Org = { id: "o1", name: "frank", personal: true, role: "owner", created_at: "2026-01-01T00:00:00Z" };
export const acme: Org = { id: "o2", name: "acme", personal: false, role: "admin", created_at: "2026-01-01T00:00:00Z" };
export const api: Project = { id: "p1", org_id: "o1", name: "api-server", display_name: "api-server", created_at: "2026-01-01T00:00:00Z" };
export const ios: Project = { id: "p2", org_id: "o2", name: "ios-app", display_name: "ios-app", created_at: "2026-01-01T00:00:00Z" };

export function machine(over: Partial<Machine> = {}): Machine {
  return {
    id: "m1",
    project: "p1",
    name: "auth-repro",
    state: "running",
    desired_state: "running",
    generation: 1,
    host: "h1",
    node: "cp1",
    environment: { kind: "base" },
    resources: { cpus: 2, memory_bytes: 4 * 2 ** 30, disk_bytes: 20 * 2 ** 30 },
    thread: "t1",
    owner: "u1",
    created_by: { kind: "thread", id: "t1" },
    ip: "10.0.0.2",
    error: null,
    last_activity: new Date().toISOString(),
    running_since: new Date(Date.now() - 65 * 60_000).toISOString(),
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:00:00Z",
    ...over,
  };
}

export function thread(over: Partial<ThreadDetail["thread"]> = {}, detail: Partial<ThreadDetail> = {}): ThreadDetail {
  return {
    thread: {
      id: "t1",
      project: "p1",
      title: "Fix flaky auth test",
      acting_as: "u1",
      created_by: "u1",
      access: "supervised",
      model: "gpt-5",
      effort: null,
      fast: false,
      status: "idle",
      forked_from: null,
      forked_at_entry: null,
      created_at: "2026-01-01T00:00:00Z",
      archived_at: null,
      waiting_on: null,
      last_activity_at: RECENT,
      latest_entry: null,
      pinned: false,
      pin_order: null,
      settled_at: null,
      unsettled_at: null,
      snoozed_until: null,
      auto_settle: true,
      unread: false,
      ...over,
    },
    conversation_id: 1,
    pending_approvals: [],
    pending_questions: [],
    branches: [],
    run_failure: null,
    queued: [],
    ...detail,
  };
}

/** The routes every signed-in page loads. */
export const signedIn = {
  "GET /healthz": { status: "ok", database: "ok" },
  "GET /v1/version": { version: "0.1.0", git_sha: null },
  "GET /v1/auth/whoami": me,
  "GET /v1/orgs": [personal, acme],
  "GET /v1/projects": [api, ios],
  "GET /v1/orgs/:org/members": [{ user_id: "u1", name: "frank", role: "owner", created_at: "2026-01-01T00:00:00Z" }],
  "GET /v1/threads": [],
  "GET /v1/machines": [],
};
