// The conversation as the timeline draws it (T3 Code's rows): your messages,
// the agent's answers, and between them its work, consecutive thinking and
// tool calls grouped so a finished turn folds them into one summary line.
import type { ApprovalData, AttachedFile, Item, ToolCall } from "./entries";

export type WorkEntry =
  | { kind: "thinking"; id: string; entry: number; text: string; live: boolean; at?: number }
  | { kind: "tool"; id: string; entry: number; call: ToolCall };

/** `at`: when it happened, epoch ms, if the entry says. */
export type Row =
  | { kind: "user"; id: string; entry: number; text: string; images: string[]; files: AttachedFile[]; at?: number }
  | { kind: "text"; id: string; entry: number; text: string; streaming: boolean; at?: number }
  | { kind: "work"; id: string; entry: number; entries: WorkEntry[]; live: boolean }
  | { kind: "approval"; id: string; entry: number; approval: ApprovalData }
  | { kind: "decision"; id: string; entry: number; approval: ApprovalData }
  | { kind: "note"; id: string; entry: number; text: string };

/** `running`: the thread works, so its last work group is live. */
export function rows(items: Item[], running: boolean): Row[] {
  const out: Row[] = [];
  let work: Extract<Row, { kind: "work" }> | undefined;
  const flush = () => {
    if (work) out.push(work);
    work = undefined;
  };
  const add = (e: WorkEntry) => {
    work ??= { kind: "work", id: `work-${e.id}`, entry: e.entry, entries: [], live: false };
    work.entries.push(e);
    work.entry = e.entry;
  };
  for (const item of items) {
    switch (item.kind) {
      case "user":
        flush();
        out.push({ kind: "user", id: `user-${item.id}`, entry: item.id, text: item.text, images: item.images ?? [], files: item.files ?? [], at: item.at });
        break;
      case "assistant": {
        if (item.thinking) add({ kind: "thinking", id: `think-${item.id}`, entry: item.id, text: item.thinking, live: !!item.streaming && !item.text && item.tools.length === 0, at: item.at });
        // A finished answer with neither text nor calls still gets its row, to say it was empty.
        if (item.text || (item.tools.length === 0 && !item.streaming)) {
          flush();
          out.push({ kind: "text", id: `text-${item.id}`, entry: item.id, text: item.text, streaming: !!item.streaming, at: item.done });
        }
        for (const call of item.tools) add({ kind: "tool", id: `tool-${call.callId}`, entry: item.id, call });
        break;
      }
      default:
        flush();
        out.push({ ...item, id: `${item.kind}-${item.id}`, entry: item.id } as Row);
    }
  }
  flush();
  const last = out[out.length - 1];
  if (running && last?.kind === "work") last.live = true;
  return out;
}

const verbs: Record<string, [string, string]> = {
  bash: ["Ran", "command"],
  machine_create: ["Created", "machine"],
  machine_list: ["Listed", "machines"],
  fs_diff: ["Diffed", "snapshot"],
  fs_checkpoint: ["Checkpointed", "machine"],
};

/** "Ran 3 commands, created a machine", for a folded group. */
export function summary(entries: WorkEntry[]): string {
  const counts = new Map<string, number>();
  let thoughts = 0;
  for (const e of entries) {
    if (e.kind === "thinking") thoughts++;
    else counts.set(e.call.name, (counts.get(e.call.name) ?? 0) + 1);
  }
  const parts = [...counts].map(([name, n]) => {
    const [verb, noun] = verbs[name] ?? ["Called", name.replace(/_/g, " ")];
    if (n === 1) return `${verb} ${noun === "machines" ? "machines" : /^[aeiou]/.test(noun) ? `an ${noun}` : `a ${noun}`}`;
    return `${verb} ${n} ${noun.endsWith("s") ? noun : `${noun}s`}`;
  });
  if (parts.length === 0) return thoughts > 1 ? `Thought ${thoughts} times` : "Thought";
  const [first, ...rest] = parts;
  return [first, ...rest.map((p) => p[0].toLowerCase() + p.slice(1))].join(", ");
}

/** When a work entry happened: a thought when its answer started, a call when the model made it. */
export function at(e: WorkEntry): number | undefined {
  return e.kind === "thinking" ? e.at : e.call.at;
}

export function failed(e: WorkEntry): boolean {
  return e.kind === "tool" && !!e.call.result?.isError;
}
