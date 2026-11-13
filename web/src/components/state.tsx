import type { Machine, MachineState, ThreadStatus } from "@/api/types";
import { cn } from "@/lib/utils";

const machineColors: Record<MachineState, string> = {
  pending: "bg-amber-400 animate-pulse",
  starting: "bg-amber-400 animate-pulse",
  running: "bg-emerald-500",
  stopping: "bg-zinc-400 animate-pulse",
  stopped: "bg-zinc-500",
  failed: "bg-red-500",
  destroying: "bg-red-400 animate-pulse",
  destroyed: "bg-zinc-700",
};

const threadColors: Record<ThreadStatus, string> = {
  starting: "bg-amber-400 animate-pulse",
  idle: "bg-zinc-500",
  running: "bg-emerald-500 animate-pulse",
  waiting: "bg-amber-400",
  failed: "bg-red-500",
  archived: "bg-zinc-700",
};

export function Dot({ className, label }: { className: string; label: string }) {
  return <span role="img" aria-label={label} className={cn("inline-block size-2 shrink-0 rounded-full", className)} />;
}

export function MachineDot({ state }: { state: MachineState }) {
  return <Dot className={machineColors[state]} label={state} />;
}

export function ThreadDot({ status }: { status: ThreadStatus }) {
  return <Dot className={threadColors[status]} label={status} />;
}

/** A machine coming back from stopped, or starting for the first time (§15.4). */
export function resuming(m: Machine): boolean {
  return m.desired_state === "running" && (m.state === "pending" || m.state === "starting");
}

export function machineStartState(m: Machine): "starting" | "resuming" {
  // Creation uses generation 1; assigning the first host advances it to 2.
  return m.generation > 2 ? "resuming" : "starting";
}

/** `running on cp1`, `resuming on cp2…`, `stopped`. */
export function machineState(m: Machine): string {
  if (resuming(m)) return `${machineStartState(m)}${m.node ? ` on ${m.node}` : ""}…`;
  if (m.state === "running" && m.desired_state === "stopped") return "spinning down…";
  if (m.state === "running") return m.node ? `running on ${m.node}` : "running";
  return m.state;
}
