import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { Choice } from "@/components/page";
import { SettingsSection } from "@/components/settings-layout";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Rows } from "@/components/ui/skeleton";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { ago } from "@/lib/format";
import { useCurrent } from "@/lib/org";
import { useClusterAccess } from "./operations";

const PAGE = 100;

/** What proved who called, as people say it. Both token names, so the API keys rename reads the same. */
const CREDENTIALS: Record<string, string> = {
  device_key: "Device",
  pairing_key: "Pairing link",
  enrollment_key: "Invite link",
  api_token: "API key",
  api_key: "API key",
  service_account_token: "Service account",
  deploy_key: "Deploy key",
  thread_token: "Thread",
  agents_socket: "Agents sidecar",
  node_key: "Node",
  operator_key: "Operator key",
  runner_key: "Runner",
};

type Event = { id: number; type: string; subject: string; payload: Record<string, unknown>; created_at: string };
type Scope = "org" | "cluster";

const text = (v: unknown) => (typeof v === "string" && v ? v : undefined);
const short = (id: string) => (id.length > 12 ? `${id.slice(0, 8)}…` : id);
/** A `datetime-local` value as RFC 3339, in the browser's time zone. */
const instant = (local: string) => (local ? new Date(local).toISOString() : undefined);

/** Ops → Audit (§18.7): requests and changes, newest first, for an org's admins or the cluster's. */
export function Audit() {
  const { admin: clusterAdmin } = useClusterAccess();
  const { org, projects } = useCurrent();
  const orgAdmin = org?.role === "owner" || org?.role === "admin";
  const scopes = [
    ...(orgAdmin && org ? [["org", org.name] as const] : []),
    ...(clusterAdmin ? [["cluster", "Whole cluster"] as const] : []),
  ] as const satisfies readonly (readonly [Scope, string])[];
  const [picked, setScope] = useState<Scope | undefined>();
  const scope = scopes.find(([s]) => s === picked)?.[0] ?? scopes[0]?.[0];
  const [actor, setActor] = useState("");
  const [actingAs, setActingAs] = useState("");
  const [project, setProject] = useState("");
  const [action, setAction] = useState("");
  const [decision, setDecision] = useState<"" | "allow" | "deny">("");
  const [since, setSince] = useState("");
  const [until, setUntil] = useState("");
  const [pages, setPages] = useState<(number | undefined)[]>([undefined]);
  const before = pages.at(-1);
  const reset = <T,>(set: (v: T) => void) => (v: T) => {
    set(v);
    setPages([undefined]);
  };
  const query = {
    actor: actor.trim() || undefined,
    acting_as: actingAs.trim() || undefined,
    project: (scope === "org" && project) || undefined,
    action: action.trim() || undefined,
    decision: decision || undefined,
    since: instant(since),
    until: instant(until),
    before,
    limit: PAGE,
  };
  const events = useQuery({
    queryKey: ["audit", scope, scope === "org" ? org?.id : null, query],
    queryFn: async (): Promise<Event[]> =>
      scope === "org" && org
        ? call(api.GET("/v1/orgs/{org}/audit", { params: { path: { org: org.id }, query } }))
        : call(api.GET("/v1/cluster/audit", { params: { query } })),
    enabled: !!scope,
  });

  if (!scope) {
    return <p className="text-sm text-muted-foreground">Audit needs an org's owner or admin role, or the cluster:admin role.</p>;
  }
  return (
    <SettingsSection
      title="Audit"
      description="Requests that changed something or were refused, and changes to orgs, members, projects and credentials, newest first. Acting as is who an agent, thread or MCP client acted for."
      variant="plain"
    >
      <div className="flex flex-wrap items-center gap-2 p-4">
        {scopes.length > 1 && <Choice<Scope> label="Scope" value={scope} options={scopes} onChange={reset<Scope>(setScope)} />}
        <Input aria-label="Actor" placeholder="Actor, e.g. user:<id>" className="w-48" value={actor} onChange={(e) => reset(setActor)(e.target.value)} />
        <Input aria-label="Acting as" placeholder="Acting as (user ID)" className="w-48" value={actingAs} onChange={(e) => reset(setActingAs)(e.target.value)} />
        {scope === "org" && (
          <Choice
            label="Project"
            value={project}
            options={[["", "All projects"], ...projects.map((p) => [p.id, p.name] as const)]}
            onChange={reset(setProject)}
          />
        )}
        <Input aria-label="Action" placeholder="Action or event type" className="w-48" value={action} onChange={(e) => reset(setAction)(e.target.value)} />
        <Choice<"" | "allow" | "deny"> label="Decision" value={decision} options={[["", "Any decision"], ["allow", "Allowed"], ["deny", "Denied"]]} onChange={reset<"" | "allow" | "deny">(setDecision)} />
        <Input aria-label="From" type="datetime-local" className="w-auto" value={since} onChange={(e) => reset(setSince)(e.target.value)} />
        <Input aria-label="Until" type="datetime-local" className="w-auto" value={until} onChange={(e) => reset(setUntil)(e.target.value)} />
        <Button variant="outline" onClick={() => void events.refetch()}>Refresh</Button>
      </div>
      {events.isPending ? (
        <Rows />
      ) : events.isError ? (
        <p role="alert" className="p-4 text-sm text-destructive">{errorMessage(events.error)}</p>
      ) : events.data.length === 0 ? (
        <p className="p-4 text-sm text-muted-foreground">No matching events.</p>
      ) : (
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>When</TableHead>
              <TableHead>Action</TableHead>
              <TableHead>Actor</TableHead>
              <TableHead>Acting as</TableHead>
              <TableHead>Credential</TableHead>
              <TableHead>Resource</TableHead>
              <TableHead>Decision</TableHead>
              <TableHead>Request</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {events.data.map((e) => (
              <EventRow key={e.id} event={e} />
            ))}
          </TableBody>
        </Table>
      )}
      <div className="flex gap-2 p-4">
        {pages.length > 1 && <Button variant="ghost" onClick={() => setPages(pages.slice(0, -1))}>Newer events</Button>}
        {events.data?.length === PAGE && (
          <Button variant="ghost" onClick={() => setPages([...pages, events.data?.at(-1)?.id])}>Older events</Button>
        )}
      </div>
    </SettingsSection>
  );
}

