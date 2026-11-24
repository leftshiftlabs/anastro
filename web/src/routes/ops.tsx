import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { Server } from "lucide-react";
import { ApiError, api, call, errorMessage } from "@/api/client";
import { hostsQuery, nodesQuery } from "@/api/queries";
import type { Host, NodeInfo } from "@/api/types";
import { Meter, PageBody, PageHeader, Stat } from "@/components/page";
import { PlacementNotice } from "@/components/placement";
import { SettingsRow, SettingsSection } from "@/components/settings-layout";
import { Badge } from "@/components/ui/badge";
import { Rows } from "@/components/ui/skeleton";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { ago, bytes, release } from "@/lib/format";
import { NO_WORKERS } from "@/lib/placement";

import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Audit } from "./audit";
import { Users } from "./users";
import { Backups, Storage, Upgrades, useClusterAccess } from "./operations";

const views = ["Fleet", "Backups", "Upgrades", "Storage", "Users", "Audit"] as const;
export function Fleet() {
  const [view, setView] = useState<typeof views[number]>("Fleet");
  return <>
    <nav aria-label="Operations" className="flex flex-wrap gap-2 px-4 pt-4">{views.map(v => <Button key={v} variant={view === v ? "secondary" : "ghost"} aria-pressed={view === v} onClick={() => setView(v)}>{v}</Button>)}</nav>
    {view === "Fleet" ? <FleetHosts /> : <><PageHeader title={view} /><PageBody width="wide">{view === "Backups" ? <Backups /> : view === "Upgrades" ? <Upgrades /> : view === "Storage" ? <Storage /> : view === "Users" ? <Users /> : <Audit />}</PageBody></>}
  </>;
}

const hostState = { ready: "success", unreachable: "warning", lost: "error" } as const;

/** A host's capacity: what it reported free plus what its machines take. */
const capacity = (h: Host) =>
  h.free
    ? { cpus: h.allocated.cpus + h.free.cpus, memory: h.allocated.memory_bytes + h.free.memory_bytes }
    : h.inventory
      ? { cpus: h.inventory.cpus, memory: h.inventory.memory_bytes }
      : undefined;

/** Each node's release, by node name, from the workers' and control-plane nodes' last reports. */
function releases(hosts: Host[], nodes: NodeInfo[]): Map<string, string> {
  const m = new Map<string, string>();
  for (const n of nodes) m.set(n.name, release(n.image_version, n.git_sha));
  for (const h of hosts) if (h.hardware) m.set(h.node, release(h.hardware.image_version, h.hardware.git_sha));
  return m;
}

/** "Release 27 · efb90e2c" when every node agrees, else which nodes run what. */
function ReleaseSummary({ releases }: { releases: Map<string, string> }) {
  const by = new Map<string, string[]>();
  for (const [node, r] of releases) by.set(r, [...(by.get(r) ?? []), node]);
  if (by.size === 0) return null;
  if (by.size === 1) return <p data-testid="fleet-release" className="px-1 text-sm text-muted-foreground">Every node runs {[...by.keys()][0]}</p>;
  return (
    <p data-testid="fleet-release" role="status" className="px-1 text-sm text-warning-foreground">
      Nodes run different versions: {[...by].map(([r, ns]) => `${r} on ${ns.sort().join(", ")}`).join("; ")}
    </p>
  );
}

