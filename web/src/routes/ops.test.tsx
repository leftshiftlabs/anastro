import { screen, within } from "@testing-library/react";
import { expect, test } from "vitest";
import type { Host } from "@/api/types";
import { fakeApi, problem, renderApp, signedIn } from "@/test/fake-api";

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
