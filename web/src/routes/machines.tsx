import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { Plus } from "lucide-react";
import { useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { useMachineAction } from "@/api/machines";
import { machinesQuery, membersQuery, threadsQuery, whoamiQuery } from "@/api/queries";
import type { Machine, MachineState, Project } from "@/api/types";
import { MachineActions } from "@/components/machine";
import { MachineDot, machineState } from "@/components/state";
import { Button } from "@/components/ui/button";
import { Rows } from "@/components/ui/skeleton";
import { ago, duration, short } from "@/lib/format";
import { useCurrent } from "@/lib/org";
import { useUi } from "@/lib/store";

export type MachinesSearch = {
  project?: string;
  attached?: boolean;
  state?: MachineState;
  creator?: "thread" | "direct";
  mine?: boolean;
};

const states: MachineState[] = ["running", "stopped", "pending", "starting", "failed"];

/**
 * Every machine in the org or a project (§14.4): state, host, environment,
 * attached thread, owner, creator, last activity and running time, filtered.
 */
export function Machines({ search, setSearch }: { search: MachinesSearch; setSearch(s: MachinesSearch): void }) {
  const { org, projects } = useCurrent();
  const me = useQuery(whoamiQuery).data;
  const members = useQuery({ ...membersQuery(org?.id ?? ""), enabled: !!org });
  const names = new Map(members.data?.map((m) => [m.user_id, m.name]));
  const machines = useQuery(
    machinesQuery({ project: search.project, attached: search.attached, state: search.state }),
  );
  const byId = new Map(projects.map((p) => [p.id, p]));
  const list = (machines.data ?? [])
    .filter((m) => byId.has(m.project) && m.state !== "destroyed")
    .filter((m) => !search.creator || (search.creator === "thread") === (m.created_by.kind === "thread"))
    .filter((m) => !search.mine || (me?.kind === "user" && m.owner === me.id));
  const project = search.project ? byId.get(search.project) : undefined;

  return (
    <>
      <header className="flex h-11 items-center gap-3 border-b px-4">
        <h1 className="font-medium">Machines</h1>
        <span className="text-muted-foreground">{project ? project.name : `all of ${org?.name ?? ""}`}</span>
        <div className="flex-1" />
        {project && <CreateMachine project={project} />}
      </header>
      <div className="flex flex-wrap items-center gap-2 border-b px-4 py-2 text-xs">
        <Filter
          label="Project"
          value={search.project ?? ""}
          onChange={(v) => setSearch({ ...search, project: v || undefined })}
          options={[["", "All projects"], ...projects.map((p): [string, string] => [p.id, p.name])]}
        />
        <Filter
          label="Attached"
          value={search.attached === undefined ? "" : String(search.attached)}
          onChange={(v) => setSearch({ ...search, attached: v === "" ? undefined : v === "true" })}
          options={[
            ["", "Attached or not"],
            ["true", "Attached"],
            ["false", "Unattached"],
          ]}
        />
        <Filter
          label="State"
          value={search.state ?? ""}
          onChange={(v) => setSearch({ ...search, state: (v || undefined) as MachineState | undefined })}
          options={[["", "Any state"], ...states.map((s): [string, string] => [s, s])]}
        />
        <Filter
          label="Created by"
          value={search.creator ?? ""}
          onChange={(v) => setSearch({ ...search, creator: (v || undefined) as MachinesSearch["creator"] })}
          options={[
            ["", "Anyone"],
            ["thread", "A thread"],
            ["direct", "Directly"],
          ]}
        />
        <label className="flex items-center gap-1 text-muted-foreground">
          <input
            type="checkbox"
            checked={!!search.mine}
            onChange={(e) => setSearch({ ...search, mine: e.target.checked || undefined })}
          />
          Owned by me
        </label>
      </div>
      <div className="min-h-0 flex-1 overflow-auto">
        {machines.isPending ? (
          <div className="p-4">
            <Rows n={5} />
          </div>
        ) : machines.isError ? (
          <p className="p-4 text-muted-foreground">{errorMessage(machines.error)}</p>
        ) : list.length === 0 ? (
          <p className="p-6 text-center text-muted-foreground">No machines match.</p>
        ) : (
          <table className="w-full text-left text-xs">
            <thead className="sticky top-0 bg-background text-muted-foreground">
              <tr className="border-b">
                {["Name", "State", "Host", "Environment", "Thread", "Owner", "Created by", "Last activity", "Running", ""].map(
                  (h) => (
                    <th key={h} className="px-3 py-2 font-medium">
                      {h}
                    </th>
                  ),
                )}
              </tr>
            </thead>
            <tbody>
              {list.map((m) => (
                <Row key={m.id} machine={m} project={byId.get(m.project)!} names={names} />
              ))}
            </tbody>
          </table>
        )}
      </div>
    </>
  );
}

function Row({ machine: m, project, names }: { machine: Machine; project: Project; names: Map<string, string> }) {
  const inspect = useUi((s) => s.inspect);
  const who = (id: string) => names.get(id) ?? short(id);
  return (
    <tr className="border-b align-top hover:bg-accent" data-testid={`machine-${m.name}`}>
      <td className="px-3 py-2">
        <button type="button" className="font-medium hover:underline" onClick={() => inspect("machine", m.id)}>
          {m.name}
        </button>
        <div className="text-muted-foreground">{project.name}</div>
      </td>
      <td className="px-3 py-2">
        <span className="flex items-center gap-1.5">
          <MachineDot state={m.state} /> {machineState(m)}
        </span>
        {m.error && <div className="max-w-48 truncate text-red-300" title={m.error}>{m.error}</div>}
      </td>
      <td className="px-3 py-2">{m.node ?? "—"}</td>
      <td className="px-3 py-2 font-mono">{m.environment.kind === "nix" ? m.environment.flake : "base"}</td>
      <td className="px-3 py-2">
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
      </td>
      <td className="px-3 py-2">{who(m.owner)}</td>
      <td className="px-3 py-2">
        {m.created_by.kind === "user" ? who(m.created_by.id) : `${m.created_by.kind.replace("_", " ")} ${short(m.created_by.id)}`}
      </td>
      <td className="px-3 py-2">{ago(m.last_activity)}</td>
      <td className="px-3 py-2">{m.state === "running" ? duration(m.running_since) : "—"}</td>
      <td className="px-3 py-2">
        <MachineActions machine={m} />
      </td>
    </tr>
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
  return (
    <select
      aria-label={`Attach ${machine.name} to a thread`}
      autoFocus
      value=""
      onBlur={() => setOpen(false)}
      onChange={(e) => {
        if (e.target.value) act.mutate({ kind: "attach", machine, thread: e.target.value });
        setOpen(false);
      }}
      className="rounded border bg-background px-1 py-0.5"
    >
      <option value="">{threads.isPending ? "Loading…" : "Pick a thread"}</option>
      {(threads.data ?? []).map((t) => (
        <option key={t.id} value={t.id}>
          {t.title || short(t.id)}
        </option>
      ))}
    </select>
  );
}

function Filter({
  label,
  value,
  options,
  onChange,
}: {
  label: string;
  value: string;
  options: [string, string][];
  onChange(v: string): void;
}) {
  return (
    <select
      aria-label={label}
      value={value}
      onChange={(e) => onChange(e.target.value)}
      className="rounded-md border bg-background px-2 py-1"
    >
      {options.map(([v, l]) => (
        <option key={v} value={v}>
          {l}
        </option>
      ))}
    </select>
  );
}

/** A machine outside any thread (§14.8), from the base image. */
function CreateMachine({ project }: { project: Project }) {
  const [name, setName] = useState<string>();
  const qc = useQueryClient();
  const create = useMutation({
    mutationFn: (name: string) =>
      call(api.POST("/v1/machines", { body: { project: project.id, name: name || undefined } })),
    onSuccess: () => {
      setName(undefined);
      void qc.invalidateQueries({ queryKey: ["machines"] });
    },
  });
  if (name === undefined)
    return (
      <Button size="xs" variant="default" onClick={() => setName("")}>
        <Plus className="size-3" /> New machine
      </Button>
    );
  return (
    <form
      className="flex items-center gap-2"
      onSubmit={(e) => {
        e.preventDefault();
        create.mutate(name.trim());
      }}
    >
      {create.isError && <span className="text-xs text-red-400">{errorMessage(create.error)}</span>}
      <input
        autoFocus
        aria-label="Machine name"
        placeholder="name (optional)"
        value={name}
        onChange={(e) => setName(e.target.value)}
        onKeyDown={(e) => e.key === "Escape" && setName(undefined)}
        className="rounded-md border bg-background px-2 py-1 font-mono text-xs outline-none focus:border-primary"
      />
      <Button size="xs" variant="default" type="submit" disabled={create.isPending}>
        Create
      </Button>
    </form>
  );
}