function EventRow({ event: e }: { event: Event }) {
  const p = e.payload;
  const request = e.type === "audit.request";
  const credential = text(p.credential);
  const decision = text(p.decision);
  const project = text(p.project);
  const thread = text(p.thread);
  return (
    <TableRow data-testid={`audit-${e.id}`}>
      <TableCell title={e.created_at} className="whitespace-nowrap">{ago(e.created_at)}</TableCell>
      <TableCell>
        <span className="font-mono text-xs">{request ? text(p.action) ?? e.type : e.type}</span>
        <details className="text-xs text-muted-foreground">
          <summary className="cursor-pointer">Details</summary>
          <pre className="max-w-md overflow-auto pt-1">{JSON.stringify(p, null, 2)}</pre>
        </details>
      </TableCell>
      <TableCell className="font-mono text-xs">{text(p.by) ?? e.subject}</TableCell>
      <TableCell className="font-mono text-xs">
        {text(p.acting_as) ? `user:${short(text(p.acting_as)!)}` : "—"}
        {text(p.via) && <Badge variant="outline" className="ms-1">via {text(p.via)}</Badge>}
      </TableCell>
      <TableCell>{credential ? (CREDENTIALS[credential] ?? credential) : "—"}</TableCell>
      <TableCell className="text-xs">
        {project && thread ? (
          <Link to="/projects/$projectId/threads/$threadId" params={{ projectId: project, threadId: thread }} className="underline">
            thread {short(thread)}
          </Link>
        ) : project ? (
          <Link to="/projects/$projectId" params={{ projectId: project }} className="underline">
            {text(p.resource) ?? `project:${short(project)}`}
          </Link>
        ) : (
          <span className="font-mono">{text(p.resource) ?? "—"}</span>
        )}
      </TableCell>
      <TableCell>
        {decision ? <Badge variant={decision === "deny" ? "error" : "outline"}>{decision === "deny" ? "Denied" : "Allowed"}</Badge> : "—"}
      </TableCell>
      <TableCell className="font-mono text-xs" title={text(p.request_id)}>{text(p.request_id) ? short(text(p.request_id)!) : "—"}</TableCell>
    </TableRow>
  );
}
