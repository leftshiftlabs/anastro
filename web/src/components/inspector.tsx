import { useQuery } from "@tanstack/react-query";
import { lazy, Suspense } from "react";
import { useMachineAction } from "@/api/machines";
import { machineQuery, membersQuery, projectsQuery } from "@/api/queries";
import { type InspectorTab, useUi } from "@/lib/store";
import { cn } from "@/lib/utils";
import { MachineDetails } from "./machine";
import { Button } from "./ui/button";
import { Rows } from "./ui/skeleton";

// xterm.js is most of the bundle: load it when a terminal opens.
const Terminal = lazy(() => import("./terminal").then((m) => ({ default: m.Terminal })));

const tabs: { id: InspectorTab; label: string }[] = [
  { id: "diff", label: "Diff" },
  { id: "files", label: "Files" },
  { id: "term", label: "Term" },
  { id: "plan", label: "Plan" },
  { id: "machine", label: "Machine" },
];

// What apid doesn't serve yet (§15.5: turns/{n}/diff, files, plan entries).
const unbuilt: Partial<Record<InspectorTab, string>> = {
  diff: "Turn diffs aren't served by the API yet.",
  files: "Browsing a machine's files isn't served by the API yet.",
  plan: "Plan mode isn't built yet.",
};

/** The tabbed inspector on the right (§15.2), about the selected machine. */
export function Inspector() {
  const { inspector, inspect } = useUi();
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div role="tablist" className="flex gap-1 border-b px-2 py-1.5">
        {tabs.map((t) => (
          <button
            key={t.id}
            type="button"
            role="tab"
            aria-selected={inspector.tab === t.id}
            onClick={() => inspect(t.id)}
            className={cn(
              "rounded px-2 py-1 text-muted-foreground hover:text-foreground",
              inspector.tab === t.id && "bg-background text-foreground",
            )}
          >
            {t.label}
          </button>
        ))}
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto">
        {unbuilt[inspector.tab] ? (
          <Empty>{unbuilt[inspector.tab]}</Empty>
        ) : inspector.machine ? (
          <MachinePane id={inspector.machine} tab={inspector.tab} />
        ) : (
          <Empty>Select a machine to inspect.</Empty>
        )}
      </div>
    </div>
  );
}

function Empty({ children }: { children: React.ReactNode }) {
  return <div className="flex h-full items-center justify-center p-6 text-center text-muted-foreground">{children}</div>;
}

function MachinePane({ id, tab }: { id: string; tab: InspectorTab }) {
  const machine = useQuery(machineQuery(id));
  const projects = useQuery(projectsQuery);
  const org = projects.data?.find((p) => p.id === machine.data?.project)?.org_id;
  const members = useQuery({ ...membersQuery(org ?? ""), enabled: !!org });
  const act = useMachineAction();
  if (machine.isPending)
    return (
      <div className="p-3">
        <Rows />
      </div>
    );
  if (machine.isError) return <Empty>{machine.error.message}</Empty>;
  const m = machine.data;
  if (tab === "machine") {
    const names = new Map(members.data?.map((u) => [u.user_id, u.name]));
    return <MachineDetails machine={m} names={names} />;
  }
  if (m.state !== "running")
    return (
      <Empty>
        <div className="space-y-2">
          <p>
            {m.name} is {m.state}.
          </p>
          {m.desired_state !== "running" && m.state !== "destroyed" && (
            <Button variant="outline" onClick={() => act.mutate({ kind: "resume", machine: m })}>Resume</Button>
          )}
        </div>
      </Empty>
    );
  return (
    <Suspense
      fallback={
        <div className="p-3">
          <Rows n={2} />
        </div>
      }
    >
      <Terminal key={m.id} machine={m.id} />
    </Suspense>
  );
}
