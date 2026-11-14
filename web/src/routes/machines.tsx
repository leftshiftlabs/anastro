import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { Hexagon } from "lucide-react";
import { useState } from "react";
import { errorMessage } from "@/api/client";
import { useMachineAction } from "@/api/machines";
import { hostsQuery, machinesQuery, membersQuery, threadsQuery, whoamiQuery } from "@/api/queries";
import type { Machine, MachineState, Project } from "@/api/types";
import { MachineActions } from "@/components/machine";
import { MachineDefaults } from "@/components/machine-defaults";
import { NewMachine } from "@/components/new-machine";
import { Choice, PageHeader } from "@/components/page";
import { PlacementNotice } from "@/components/placement";
import { TerminalDrawerToggle } from "@/components/terminal-drawer";
import { MachineDot, machineState } from "@/components/state";
import { Button } from "@/components/ui/button";
import { Rows } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { ago, bytes, duration, short } from "@/lib/format";
import { useCurrent } from "@/lib/org";
import { explainPlacement, NO_WORKERS, type Placement } from "@/lib/placement";
import { useUi } from "@/lib/store";

export type MachinesSearch = {
  project?: string;
  attached?: boolean;
  state?: MachineState;
  creator?: "thread" | "direct";
  mine?: boolean;
};

const states: MachineState[] = ["running", "stopped", "pending", "starting", "failed"];

/** Why a machine has no host, when the scheduler said. */
const waitingWhy = (m: Machine) => (m.state === "pending" || m.state === "failed" ? explainPlacement(m.error) : undefined);

/**
 * Every machine in the org or a project (§14.4): state, host, environment,
 * attached thread, owner, creator, last activity and running time, filtered.
 */
export function Machines({ search, setSearch }: { search: MachinesSearch; setSearch(s: MachinesSearch): void }) {
  const { org, projects, project: current } = useCurrent();
  const me = useQuery(whoamiQuery).data;
  const members = useQuery({ ...membersQuery(org?.id ?? ""), enabled: !!org });
  // Readable with `cluster:viewer` only; without it, no notice of missing workers.
  const hosts = useQuery({ ...hostsQuery, refetchInterval: 30_000 });
  const names = new Map(members.data?.map((m) => [m.user_id, m.name]));
  const machines = useQuery(machinesQuery({ project: search.project, attached: search.attached, state: search.state }));
  const byId = new Map(projects.map((p) => [p.id, p]));
  const list = (machines.data ?? [])
    .filter((m) => byId.has(m.project) && m.state !== "destroyed")
    .filter((m) => !search.creator || (search.creator === "thread") === (m.created_by.kind === "thread"))
    .filter((m) => !search.mine || (me?.kind === "user" && m.owner === me.id));
  const project = search.project ? byId.get(search.project) : undefined;

  // Machines waiting for a host, explained once each way (§2.3).
  const notices = new Map<string, Placement>();
  if (hosts.data?.length === 0) notices.set(NO_WORKERS.title, NO_WORKERS);
  for (const m of list) {
    const why = waitingWhy(m);
    if (why) notices.set(why.title, why);
  }

  return (
    <>
      <PageHeader title="Machines" context={project ? project.display_name : org ? `all of ${org.name}` : undefined}>
        {(project ?? current) && <MachineDefaults project={(project ?? current)!} />}
        <NewMachine projects={projects} project={project ?? current} />
        <TerminalDrawerToggle />
      </PageHeader>
      <div className="flex flex-wrap items-center gap-2 border-b px-5 py-2">
        <Choice
          label="Project"
          size="xs"
          value={search.project ?? "*"}
          onChange={(v) => setSearch({ ...search, project: v === "*" ? undefined : v })}
          options={[["*", "All projects"], ...projects.map((p) => [p.id, p.display_name] as const)]}
        />
        <Choice
          label="Attached"
          size="xs"
          value={search.attached === undefined ? "*" : String(search.attached)}
          onChange={(v) => setSearch({ ...search, attached: v === "*" ? undefined : v === "true" })}
          options={[
            ["*", "Attached or not"],
            ["true", "Attached"],
            ["false", "Unattached"],
          ]}
        />
        <Choice
          label="State"
          size="xs"
          value={search.state ?? "*"}
          onChange={(v) => setSearch({ ...search, state: v === "*" ? undefined : (v as MachineState) })}
          options={[["*", "Any state"], ...states.map((s) => [s, s.charAt(0).toUpperCase() + s.slice(1)] as const)]}
        />
        <Choice
          label="Created by"
          size="xs"
          value={search.creator ?? "*"}
          onChange={(v) => setSearch({ ...search, creator: v === "*" ? undefined : (v as MachinesSearch["creator"]) })}
          options={[
            ["*", "Anyone"],
            ["thread", "A thread"],
            ["direct", "Directly"],
          ]}
        />
        <label className="ms-1 flex items-center gap-2 text-xs text-muted-foreground">
          <Switch size="sm" aria-label="Owned by me" checked={!!search.mine} onCheckedChange={(on) => setSearch({ ...search, mine: on || undefined })} />
          Owned by me
        </label>
      </div>
      <div className="min-h-0 flex-1 overflow-auto">
        {notices.size > 0 && (
          <div className="space-y-2 px-5 pt-4">
            {[...notices.values()].map((p) => (
              <PlacementNotice key={p.title} placement={p} />
            ))}
          </div>
        )}
        {machines.isPending ? (
          <div className="p-5">
            <Rows n={5} />
          </div>
        ) : machines.isError ? (
          <p className="p-5 text-sm text-muted-foreground">{errorMessage(machines.error)}</p>
        ) : list.length === 0 ? (
          <div className="flex flex-col items-center gap-2 px-6 py-16 text-center">
            <Hexagon className="size-6 text-muted-foreground" />
            <p className="text-sm font-medium">No machines match</p>
            <p className="max-w-sm text-xs text-muted-foreground">
              Threads make machines as they need them. Make one yourself with New machine, or change the filters.
            </p>
          </div>
        ) : (
          <Table className="mt-2">
            <TableHeader>
              <TableRow className="hover:bg-transparent">
                {["Name", "State", "Host", "Environment", "Resources", "Thread", "Owner", "Created by", "Last activity", "Running", ""].map(
                  (h, i) => (
                    <TableHead key={h || i} className="h-9 text-xs font-medium text-muted-foreground first:ps-5 last:pe-5">
                      {h}
                    </TableHead>
                  ),
                )}
              </TableRow>
            </TableHeader>
            <TableBody>
              {list.map((m) => (
                <Row key={m.id} machine={m} project={byId.get(m.project)!} names={names} />
              ))}
            </TableBody>
          </Table>
        )}
      </div>
    </>
  );
}

