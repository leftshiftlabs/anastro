import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { whoamiQuery } from "@/api/queries";
import { SettingsRow, SettingsSection } from "@/components/settings-layout";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Rows } from "@/components/ui/skeleton";
import { ago, bytes } from "@/lib/format";

export function useClusterAccess() {
  const me = useQuery(whoamiQuery).data;
  const role = me?.kind === "user" ? me.cluster_role : undefined;
  return { admin: role === "cluster:admin", operator: role === "cluster:admin" || role === "cluster:operator" };
}

function Failure({ error }: { error: unknown }) {
  return <p role="alert" className="text-sm text-destructive">{errorMessage(error)}</p>;
}

export function Backups() {
  const access = useClusterAccess();
  const client = useQueryClient();
  const status = useQuery({ queryKey: ["operations", "backups"], queryFn: () => call(api.GET("/v1/operations/backups")), refetchInterval: 30_000 });
  const backup = useMutation({ mutationFn: () => call(api.POST("/v1/operations/backups")), onSuccess: () => client.invalidateQueries({ queryKey: ["operations", "backups"] }) });
  if (status.isPending) return <Rows />;
  if (status.isError) return <Failure error={status.error} />;
  const s = status.data;
  return <SettingsSection title="Backups" description={`Database backup status reported by ${s.node}. Only the primary takes backups.`}>
    {!s.enabled && <p role="alert" className="p-4 text-sm text-destructive">BackupsDisabled: a lost database disk can lose cluster state. Enable backups in the cluster configuration.</p>}
    {s.other_database && <p role="alert" className="p-4 text-sm text-destructive">The store contains another database's backups. Backups are held to protect recovery data.</p>}
    <SettingsRow title={s.store ?? "No backup store"} description={s.primary ? "This node is the primary" : "This node is a replica"} control={access.operator && <Button disabled={!s.enabled || !s.primary || !!s.other_database || backup.isPending} onClick={() => backup.mutate()}>{backup.isPending ? "Taking backup…" : "Back up now"}</Button>} />
    {backup.isError && <Failure error={backup.error} />}
    {s.archiver && <SettingsRow title="WAL archive" description={`Last archived WAL: ${s.archiver.last_archived_wal ?? "none"} · Failed: ${s.archiver.failed_count}`} />}
    {s.backups.length === 0 && <p className="p-4 text-sm text-muted-foreground">No base backups reported.</p>}
    {s.backups.map(b => <SettingsRow key={b.name} title={b.name} description={`${b.finished ? ago(b.finished) : "In progress"} · ${b.compressed_size == null ? "Size unavailable" : bytes(b.compressed_size)}`} />)}
  </SettingsSection>;
}

export function Upgrades() {
  const pg = useQuery({ queryKey: ["operations", "postgres"], queryFn: () => call(api.GET("/v1/operations/postgres")), refetchInterval: 10_000 });
  const version = useQuery({ queryKey: ["operations", "version"], queryFn: () => call(api.GET("/v1/operations/version")) });
  return <SettingsSection title="Upgrades" description="Status on the node serving this page. Use anastroctl for coordinated rolling OS and Postgres upgrades across the cluster.">
    {version.isPending ? <Rows /> : version.isError ? <Failure error={version.error} /> : <SettingsRow title={`${version.data.node} · ${version.data.image_version ?? version.data.version}`} description={version.data.boot_complete ? "Boot health checks passed" : "Boot health checks pending; automatic rollback remains armed"} />}
    {pg.isPending ? <Rows /> : pg.isError ? <Failure error={pg.error} /> : <>
      <SettingsRow title={`Postgres ${pg.data.active}`} description={pg.data.phase ? `${pg.data.phase}: ${pg.data.from} → ${pg.data.to}` : "No major upgrade in progress"} />
      {pg.data.phase && <SettingsRow title={`${pg.data.tables_ready} of ${pg.data.tables} tables ready`} description={`Replication lag: ${pg.data.lag_bytes == null ? "unknown" : bytes(pg.data.lag_bytes)}${pg.data.differing.length ? ` · Row counts differ: ${pg.data.differing.join(", ")}` : ""}`} />}
    </>}
  </SettingsSection>;
}

export function Storage() {
  const access = useClusterAccess();
  const client = useQueryClient();
  const stores = useQuery({ queryKey: ["operations", "stores"], queryFn: () => call(api.GET("/v1/operations/stores")) });
  const fs = useQuery({ queryKey: ["fs-status"], queryFn: () => call(api.GET("/v1/fs/status")), refetchInterval: 10_000 });
  const test = useMutation({ mutationFn: (store: string) => call(api.POST("/v1/operations/stores/{store}/test", { params: { path: { store } } })) });
  const gc = useMutation({ mutationFn: () => call(api.POST("/v1/fs/gc")), onSuccess: () => client.invalidateQueries({ queryKey: ["fs-status"] }) });
  return <>
    <SettingsSection title="Object stores" description="Stores configured on the node serving this page. Tests write and delete a dedicated probe object.">
      {stores.isPending ? <Rows /> : stores.isError ? <Failure error={stores.error} /> : stores.data.length === 0 ? <p className="p-4 text-sm">No stores configured.</p> : stores.data.map(s => <SettingsRow key={s.name} title={s.name} description={`${s.provider}${s.workspaces ? " · Workspaces" : ""}${s.backups ? " · Backups" : ""}${s.read_only ? " · Read only" : ""}`} control={access.operator && <Button disabled={test.isPending || s.read_only} onClick={() => test.mutate(s.name)}>{test.isPending && test.variables === s.name ? `Testing ${s.name}…` : `Test ${s.name}`}</Button>} />)}
      {test.isError && <Failure error={test.error} />}
      {test.data && <div role="status" className="p-4 text-sm">{test.data.store}: {test.data.checks.map(c => `${c.name}: ${c.ok ? "passed" : "failed"}${c.detail ? ` (${c.detail})` : ""}`).join(" · ")}</div>}
    </SettingsSection>
    <SettingsSection title="Workspace garbage collection" description="Collection respects retained snapshots, leases, and restore holds.">
      {fs.isPending ? <Rows /> : fs.isError ? <Failure error={fs.error} /> : <>
        <SettingsRow title={fs.data.last_gc_at ? `Last collected ${ago(fs.data.last_gc_at)}` : "No completed collection reported"} description={fs.data.restore_target ? `Restore hold from ${fs.data.restore_target}; reindex required` : fs.data.reindex_since ? `Reindex pending since ${fs.data.reindex_since}` : fs.data.gc_requested_at ? "Collection requested" : "No restore hold"} control={access.operator && <Button disabled={gc.isPending || !!fs.data.gc_requested_at || !!fs.data.restore_target || !!fs.data.reindex_since} onClick={() => gc.mutate()}>{fs.data.gc_requested_at ? "Collection requested" : "Run GC"}</Button>} />
        {fs.data.last_gc && <GcReport report={fs.data.last_gc} />}
      </>}
      {gc.isError && <Failure error={gc.error} />}
    </SettingsSection>
  </>;
}

export function Audit() {
  const { admin } = useClusterAccess();
  const [kind, setKind] = useState("");
  const [before, setBefore] = useState<number | undefined>();
  const audit = useQuery({ queryKey: ["cluster-audit", kind, before], queryFn: () => call(api.GET("/v1/cluster/audit", { params: { query: { action: kind || undefined, before, limit: 100 } } })), enabled: admin });
  if (!admin) return <p className="text-sm text-muted-foreground">Cluster audit needs the cluster:admin role.</p>;
  return <SettingsSection title="Cluster audit" description="Authorization decisions and state changes, newest first.">
    <div className="flex gap-2 p-4"><Input aria-label="Event type" placeholder="Filter by event type" value={kind} onChange={e => { setKind(e.target.value); setBefore(undefined); }} /><Button onClick={() => { setBefore(undefined); void audit.refetch(); }}>Refresh</Button></div>
    {audit.isPending ? <Rows /> : audit.isError ? <Failure error={audit.error} /> : <>
      {audit.data.length === 0 && <p className="p-4 text-sm">No matching events.</p>}
      {audit.data.map(e => <SettingsRow key={e.id} title={e.type} description={`${ago(e.created_at)} · ${e.subject}`} status={<pre className="max-w-full overflow-auto text-xs">{JSON.stringify(e.payload, null, 2)}</pre>} />)}
      {audit.data.length === 100 && <Button onClick={() => setBefore(audit.data.at(-1)?.id)}>Older events</Button>}
    </>}
  </SettingsSection>;
}

/** GC reports can gain fields as storage evolves; keep the full report available. */
function GcReport({ report }: { report: unknown }) {
  const value = report && typeof report === "object" ? report as Record<string, unknown> : {};
  const orgs = Array.isArray(value.orgs) ? value.orgs.filter((o): o is Record<string, unknown> => !!o && typeof o === "object") : [];
  return <div className="space-y-2 p-4 text-sm">
    {typeof value.skipped === "string" && <p>Collection skipped: {value.skipped}</p>}
    {orgs.map((o, i) => <p key={typeof o.org === "string" ? o.org : i}>
      {String(o.org ?? "Organization")}: {Array.isArray(o.deleted_packs) ? o.deleted_packs.length : 0} packs removed · {typeof o.live_objects === "number" ? o.live_objects : "Unknown"} live objects{o.deletion_blocked ? " · Deletion held for missing manifests" : ""}
    </p>)}
    <details><summary className="cursor-pointer text-muted-foreground">Full collection report</summary><pre className="overflow-auto pt-2 text-xs">{JSON.stringify(report, null, 2)}</pre></details>
  </div>;
}
