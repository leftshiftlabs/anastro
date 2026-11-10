// The conversation as the timeline draws it (T3 Code's rows): your messages,
// the agent's answers, and between them its work, consecutive thinking and
// tool calls grouped so a finished turn folds them into one summary line.
import { bashDetails, type ApprovalData, type AttachedFile, type Item, type ToolCall } from "./entries";
import { formatDuration } from "./format";

export type WorkEntry =
  | { kind: "thinking"; id: string; entry: number; text: string; live: boolean; at?: number }
  | { kind: "tool"; id: string; entry: number; call: ToolCall };

/** `at`: when it happened, epoch ms, if the entry says; `stopped`: you stopped it. */
export type Row =
  | { kind: "user"; id: string; entry: number; text: string; images: string[]; files: AttachedFile[]; at?: number }
  | { kind: "text"; id: string; entry: number; text: string; streaming: boolean; at?: number; stopped?: boolean }
  | { kind: "work"; id: string; entry: number; entries: WorkEntry[]; live: boolean; stopped?: boolean }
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
          out.push({
            kind: "text",
            id: `text-${item.id}`,
            entry: item.id,
            text: item.text,
            streaming: !!item.streaming,
            at: item.done,
            ...(item.stopped ? { stopped: true } : {}),
          });
        }
        for (const call of item.tools) add({ kind: "tool", id: `tool-${call.callId}`, entry: item.id, call });
        if (item.stopped && work) work.stopped = true;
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

export type TurnFold = {
  /** The turn's user row. */
  turn: string;
  label: string;
  /** When the turn started. */
  at?: number;
  /** The rows it folds away: all but the turn's last answer. */
  hidden: Set<string>;
};

/** When a row ended, as far as it says. */
function end(r: Row): number | undefined {
  if (r.kind === "user" || r.kind === "text") return r.at;
  if (r.kind !== "work") return undefined;
  let max: number | undefined;
  for (const e of r.entries) {
    for (const t of e.kind === "thinking" ? [e.at] : [e.call.at, e.call.result?.at]) {
      if (t !== undefined && (max === undefined || t > max)) max = t;
    }
  }
  return max;
}

const stoppedRow = (r: Row) =>
  ((r.kind === "text" || r.kind === "work") && !!r.stopped) ||
  (r.kind === "work" && r.entries.some((e) => e.kind === "tool" && !!bashDetails(e.call)?.interrupted));

type FinishedTurn = {
  user: Extract<Row, { kind: "user" }>;
  /** The rows after your message, up to the next. */
  turn: Row[];
  /** Where in `turn` its last answer is: `turn.length` without one. */
  terminal: number;
};

/**
 * The turns that are over: all after one of your messages, but the last
 * while `active` (still going), and any with something streaming. Rows
 * before your first message (an older page's turn) aren't one.
 */
function finishedTurns(rows: Row[], active: boolean): FinishedTurn[] {
  const starts = rows.flatMap((r, i) => (r.kind === "user" ? [i] : []));
  return starts.flatMap((start, n) => {
    const last = n === starts.length - 1;
    const turn = rows.slice(start + 1, last ? rows.length : starts[n + 1]);
    if (turn.length === 0 || (last && active)) return [];
    if (turn.some((r) => (r.kind === "text" && r.streaming) || (r.kind === "work" && r.live))) return [];
    const terminal = turn.findLastIndex((r) => r.kind === "text");
    return [{ user: rows[start] as FinishedTurn["user"], turn, terminal: terminal < 0 ? turn.length : terminal }];
  });
}

/** Each finished turn's last answer, by its row: the user row of the turn it ends. */
export function turnAnswers(rows: Row[], active: boolean): Map<string, Extract<Row, { kind: "user" }>> {
  return new Map(finishedTurns(rows, active).flatMap((t) => (t.terminal < t.turn.length ? [[t.turn[t.terminal].id, t.user]] : [])));
}

/**
 * T3 Code's finished-turn folds, by the row they go before (the turn's
 * first after your message): once a turn is over its work folds into
 * "Worked for 12s" ("You stopped after 8s" when you stopped it), leaving its
 * last answer and any failed work after it. `active`: the last turn is still
 * going.
 */
export function turnFolds(rows: Row[], active: boolean): Map<string, TurnFold> {
  const out = new Map<string, TurnFold>();
  for (const { user, turn, terminal } of finishedTurns(rows, active)) {
    const hidden = turn.filter((r, i) => i !== terminal && !(i > terminal && r.kind === "work" && r.entries.some(failed)));
    if (!hidden.some((r) => r.kind !== "note")) continue;
    const ends = turn.map(end).filter((t) => t !== undefined);
    const elapsed = user.at !== undefined && ends.length > 0 ? Math.max(...ends) - user.at : undefined;
    const duration = elapsed !== undefined && elapsed >= 0 ? formatDuration(elapsed) : undefined;
    const label = turn.some(stoppedRow)
      ? duration
        ? `You stopped after ${duration}`
        : "You stopped this response"
      : duration
        ? `Worked for ${duration}`
        : "Worked";
    out.set(turn[0].id, { turn: user.id, label, at: user.at, hidden: new Set(hidden.map((r) => r.id)) });
  }
  return out;
}