function Row({ machine: m, project, names }: { machine: Machine; project: Project; names: Map<string, string> }) {
  const inspect = useUi((s) => s.inspect);
  const who = (id: string) => names.get(id) ?? short(id);
  const why = waitingWhy(m);
  return (
    <TableRow className="align-top" data-testid={`machine-${m.name}`}>
      <TableCell className="ps-5">
        <button type="button" className="font-medium hover:underline" onClick={() => inspect("machine", m.id)}>
          {m.name}
        </button>
        <div className="text-muted-foreground">{project.display_name}</div>
      </TableCell>
      <TableCell>
        <span className="flex items-center gap-1.5">
          <MachineDot state={m.state} /> {machineState(m)}
        </span>
        {m.error && (
          <div
            className={why ? "max-w-56 truncate text-warning-foreground" : "max-w-56 truncate text-error-foreground"}
            title={m.error}
            data-testid="machine-reason"
          >
            {why ? `Waiting: ${why.title.charAt(0).toLowerCase()}${why.title.slice(1)}` : m.error}
          </div>
        )}
      </TableCell>
      <TableCell>{m.node ?? "—"}</TableCell>
      <TableCell className="font-mono">{m.environment.kind === "nix" ? m.environment.flake : m.environment.kind}</TableCell>
      <TableCell className="text-muted-foreground tabular-nums">
        {m.resources.cpus} CPU · {bytes(m.resources.memory_bytes)} · {bytes(m.resources.disk_bytes)}
      </TableCell>
      <TableCell>
        {m.thread ? (
          <Link
            to="/projects/$projectId/threads/$threadId"
            params={{ projectId: m.project, threadId: m.thread }}
            className="text-primary hover:underline"
          >
            {short(m.thread)}
          </Link>
        ) : (
          <AttachTo machine={m} />
        )}
      </TableCell>
      <TableCell>{who(m.owner)}</TableCell>
      <TableCell>
        {m.created_by.kind === "user" ? who(m.created_by.id) : `${m.created_by.kind.replace("_", " ")} ${short(m.created_by.id)}`}
      </TableCell>
      <TableCell>{ago(m.last_activity)}</TableCell>
      <TableCell>{m.state === "running" ? duration(m.running_since) : "—"}</TableCell>
      <TableCell className="pe-5 [&>div]:flex-nowrap">
        <MachineActions machine={m} />
      </TableCell>
    </TableRow>
  );
}

/** Hand an unattached machine to one of its project's threads. */
function AttachTo({ machine }: { machine: Machine }) {
  const [open, setOpen] = useState(false);
  const threads = useQuery({ ...threadsQuery(machine.project), enabled: open });
  const act = useMachineAction();
  if (!open)
    return (
      <Button size="xs" variant="ghost" onClick={() => setOpen(true)}>
        Attach…
      </Button>
    );
  if (threads.isPending) return <span className="text-muted-foreground">Loading…</span>;
  return (
    <Choice
      label={`Attach ${machine.name} to a thread`}
      size="xs"
      value="*"
      onChange={(t) => {
        if (t !== "*") act.mutate({ kind: "attach", machine, thread: t });
        setOpen(false);
      }}
      options={[["*", "Pick a thread"], ...(threads.data ?? []).map((t) => [t.id, t.title || short(t.id)] as const)]}
    />
  );
}
