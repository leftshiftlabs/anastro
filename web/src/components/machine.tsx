import { Hexagon, Pause, Play, SquareTerminal, Trash2, Unlink } from "lucide-react";
import { useMachineAction } from "@/api/machines";
import type { Machine } from "@/api/types";
import { bytes, duration, ago, short } from "@/lib/format";
import { useUi } from "@/lib/store";
import { cn } from "@/lib/utils";
import { MachineDot, machineState, resuming } from "./state";
import { Button } from "./ui/button";

const live = (m: Machine) => m.state !== "destroying" && m.state !== "destroyed" && m.desired_state !== "destroyed";

/** Spin down or resume, detach, open a terminal, destroy (§15.3). */
export function MachineActions({ machine: m, size = "xs" }: { machine: Machine; size?: "xs" | "sm" }) {
  const act = useMachineAction();
  const inspect = useUi((s) => s.inspect);
  if (!live(m)) return null;
  const running = m.desired_state === "running";
  return (
    <div className="flex flex-wrap gap-1">
      {running ? (
        <Button variant="outline" size={size} onClick={() => act.mutate({ kind: "spin-down", machine: m })}>
          <Pause className="size-3" /> Spin down
        </Button>
      ) : (
        <Button variant="outline" size={size} onClick={() => act.mutate({ kind: "resume", machine: m })}>
          <Play className="size-3" /> Resume
        </Button>
      )}
      <Button variant="outline" size={size} onClick={() => inspect("term", m.id)} disabled={m.state !== "running"}>
        <SquareTerminal className="size-3" /> Terminal
      </Button>
      {m.thread && (
        <Button variant="outline" size={size} onClick={() => act.mutate({ kind: "detach", machine: m })}>
          <Unlink className="size-3" /> Detach
        </Button>
      )}
      <Button
        size={size}
        variant="destructive-outline"
        onClick={() => {
          if (confirm(`Destroy ${m.name}? Its files are kept only in its snapshots.`))
            act.mutate({ kind: "destroy", machine: m });
        }}
      >
        <Trash2 className="size-3" /> Destroy
      </Button>
    </div>
  );
}

/** A machine attached to the thread, in its header (§14.4). */
export function MachineChip({ machine: m }: { machine: Machine }) {
  const { inspector, inspect } = useUi();
  const selected = inspector.machine === m.id;
  return (
    <button
      type="button"
      onClick={() => inspect(inspector.tab === "term" ? "term" : "machine", m.id)}
      className={cn(
        "flex items-center gap-1.5 rounded-md border px-2 py-0.5 text-xs hover:bg-accent",
        selected && "border-primary",
      )}
    >
      <Hexagon className="size-3 text-muted-foreground" />
      <span className="font-medium">{m.name}</span>
      <span className="text-muted-foreground">· {machineState(m)}</span>
      <MachineDot state={m.state} />
    </button>
  );
}

/** "resuming auth-repro on cp2…" while an attached machine comes back (§15.4). */
export function ResumingBanner({ machines }: { machines: Machine[] }) {
  const waking = machines.filter(resuming);
  if (waking.length === 0) return null;
  return (
    <div className="border-b bg-amber-500/10 px-4 py-1 text-xs text-amber-300" role="status">
      {waking
        .map((m) => `${m.generation > 1 ? "resuming" : "starting"} ${m.name}${m.node ? ` on ${m.node}` : ""}…`)
        .join(" · ")}
    </div>
  );
}

function Field({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <>
      <dt className="text-muted-foreground">{label}</dt>
      <dd className="truncate">{children}</dd>
    </>
  );
}

export function MachineDetails({ machine: m, names }: { machine: Machine; names?: Map<string, string> }) {
  const who = (id: string) => names?.get(id) ?? short(id);
  return (
    <div className="space-y-3 p-3">
      <div className="flex items-center gap-2">
        <MachineDot state={m.state} />
        <span className="font-medium">{m.name}</span>
        <span className="text-xs text-muted-foreground">{machineState(m)}</span>
      </div>
      {m.error && <p className="rounded border border-red-500/40 p-2 text-xs text-red-300">{m.error}</p>}
      <MachineActions machine={m} />
      <dl className="grid grid-cols-[7rem_1fr] gap-x-2 gap-y-1 text-xs">
        <Field label="Host">{m.node ?? "—"}</Field>
        <Field label="Environment">{m.environment.kind === "nix" ? m.environment.flake : "base"}</Field>
        <Field label="Resources">
          {m.resources.cpus} CPU · {bytes(m.resources.memory_bytes)} · {bytes(m.resources.disk_bytes)}
        </Field>
        <Field label="Owner">{who(m.owner)}</Field>
        <Field label="Created by">
          {m.created_by.kind.replace("_", " ")} {m.created_by.kind === "user" ? who(m.created_by.id) : short(m.created_by.id)}
        </Field>
        <Field label="Address">{m.ip ?? "—"}</Field>
        <Field label="Last activity">{ago(m.last_activity)}</Field>
        <Field label="Running for">{m.state === "running" ? duration(m.running_since) : "—"}</Field>
        <Field label="ID">
          <span className="font-mono">{m.id}</span>
        </Field>
      </dl>
    </div>
  );
}
