import { screen, within } from "@testing-library/react";
import { expect, test } from "vitest";
import type { Host } from "@/api/types";
import { choose, fakeApi, me, problem, renderApp, signedIn } from "@/test/fake-api";

const GIB = 2 ** 30;

function host(over: Partial<Host> = {}): Host {
  return {
    id: "h1",
    node: "cp1",
    endpoint_id: "aaaaaaaaaaaaaaaaaaaa",
    state: "ready",
    cordoned: false,
    taints: [],
    converged: true,
    allocated: { cpus: 2, memory_bytes: 4 * GIB, disk_bytes: 20 * GIB },
    free: { cpus: 6, memory_bytes: 12 * GIB, disk_bytes: 100 * GIB },
    machines: 1,
    last_heartbeat: new Date().toISOString(),
    registered_at: "2026-01-01T00:00:00Z",
    ...over,
  };
}

const node = (name: string) => ({ name, endpoint_id: `${name}-endpoint-id-xxxx`, registered_at: "2026-01-01T00:00:00Z" });

test("lists workers with state, capacity and taints, and which control-plane nodes run machines", async () => {
  fakeApi({
    ...signedIn,
    "GET /v1/hosts": [
      host(),
      host({ id: "h2", node: "w1", converged: false, state: "unreachable", cordoned: true, taints: ["draining:NoSchedule"], machines: 0 }),
    ],
    "GET /v1/cluster/nodes": [node("cp1"), node("cp2")],
  });
  renderApp("/fleet");
  const cp1 = await screen.findByTestId("host-cp1");
  expect(cp1).toHaveTextContent("converged");
  expect(cp1).toHaveTextContent("2 of 8");
  expect(within(cp1).getByRole("meter", { name: "cp1 CPU" })).toHaveAttribute("aria-valuenow", "25");
  const w1 = screen.getByTestId("host-w1");
  expect(w1).toHaveTextContent("unreachable");
  expect(w1).toHaveTextContent("cordoned");
  expect(w1).toHaveTextContent("draining:NoSchedule");
  expect(screen.getByText("1 of 2")).toBeInTheDocument();
  expect(await screen.findByTestId("node-cp1")).toHaveTextContent("Converged: runs machines");
  expect(screen.getByTestId("node-cp2")).toHaveTextContent("Control plane only");
});

test("shows each node's release and names the nodes that differ", async () => {
  const hardware = (image_version: string, git_sha: string) =>
    ({ cpu: "", memory: "", disks: [], health: "ok", image_version, git_sha }) as Host["hardware"];
  const at = (name: string, image_version: string, git_sha: string) => ({ ...node(name), image_version, git_sha });
  fakeApi({
    ...signedIn,
    "GET /v1/hosts": [host({ hardware: hardware("27", "efb90e2c9844400664cbe2879d48659b76a2e8c4") })],
    "GET /v1/cluster/nodes": [at("cp1", "27", "efb90e2c98"), at("cp2", "26", "1d0f7e926f")],
  });
  renderApp("/fleet");
  expect(await screen.findByTestId("host-cp1")).toHaveTextContent("Release 27 · efb90e2c");
  expect(await screen.findByTestId("node-cp2")).toHaveTextContent("Release 26 · 1d0f7e92");
  expect(screen.getByTestId("fleet-release")).toHaveTextContent(
    "Nodes run different versions: Release 27 · efb90e2c on cp1; Release 26 · 1d0f7e92 on cp2",
  );
});

test("says when every node runs the same release", async () => {
  fakeApi({
    ...signedIn,
    "GET /v1/hosts": [],
    "GET /v1/cluster/nodes": [{ ...node("cp1"), image_version: "27", git_sha: "efb90e2c98" }, { ...node("cp2"), image_version: "27", git_sha: "efb90e2c98" }],
  });
  renderApp("/fleet");
  expect(await screen.findByTestId("fleet-release")).toHaveTextContent("Every node runs Release 27 · efb90e2c");
});

test("a cluster with no workers says machines need the worker role", async () => {
  fakeApi({ ...signedIn, "GET /v1/hosts": [], "GET /v1/cluster/nodes": [node("cp1")] });
  renderApp("/fleet");
  const notice = await screen.findByTestId("placement");
  expect(notice).toHaveTextContent("This cluster has no worker nodes");
  expect(notice).toHaveTextContent('roles = ["controlplane", "worker"]');
  expect(await screen.findByTestId("node-cp1")).toHaveTextContent("Control plane only");
});

test("without cluster:viewer it says so", async () => {
  fakeApi({ ...signedIn, "GET /v1/hosts": () => problem(403, "forbidden") });
  renderApp("/fleet");
  expect(await screen.findByText("Fleet needs the cluster:viewer role.")).toBeInTheDocument();
});

