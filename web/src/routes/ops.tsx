import { useQuery } from "@tanstack/react-query";
import { Server } from "lucide-react";
import { ApiError, errorMessage } from "@/api/client";
import { hostsQuery, nodesQuery } from "@/api/queries";
import type { Host } from "@/api/types";
import { Meter, PageBody, PageHeader, Stat } from "@/components/page";
import { PlacementNotice } from "@/components/placement";
import { SettingsRow, SettingsSection } from "@/components/settings-layout";
import { Badge } from "@/components/ui/badge";
import { Rows } from "@/components/ui/skeleton";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { ago, bytes } from "@/lib/format";
import { NO_WORKERS } from "@/lib/placement";

const hostState = { ready: "success", unreachable: "warning", lost: "error" } as const;

/** A host's capacity: what it reported free plus what its machines take. */
const capacity = (h: Host) =>
  h.free
    ? { cpus: h.allocated.cpus + h.free.cpus, memory: h.allocated.memory_bytes + h.free.memory_bytes }
    : h.inventory
      ? { cpus: h.inventory.cpus, memory: h.inventory.memory_bytes }
      : undefined;

/** Ops → Fleet (§15.3): the hosts machines run on, and the control plane. Needs `cluster:viewer`. */
export function Fleet() {
  const hosts = useQuery(hostsQuery);
  const nodes = useQuery(nodesQuery);
  const list = hosts.data ?? [];
  const ready = list.filter((h) => h.state === "ready");
  const sum = (f: (h: Host) => number) => list.reduce((n, h) => n + f(h), 0);
  const total = list.map(capacity);
  const cpus = total.reduce((n, c) => n + (c?.cpus ?? 0), 0);
  const memory = total.reduce((n, c) => n + (c?.memory ?? 0), 0);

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
            {list.length === 0 ? (
              <PlacementNotice placement={NO_WORKERS} />
            ) : (
              <section aria-label="Workers" className="space-y-2.5">
                <h2 className="px-1 text-base font-semibold">Workers</h2>
                <div className="overflow-hidden rounded-xl border border-border/60 bg-card/40 shadow-xs/5">
                  <Table>
                    <TableHeader>
                      <TableRow className="hover:bg-transparent">
                        {["Node", "State", "Machines", "CPU", "Memory", "Taints", "Last heartbeat"].map((h) => (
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
                        <code className="font-mono">{n.endpoint_id.slice(0, 12)}…</code> · registered {ago(n.registered_at)}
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
      <TableCell className="pe-4">{ago(h.last_heartbeat)}</TableCell>
    </TableRow>
  );
}
