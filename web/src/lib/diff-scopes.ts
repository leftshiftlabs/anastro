import type { MachineSnapshot, ThreadEntry } from "@/api/types";
import type { DiffTarget } from "./store";

/** One choice in the Diff tab's scope picker: two snapshots of the machine (`to` unset is its head). */
export type DiffScope = {
  key: string;
  label: string;
  from: string;
  to?: string;
  /** Shown beside the label in the menu. */
  detail?: string;
  /** When it was made, for the snapshot list. */
  at?: string;
  /** A turn's: when its last call finished, epoch milliseconds. */
  done?: number;
};

export type DiffScopes = {
  latest?: DiffScope;
  all?: DiffScope;
  /** Newest first. */
  turns: DiffScope[];
  calls: DiffScope[];
  snapshots: DiffScope[];
};

/** A committing `bash` call in a thread's log, on one machine (§14.3). */
export type MachineCall = {
  entry: number;
  /** The user message it answers, counted from the start of the loaded log. */
  turn: number;
  command: string;
  fsBefore: string | null;
  fsAfter: string;
  /** When its result came, epoch milliseconds. */
  at?: number;
};

type Part = { type: string; id?: string; name?: string; arguments?: Record<string, unknown> };
type Message = { role?: string; content?: string | Part[]; toolCallId?: string; details?: unknown; timestamp?: number };
type Raw = { id: number; kind: string; model?: Message[] };

const str = (v: unknown) => (typeof v === "string" ? v : undefined);

/**
 * The thread's committing `bash` calls on a machine, oldest first, from Pi's
 * log as stored: the call in a `pi.assistant` entry, its snapshots in the
 * `details` of the `pi.tool-result` that answers it.
 */
export function machineCalls(entries: readonly ThreadEntry[], machine: { id: string; name: string }): MachineCall[] {
  const log = entries.map((e) => e.entry as unknown as Raw).sort((a, b) => a.id - b.id);
  const pending = new Map<string, { turn: number; command: string }>();
  const out: MachineCall[] = [];
  let turn = 0;
  for (const e of log) {
    const m = e.model?.[0];
    if (e.kind === "pi.user") turn += 1;
    else if (e.kind === "pi.assistant" && Array.isArray(m?.content)) {
      for (const p of m.content) {
        if (p.type !== "toolCall" || p.name !== "bash" || !p.id) continue;
        const target = str(p.arguments?.machine);
        if (target !== machine.id && target !== machine.name) continue;
        pending.set(p.id, { turn: Math.max(turn, 1), command: str(p.arguments?.command) ?? "" });
      }
    } else if (e.kind === "pi.tool-result" && m?.toolCallId) {
      const call = pending.get(m.toolCallId);
      const d = m.details as { fs_before?: string | null; fs_after?: string | null } | undefined;
      if (!call || !d?.fs_after) continue;
      out.push({
        entry: e.id,
        turn: call.turn,
        command: call.command,
        fsBefore: d.fs_before ?? null,
        fsAfter: d.fs_after,
        ...(m.timestamp !== undefined && { at: m.timestamp }),
      });
    }
  }
  return out;
}

/** What some calls changed together: from before the first that says to after the last. */
export function callsRange(calls: readonly MachineCall[]): { from: string; to: string } | undefined {
  const from = calls.find((c) => c.fsBefore)?.fsBefore;
  return from ? { from, to: calls[calls.length - 1].fsAfter } : undefined;
}

/** A turn's change on one machine, for the changed files under its answer. */
export type TurnChange = { machine: string; name: string; from: string; to: string };

/**
 * Each turn's change on each machine, by the entry of the message that
 * started it (`turns`, oldest first): its calls are those after that entry
 * and before the next turn's. A turn whose calls changed nothing is left out.
 */
export function turnChanges(
  turns: readonly number[],
  machines: readonly { id: string; name: string; calls: readonly MachineCall[] }[],
): Map<number, TurnChange[]> {
  const out = new Map<number, TurnChange[]>();
  for (const m of machines) {
    turns.forEach((start, i) => {
      const range = callsRange(m.calls.filter((c) => c.entry > start && (i + 1 >= turns.length || c.entry < turns[i + 1])));
      if (!range || range.from === range.to) return;
      out.set(start, [...(out.get(start) ?? []), { machine: m.id, name: m.name, ...range }]);
    });
  }
  return out;
}

const oneLine = (s: string, n = 48) => {
  const line = s.trim().split("\n")[0];
  return line.length > n || s.trim().includes("\n") ? `${line.slice(0, n)}…` : line;
};

/**
 * What the scope picker offers (T3 Code's: latest turn, each turn, all
 * changes; here also each call and each snapshot). Turns and calls come from
 * the attached thread's log, snapshots from the machine's history; "All
 * changes" runs from before the thread's first call (else the oldest listed
 * snapshot) to the head.
 */
export function diffScopes(calls: readonly MachineCall[], history: readonly MachineSnapshot[]): DiffScopes {
  const turns: DiffScope[] = [];
  const byTurn = new Map<number, MachineCall[]>();
  for (const c of calls) byTurn.set(c.turn, [...(byTurn.get(c.turn) ?? []), c]);
  for (const [n, list] of byTurn) {
    const range = callsRange(list);
    if (!range) continue;
    const done = list[list.length - 1].at;
    turns.unshift({ key: `turn:${n}`, label: `Turn ${n}`, ...range, detail: count(list.length), ...(done !== undefined && { done }) });
  }
  const callScopes: DiffScope[] = calls
    .filter((c) => c.fsBefore)
    .map((c) => ({ key: `call:${c.entry}`, label: `$ ${oneLine(c.command)}`, from: c.fsBefore!, to: c.fsAfter, detail: `Turn ${c.turn}` }))
    .reverse();
  const snapshots: DiffScope[] = history
    .filter((s) => s.parent)
    .map((s) => ({
      key: `snap:${s.fs_id}`,
      label: s.fs_id.slice(0, 12),
      from: s.parent!,
      to: s.fs_id,
      detail: s.head ? "head" : undefined,
      at: s.committed_at ?? undefined,
    }));
  const latest = turns[0]
    ? { ...turns[0], key: "latest", label: "Latest turn" }
    : snapshots[0]
      ? { ...snapshots[0], key: "latest", label: "Latest snapshot" }
      : undefined;
  const first = calls.find((c) => c.fsBefore)?.fsBefore;
  const oldest = history[history.length - 1];
  const allFrom = first ?? (oldest ? (oldest.parent ?? oldest.fs_id) : undefined);
  const all = allFrom ? { key: "all", label: "All changes", from: allFrom } : undefined;
  return { latest, all, turns, calls: callScopes, snapshots };
}

const count = (n: number) => `${n} ${n === 1 ? "call" : "calls"}`;

/**
 * The scope the Diff tab shows: the selected one if it's this machine's
 * (labelled as the first scope with the same snapshots, else "Selected
 * change"), otherwise the latest.
 */
export function selectScope(scopes: DiffScopes, machine: string, target: DiffTarget | undefined): DiffScope | undefined {
  if (!target || target.machine !== machine) return scopes.latest;
  const same = (s: DiffScope | undefined) => s && s.from === target.from && (s.to ?? undefined) === (target.to ?? undefined);
  const found = [scopes.latest, ...scopes.turns, ...scopes.calls, scopes.all, ...scopes.snapshots].find(same);
  return found ?? { key: "selected", label: "Selected change", from: target.from, to: target.to };
}