test("worker removal requires an admin, a cordon and the node name, then reports safety refusals", async () => {
  const user = (await import("@testing-library/user-event")).default.setup();
  const mock = fakeApi({
    ...signedIn,
    "GET /v1/hosts": [host({ cordoned: true })],
    "GET /v1/cluster/nodes": [],
    "DELETE /v1/hosts/h1": () => problem(409, "live filesystem leases remain"),
  });
  renderApp("/fleet");
  await user.click(await screen.findByRole("button", { name: "Remove worker" }));
  const confirm = screen.getByRole("button", { name: "Confirm removal" });
  expect(confirm).toBeDisabled();
  await user.type(screen.getByRole("textbox", { name: "Confirm removal of cp1" }), "cp1");
  await user.click(screen.getByRole("checkbox", { name: "Detach checkpointed stopped machines" }));
  await user.click(confirm);
  expect(await screen.findByRole("alert")).toHaveTextContent("live filesystem leases remain");
  expect(mock.find("DELETE", "/v1/hosts/h1")[0].body).toEqual({ detach_stopped: true });
});

test("viewers can read backup status and never see worker or backup mutations", async () => {
  const user = (await import("@testing-library/user-event")).default.setup();
  fakeApi({
    ...signedIn,
    "GET /v1/auth/whoami": { kind: "user", id: "u1", name: "viewer", cluster_role: "cluster:viewer" },
    "GET /v1/hosts": [host()], "GET /v1/cluster/nodes": [],
    "GET /v1/operations/backups": { node: "cp1", enabled: false, primary: true, backups: [], store: null, archiver: null, other_database: false },
    "GET /v1/orgs/o1/audit": [],
  });
  renderApp("/fleet");
  await screen.findByTestId("host-cp1");
  expect(screen.queryByRole("button", { name: "Drain" })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Remove worker" })).not.toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: "Backups" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("BackupsDisabled");
  expect(screen.queryByRole("button", { name: "Back up now" })).not.toBeInTheDocument();
  // An org owner without cluster:admin sees their org's audit, and no cluster scope.
  await user.click(screen.getByRole("button", { name: "Audit" }));
  expect(await screen.findByText("No matching events.")).toBeInTheDocument();
  expect(screen.queryByRole("combobox", { name: "Scope" })).not.toBeInTheDocument();
});

test("operators test real stores, request GC and see upgrade progress", async () => {
  const user = (await import("@testing-library/user-event")).default.setup();
  const mock = fakeApi({
    ...signedIn,
    "GET /v1/hosts": [], "GET /v1/cluster/nodes": [],
    "GET /v1/operations/stores": [{ name: "workspaces", provider: "s3", read_only: false, workspaces: true, backups: false }],
    "GET /v1/fs/status": { last_gc_at: null, last_gc: null, restore_target: null, reindex_since: null },
    "POST /v1/fs/gc": { gc_requested_at: new Date().toISOString() },
    "POST /v1/operations/stores/workspaces/test": { node: "cp1", store: "workspaces", checks: [{ name: "range-get", ok: true }] },
    "GET /v1/operations/version": { node: "cp1", version: "0.1", image_version: "2", boot_complete: true, boot_blessed: false },
    "GET /v1/operations/postgres": { active: 17, from: 17, to: 18, phase: "replicating", tables: 10, tables_ready: 8, lag_bytes: 1024, differing: ["core.events"] },
  });
  renderApp("/fleet");
  await user.click(await screen.findByRole("button", { name: "Storage" }));
  await user.click(await screen.findByRole("button", { name: "Test workspaces" }));
  expect(await screen.findByRole("status")).toHaveTextContent("range-get: passed");
  await user.click(screen.getByRole("button", { name: "Run GC" }));
  expect(mock.find("POST", "/v1/fs/gc")).toHaveLength(1);
  await user.click(screen.getByRole("button", { name: "Upgrades" }));
  expect(await screen.findByText("Postgres 17")).toBeInTheDocument();
  expect(screen.getByText("8 of 10 tables ready")).toBeInTheDocument();
  expect(screen.getByText(/waiting for the boot to be blessed/)).toBeInTheDocument();
});

test("admins browse the org's and the cluster's audit, filtered, with who each acted for", async () => {
  const user = (await import("@testing-library/user-event")).default.setup();
  const now = new Date().toISOString();
  const mock = fakeApi({
    ...signedIn, "GET /v1/hosts": [], "GET /v1/cluster/nodes": [],
    "GET /v1/orgs/o1/audit": [
      { id: 43, type: "audit.request", subject: "thread:t1", created_at: now, payload: { action: "send_message", decision: "allow", credential: "thread_token", acting_as: "u1aaaaaa-0000-0000-0000-000000000000", thread: "t1", project: "p1", resource: "project:p1", request_id: "req-1" } },
      { id: 42, type: "audit.request", subject: "user:u1", created_at: now, payload: { action: "create_thread", decision: "deny", credential: "device_key", acting_as: "u1aaaaaa-0000-0000-0000-000000000000", via: "mcp", project: "p1", request_id: "req-2" } },
    ],
    "GET /v1/cluster/audit": [{ id: 7, type: "host.removed", subject: "host:h1", payload: { by: "user:u1" }, created_at: now }],
  });
  renderApp("/fleet");
  await user.click(await screen.findByRole("button", { name: "Audit" }));
  const thread = await screen.findByTestId("audit-43");
  expect(thread).toHaveTextContent("send_message");
  expect(thread).toHaveTextContent("Thread");
  expect(thread).toHaveTextContent("user:u1aaaaaa…");
  expect(within(thread).getByRole("link", { name: /thread t1/ })).toHaveAttribute("href", "/projects/p1/threads/t1");
  const mcp = screen.getByTestId("audit-42");
  expect(mcp).toHaveTextContent("via mcp");
  expect(mcp).toHaveTextContent("Denied");

  await user.type(screen.getByRole("textbox", { name: "Acting as" }), "u1");
  await choose("Decision", "Denied");
  const last = mock.find("GET", "/v1/orgs/o1/audit").at(-1)?.query;
  expect(last?.get("acting_as")).toBe("u1");
  expect(last?.get("decision")).toBe("deny");

  await choose("Scope", "Whole cluster");
  expect(await screen.findByText("host.removed")).toBeInTheDocument();
  expect(mock.find("GET", "/v1/cluster/audit").at(-1)?.query.get("decision")).toBe("deny");
});

test("cluster admins disable, enable and set the cluster roles of users", async () => {
  const user = (await import("@testing-library/user-event")).default.setup();
  const at = "2026-01-01T00:00:00Z";
  const person = (id: string, name: string, cluster_role: string | null, disabled_at: string | null = null) =>
    ({ id, name, email: `${name}@example.com`, cluster_role, disabled_at, created_at: at });
  const mock = fakeApi({
    ...signedIn, "GET /v1/hosts": [], "GET /v1/cluster/nodes": [],
    "GET /v1/cluster/users": [
      person(me.id, "frank", "cluster:admin"),
      person("u2", "bob", null),
      person("u3", "carol", "cluster:viewer", at),
    ],
    "POST /v1/cluster/users/:user/disable": person("u2", "bob", null, at),
    "POST /v1/cluster/users/:user/enable": person("u3", "carol", "cluster:viewer"),
    "PUT /v1/cluster/users/:user/cluster-role": problem(409, "that would leave the cluster without an enabled cluster admin"),
  });
  renderApp("/fleet");
  await user.click(await screen.findByRole("button", { name: "Users" }));
  const frank = await screen.findByTestId("user-frank");
  expect(frank).toHaveTextContent("you");
  expect(within(frank).queryByRole("button", { name: "Disable" })).not.toBeInTheDocument();
  expect(screen.getByTestId("user-carol")).toHaveTextContent("Disabled");

  await user.click(within(screen.getByTestId("user-bob")).getByRole("button", { name: "Disable" }));
  expect(mock.find("POST", "/v1/cluster/users/u2/disable")).toHaveLength(1);
  await user.click(within(screen.getByTestId("user-carol")).getByRole("button", { name: "Enable" }));
  expect(mock.find("POST", "/v1/cluster/users/u3/enable")).toHaveLength(1);

  await choose("Cluster role of frank", "No cluster role");
  expect(mock.find("PUT", `/v1/cluster/users/${me.id}/cluster-role`)[0].body).toEqual({ cluster_role: null });
  expect(await within(screen.getByTestId("user-frank")).findByRole("alert")).toHaveTextContent("without an enabled cluster admin");
});

test("users need the cluster:admin role", async () => {
  const user = (await import("@testing-library/user-event")).default.setup();
  const mock = fakeApi({
    ...signedIn,
    "GET /v1/auth/whoami": { ...me, cluster_role: "cluster:operator" },
    "GET /v1/hosts": [], "GET /v1/cluster/nodes": [],
  });
  renderApp("/fleet");
  await user.click(await screen.findByRole("button", { name: "Users" }));
  expect(await screen.findByText("Users needs the cluster:admin role.")).toBeInTheDocument();
  expect(mock.find("GET", "/v1/cluster/users")).toHaveLength(0);
});
