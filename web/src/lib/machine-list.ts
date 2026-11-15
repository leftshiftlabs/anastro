// The sidebar's machines (§15.2): the ones whose thread you're still on, busiest first.
import type { Machine, MachineState, Thread } from "@/api/types";
import { sectionOf } from "./thread-list";

const RANK: Partial<Record<MachineState, number>> = { running: 0, starting: 1, pending: 1, stopping: 2, failed: 3 };

const at = (t: string | null | undefined) => (t ? Date.parse(t) : NaN);

/** The thread a machine is about: the one it's attached to, or else the one that made it. */
export function machineThread(m: Machine): string | null {
  return m.thread ?? (m.created_by.kind === "thread" ? m.created_by.id : null);
}

/**
 * Split `machines` into what the sidebar lists and what it leaves out: those of threads you've settled, and those of
 * threads that aren't listed any more (archived or deleted, so waiting to be destroyed). Without `threads` yet, it
 * leaves none out. Listed ones run first, then by their latest activity.
 */
export function sidebarMachines(
  machines: Machine[],
  threads: Thread[] | undefined,
  now: number,
  days: number | null,
): { shown: Machine[]; settled: Machine[] } {
  const byId = new Map((threads ?? []).map((t) => [t.id, t]));
  const shown: Machine[] = [];
  const settled: Machine[] = [];
  for (const m of machines) {
    if (m.state === "destroyed") continue;
    const id = machineThread(m);
    const t = id ? byId.get(id) : undefined;
    const away = threads !== undefined && id !== null && (t === undefined || sectionOf(t, now, days) === "settled");
    (away ? settled : shown).push(m);
  }
  const activity = (m: Machine) => at(m.last_activity) || at(m.updated_at) || 0;
  shown.sort((a, b) => (RANK[a.state] ?? 4) - (RANK[b.state] ?? 4) || activity(b) - activity(a));
  return { shown, settled };
}