/** Ops → Fleet (§15.3): the hosts machines run on, and the control plane. Needs `cluster:viewer`. */
function FleetHosts() {
  const hosts = useQuery(hostsQuery);
  const nodes = useQuery(nodesQuery);
  const list = hosts.data ?? [];
  const ready = list.filter((h) => h.state === "ready");
  const sum = (f: (h: Host) => number) => list.reduce((n, h) => n + f(h), 0);
  const total = list.map(capacity);
  const cpus = total.reduce((n, c) => n + (c?.cpus ?? 0), 0);
  const memory = total.reduce((n, c) => n + (c?.memory ?? 0), 0);
  const versions = releases(list, nodes.data ?? []);

  return (
    <>
      <PageHeader title="Fleet" context={hosts.data && `${list.length} ${list.length === 1 ? "worker" : "workers"}`} />
      <PageBody width="wide">
        {hosts.isPending ? (
          <Rows />
        ) : hosts.isError ? (
          <p className="text-sm text-muted-foreground">
            {hosts.error instanceof ApiError && hosts.error.status === 403
              ? "Fleet needs the cluster:viewer role."
              : errorMessage(hosts.error)}
          </p>
        ) : (
          <>
            <div className="grid grid-cols-2 gap-3 md:grid-cols-4">
              <Stat label="Workers ready" value={`${ready.length} of ${list.length}`} detail={list.length > ready.length ? `${list.length - ready.length} not ready` : undefined} />
              <Stat label="Machines on workers" value={sum((h) => h.machines)} />
              <Stat label="CPUs allocated" value={`${sum((h) => h.allocated.cpus)} of ${cpus}`} />
              <Stat label="Memory allocated" value={`${bytes(sum((h) => h.allocated.memory_bytes))}`} detail={memory ? `of ${bytes(memory)}` : undefined} />
            </div>
            <ReleaseSummary releases={versions} />
            {list.length === 0 ? (
              <PlacementNotice placement={NO_WORKERS} />
            ) : (
              <section aria-label="Workers" className="space-y-2.5">
                <h2 className="px-1 text-base font-semibold">Workers</h2>
                <div className="overflow-hidden rounded-xl border border-border/60 bg-card/40 shadow-xs/5">
                  <Table>
                    <TableHeader>
                      <TableRow className="hover:bg-transparent">
                        {["Node", "State", "Version", "Machines", "CPU", "Memory", "Taints", "Last heartbeat", "Actions"].map((h) => (
                          <TableHead key={h} className="h-9 text-xs font-medium text-muted-foreground first:ps-4 last:pe-4">
                            {h}
                          </TableHead>
                        ))}
                      </TableRow>
                    </TableHeader>
                    <TableBody>
                      {list.map((h) => (
                        <HostRow key={h.id} host={h} />
                      ))}
                    </TableBody>
                  </Table>
                </div>
              </section>
            )}
          </>
        )}
        {nodes.data && nodes.data.length > 0 && (
          <SettingsSection
            title="Control-plane nodes"
            icon={<Server className="size-4 text-muted-foreground" />}
            description="They run the API, scheduler and database. Only those with the worker role too run machines."
          >
            {nodes.data.map((n) => {
                const host = list.find((h) => h.node === n.name);
                return (
                  <SettingsRow
                    key={n.endpoint_id}
                    data-testid={`node-${n.name}`}
                    title={n.name}
                    description={
                      <>
                        {release(n.image_version, n.git_sha)} · <code className="font-mono">{n.endpoint_id.slice(0, 12)}…</code> · registered {ago(n.registered_at)}
                      </>
                    }
                    control={
                      host ? (
                        <Badge variant="success">Converged: runs machines</Badge>
                      ) : (
                        <Badge variant="secondary">Control plane only</Badge>
                      )
                    }
                  />
                );
              })}
          </SettingsSection>
        )}
      </PageBody>
    </>
  );
}

function HostRow({ host: h }: { host: Host }) {
  const cap = capacity(h);
  return (
    <TableRow data-testid={`host-${h.node}`} className="align-top">
      <TableCell className="ps-4">
        <div className="flex items-center gap-1.5 font-medium">
          {h.node}
          {h.converged && <Badge variant="outline">converged</Badge>}
        </div>
        {h.inventory && (
          <div className="text-muted-foreground">
            {h.inventory.arch} · {h.inventory.hypervisor}
          </div>
        )}
      </TableCell>
      <TableCell>
        <div className="flex flex-wrap gap-1">
          <Badge variant={hostState[h.state]} className="capitalize">
            {h.state}
          </Badge>
          {h.cordoned && <Badge variant="warning">cordoned</Badge>}
        </div>
      </TableCell>
      <TableCell className="whitespace-nowrap font-mono text-xs">{release(h.hardware?.image_version, h.hardware?.git_sha)}</TableCell>
      <TableCell className="tabular-nums">{h.machines}</TableCell>
      <TableCell className="min-w-32">
        <div className="tabular-nums">
          {h.allocated.cpus}
          {cap && ` of ${cap.cpus}`}
        </div>
        {cap && cap.cpus > 0 && <Meter className="mt-1" label={`${h.node} CPU`} used={h.allocated.cpus / cap.cpus} />}
      </TableCell>
      <TableCell className="min-w-32">
        <div className="tabular-nums">
          {bytes(h.allocated.memory_bytes)}
          {cap && ` of ${bytes(cap.memory)}`}
        </div>
        {cap && cap.memory > 0 && <Meter className="mt-1" label={`${h.node} memory`} used={h.allocated.memory_bytes / cap.memory} />}
      </TableCell>
      <TableCell>
        <div className="flex flex-wrap gap-1">
          {h.taints.length === 0
            ? "—"
            : h.taints.map((t) => (
                <Badge key={t} variant="secondary" className="font-mono">
                  {t}
                </Badge>
              ))}
        </div>
      </TableCell>
      <TableCell>{ago(h.last_heartbeat)}</TableCell>
      <TableCell className="pe-4"><HostActions host={h} /></TableCell>
    </TableRow>
  );
}

function HostActions({ host: h }: { host: Host }) {
  const access = useClusterAccess();
  const client = useQueryClient();
  const [removing, setRemoving] = useState(false);
  const [confirm, setConfirm] = useState("");
  const [detach, setDetach] = useState(false);
  const [progress, setProgress] = useState("");
  const action = useMutation({
    mutationFn: async (verb: "cordon" | "uncordon" | "drain" | "remove") => {
      const params = { path: { host: h.id } };
      if (verb === "remove") return call(api.DELETE("/v1/hosts/{host}", { params, body: { detach_stopped: detach } }));
      if (verb === "cordon") return call(api.POST("/v1/hosts/{host}/cordon", { params }));
      if (verb === "uncordon") return call(api.POST("/v1/hosts/{host}/uncordon", { params }));
      const drain = await call(api.POST("/v1/hosts/{host}/drain", { params, body: { graceful: false, allow_stop: false } }));
      setProgress(drain.unmovable.length ? drain.unmovable.map(m => `${m.name}: ${m.reason}`).join("; ") : drain.moving.length ? `${drain.moving.length} machines moving; check drain again for progress` : "Drain complete");
    },
    onSuccess: () => client.invalidateQueries({ queryKey: ["hosts"] }),
  });
  if (!access.operator) return null;
  return <div className="min-w-44 space-y-2">
    <div className="flex flex-wrap gap-1">
      <Button size="sm" variant="ghost" disabled={action.isPending} onClick={() => action.mutate(h.cordoned ? "uncordon" : "cordon")}>{h.cordoned ? "Uncordon" : "Cordon"}</Button>
      <Button size="sm" variant="ghost" disabled={action.isPending} onClick={() => action.mutate("drain")}>Drain</Button>
      {access.admin && <Button size="sm" variant="ghost" disabled={action.isPending || !h.cordoned} onClick={() => setRemoving(true)}>Remove worker</Button>}
    </div>
    {progress && <p role="status" className="text-xs">{progress}</p>}
    {action.isError && <p role="alert" className="text-xs text-destructive">{errorMessage(action.error)}</p>}
    {removing && <div className="space-y-2 rounded border p-2 text-xs">
      <p>Revokes this worker's enrollment. Drain first. Live leases, moves and local disks block removal.{h.converged && " Control-plane membership is unchanged."}</p>
      <label className="flex gap-2"><input type="checkbox" disabled={action.isPending} checked={detach} onChange={e => setDetach(e.target.checked)} />Detach checkpointed stopped machines</label>
      <Input aria-label={`Confirm removal of ${h.node}`} placeholder={`Type ${h.node}`} disabled={action.isPending} value={confirm} onChange={e => setConfirm(e.target.value)} />
      <Button size="sm" variant="destructive" disabled={confirm !== h.node || action.isPending} onClick={() => action.mutate("remove")}>Confirm removal</Button>
      <Button size="sm" variant="ghost" disabled={action.isPending} onClick={() => setRemoving(false)}>Cancel</Button>
    </div>}
  </div>;
}
