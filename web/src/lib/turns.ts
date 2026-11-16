// The conversation as the timeline draws it (T3 Code's rows): your messages,
// the agent's answers, and between them its work, consecutive thinking and
// tool calls grouped so a finished turn folds them into one summary line.
import type { DraftFile } from "./drafts";
import { bashDetails, type ActivityData, type ApprovalData, type AttachedFile, type Handoff, type Item, type PlanData, type QuestionData, type Steer, type TodosData, type ToolCall } from "./entries";
import { formatDuration } from "./format";
import { htmlRenderOf, type HtmlRender } from "./html-render";

export type WorkEntry =
  | { kind: "thinking"; id: string; entry: number; text: string; live: boolean; at?: number }
  | { kind: "tool"; id: string; entry: number; call: ToolCall };

/** `at`: when it happened, epoch ms, if the entry says; `stopped`: you stopped it. */
export type Row =
  | {
      kind: "user";
      id: string;
      entry: number;
      text: string;
      images: string[];
      files: AttachedFile[];
      at?: number;
      steer?: Steer;
      /** In a burst of your messages: one of yours is just before it, or just after. */
      groupedWithPrevious?: boolean;
      groupedWithNext?: boolean;
      /** A steer just after another: the label shows once, on the first. */
      continuesSteer?: boolean;
      /** Sent, and not in the log yet: a steer the agent hasn't read. */
      pending?: boolean;
    }
  | { kind: "text"; id: string; entry: number; text: string; streaming: boolean; at?: number; stopped?: boolean; error?: string }
  | { kind: "work"; id: string; entry: number; entries: WorkEntry[]; live: boolean; stopped?: boolean }
  | { kind: "html"; id: string; entry: number; page: HtmlRender }
  | { kind: "images"; id: string; entry: number; images: { src: string; name: string }[] }
  | { kind: "approval"; id: string; entry: number; approval: ApprovalData }
  | { kind: "decision"; id: string; entry: number; approval: ApprovalData }
  | { kind: "question"; id: string; entry: number; question: QuestionData }
  | { kind: "answer"; id: string; entry: number; question: QuestionData }
  | { kind: "plan"; id: string; entry: number; plan: PlanData }
  | { kind: "todos"; id: string; entry: number; todos: TodosData }
  /** What a person did to one of the thread's machines from outside it (§14.5). */
  | { kind: "activity"; id: string; entry: number; activity: ActivityData; at?: number }
  | { kind: "activities"; id: string; entry: number; entries: Extract<Row, { kind: "activity" }>[] }
  | { kind: "note"; id: string; entry: number; text: string; compaction?: { active?: boolean }; session?: true; handoff?: Handoff }
  /** Sub-agents the agent started (§14.16), consecutive ones together (T3 Code's subagent rows). */
  | { kind: "subagents"; id: string; entry: number; ids: string[] }
  /** The model or effort changed between answers (T3 Code's model switch row). */
  | { kind: "switch"; id: string; entry: number; from: Config; to: Config };

/** What an answer came from: its model, and the effort asked of it. */
export type Config = { model: string; effort?: string };

/** The sub-agent an `agent_spawn` call started, as its result names it. */
export function spawnedId(result: string | undefined): string | undefined {
  return /\(([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})\)/.exec(result ?? "")?.[1];
}

/** Calls the log shows as rows of their own: a question and its answer, a task list, and an older thread's plan. */
const SHOWN_AS_ROWS = new Set(["user_ask", "todo_update", "plan_propose", "plan_update"]);

/** "gpt-5 high → claude-opus medium", naming only what changed (T3 Code's ModelSwitchRow). */
export function switchLabel(from: Config, to: Config): string {
  const model = from.model !== to.model;
  const effort = from.effort !== to.effort;
  const describe = (c: Config) => [model ? c.model : null, effort ? (c.effort ?? "no effort") : null].filter(Boolean).join(" ");
  return `${describe(from)} → ${describe(to)}`;
}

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
  // The config of the last answer, and where your message since it is: a switch shows before what asked for it.
  let config: Config | undefined;
  let asked: number | undefined;
  // A handoff waiting for the answer that says which model took it.
  let handoff: Handoff | undefined;
  for (const item of items) {
    switch (item.kind) {
      case "user":
        flush();
        asked ??= out.length;
        out.push({ kind: "user", id: `user-${item.id}`, entry: item.id, text: item.text, images: item.images ?? [], files: item.files ?? [], at: item.at, ...(item.steer ? { steer: item.steer } : {}) });
        break;
      case "assistant": {
        if (item.model && handoff) {
          // The handoff row says what it changed to: no switch row besides.
          handoff.to = item.model;
          if (item.error) handoff.failed = true;
          handoff = undefined;
          config = { model: item.model, ...(item.effort ? { effort: item.effort } : {}) };
          asked = undefined;
        } else if (item.model) {
          // A streaming answer has no effort until it's logged: it's the last one's unless its model changed.
          const effort = item.effort ?? (item.streaming && config?.model === item.model ? config.effort : undefined);
          const to = { model: item.model, ...(effort ? { effort } : {}) };
          if (config && (config.model !== to.model || config.effort !== to.effort)) {
            if (asked === undefined) flush();
            out.splice(asked ?? out.length, 0, { kind: "switch", id: `switch-${item.at ?? item.id}`, entry: item.id, from: config, to });
          }
          config = to;
          asked = undefined;
        }
        // By when its request started, which the streamed answer and the logged one share, so one row turns into the other.
        const key = item.at !== undefined ? `at${item.at}` : String(item.id);
        if (item.thinking) add({ kind: "thinking", id: `think-${key}`, entry: item.id, text: item.thinking, live: !!item.streaming && !item.text && item.tools.length === 0, at: item.at });
        // A finished answer with neither text nor calls still gets its row, to say it was empty.
        if (item.text || (item.tools.length === 0 && !item.streaming)) {
          flush();
          out.push({
            kind: "text",
            id: `text-${key}`,
            entry: item.id,
            text: item.text,
            streaming: !!item.streaming,
            at: item.done,
            ...(item.stopped ? { stopped: true } : {}),
            ...(item.error ? { error: item.error } : {}),
          });
        }
        // A question's call shows as the question and its answer, a plan's as the plan, a sub-agent's start as the
        // sub-agent; one refused shows as a call.
        for (const call of item.tools) {
          const page = htmlRenderOf(call);
          const shownImages = call.name === "image_show" && !call.result?.isError ? call.result?.images : undefined;
          if (page || shownImages?.length) {
            add({ kind: "tool", id: `tool-${call.callId}`, entry: item.id, call });
            flush();
            if (page) out.push({ kind: "html", id: `html-${call.callId}`, entry: item.id, page });
            else out.push({ kind: "images", id: `images-${call.callId}`, entry: item.id, images: shownImages!.map((src) => ({ src, name: typeof call.args.path === "string" ? call.args.path : "Image" })) });
            continue;
          }
          const spawned = call.name === "agent_spawn" && !call.result?.isError ? spawnedId(call.result?.text) : undefined;
          if (spawned) {
            flush();
            const last = out[out.length - 1];
            if (last?.kind === "subagents") last.ids.push(spawned);
            else out.push({ kind: "subagents", id: `subagents-${call.callId}`, entry: item.id, ids: [spawned] });
            continue;
          }
          if (!SHOWN_AS_ROWS.has(call.name) || (call.name !== "user_ask" && call.result?.isError)) add({ kind: "tool", id: `tool-${call.callId}`, entry: item.id, call });
        }
        if (item.stopped && work) work.stopped = true;
        break;
      }
      case "note":
        if (item.handoff) {
          flush();
          handoff = { ...(config ? { from: config.model } : {}) };
          out.push({ ...item, handoff, id: `note-${item.id}`, entry: item.id });
          break;
        }
        flush();
        out.push({ ...item, id: `note-${item.id}`, entry: item.id });
        break;
      default:
        flush();
        out.push({ ...item, id: `${item.kind}-${item.id}`, entry: item.id } as Row);
    }
  }
  flush();
  const last = out[out.length - 1];
  if (running && last?.kind === "work") last.live = true;
  return bursts(out);
}

/**
 * Back-to-back messages of yours as one burst (T3 Code's): each knows its
 * neighbours, so they sit close with tight corners between, and a steer after
 * a steer leaves the label to the first.
 */
export function bursts(rows: Row[]): Row[] {
  return rows.map((r, i) => {
    if (r.kind !== "user") return r;
    const previous = rows[i - 1];
    const next = rows[i + 1];
    const groupedWithPrevious = previous?.kind === "user";
    const groupedWithNext = next?.kind === "user";
    const continuesSteer = groupedWithPrevious && !!r.steer && !!previous.steer;
    if (!groupedWithPrevious && !groupedWithNext) return r;
    return { ...r, groupedWithPrevious, groupedWithNext, ...(continuesSteer ? { continuesSteer } : {}) };
  });
}

/** Consecutive machine changes by one person share a disclosure, without crossing messages or tool calls. */
export function groupActivities(rows: Row[]): Row[] {
  const out: Row[] = [];
  for (const row of rows) {
    const last = out.at(-1);
    const previous = last?.kind === "activities" ? last.entries.at(-1) : last?.kind === "activity" ? last : undefined;
    if (row.kind !== "activity" || !previous || row.activity.by.id !== previous.activity.by.id || row.activity.by.kind !== previous.activity.by.kind) {
      out.push(row);
    } else if (last?.kind === "activities") {
      out[out.length - 1] = { ...last, entries: [...last.entries, row] };
    } else {
      out[out.length - 1] = { kind: "activities", id: previous.id, entry: previous.entry, entries: [previous, row] };
    }
  }
  return out;
}

export function activitySummary(entries: Extract<Row, { kind: "activity" }>[]): string {
  const first = entries[0].activity;
  const verbs: Partial<Record<ActivityData["action"], string>> = {
    attached: "attached", detached: "detached", taken: "gave", spun_down: "spun down",
    resumed: "resumed", moved: "moved", destroyed: "destroyed", restored: "restored",
  };
  const verb = entries.every((r) => r.activity.action === first.action) ? verbs[first.action] : undefined;
  if (!verb) return `${first.by.name} made ${entries.length} machine changes`;
  const suffix = first.action === "taken" ? " to another thread" : first.action === "moved" ? " to another host" : first.action === "restored" ? " to earlier snapshots" : "";
  return `${first.by.name} ${verb} ${of(entries.length, "machine")}${suffix}`;
}

/** A message of yours as a draft again, for "Edit from here": its text, its images and files as attachments. */
export function editDraft(row: Extract<Row, { kind: "user" }>): { text: string; files: DraftFile[] } {
  const images = row.images.flatMap((src, i) => {
    const m = /^data:([^;,]+);base64,(.*)$/.exec(src);
    return m ? [{ name: `image-${i + 1}.${m[1].split("/")[1] ?? "png"}`, media_type: m[1], data: m[2] }] : [];
  });
  const files = row.files.map((f) => ({ name: f.name, media_type: "text/plain", data: utf8Base64(f.text) }));
  return { text: row.text, files: [...files, ...images] };
}

function utf8Base64(text: string): string {
  let binary = "";
  for (const b of new TextEncoder().encode(text)) binary += String.fromCharCode(b);
  return btoa(binary);
}

const of = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

/** What each of our tools does, as a group's summary counts it, and how much that matters (T3 Code's tool actions). */
const actions: Record<string, { label(n: number): string; priority: number }> = {
  bash: { label: (n) => `Ran ${of(n, "command")}`, priority: 0 },
  machine_create: { label: (n) => `Created ${of(n, "machine")}`, priority: 0 },
  machine_attach: { label: (n) => `Attached ${of(n, "machine")}`, priority: 0 },
  machine_detach: { label: (n) => `Detached ${of(n, "machine")}`, priority: 0 },
  machine_spin_down: { label: (n) => `Spun down ${of(n, "machine")}`, priority: 0 },
  machine_destroy: { label: (n) => `Destroyed ${of(n, "machine")}`, priority: 0 },
  machine_move: { label: (n) => `Moved ${of(n, "machine")}`, priority: 0 },
  fs_checkpoint: { label: (n) => `Made ${of(n, "checkpoint")}`, priority: 0 },
  fs_diff: { label: (n) => `Read ${of(n, "diff")}`, priority: 1 },
  machine_list: { label: (n) => (n === 1 ? "Listed machines" : `Listed machines ${n} times`), priority: 1 },
};
const otherAction = { label: (n: number) => `Used ${of(n, "tool")}`, priority: 2 };

/** A call's action: its tool's, or `other`. */
const action =(e: Extract<WorkEntry, { kind: "tool" }>) => (e.call.name in actions ? e.call.name : "other");

/** What a group did, for its icon: one action, thinking only, or a mix. */
export function summaryKind(entries: WorkEntry[]): string {
  const tools = entries.filter((e) => e.kind === "tool");
  if (tools.length === 0) return "reasoning";
  const kinds = new Set(tools.map(action));
  return kinds.size === 1 ? [...kinds][0] : "mixed";
}

/**
 * "Ran 3 commands and created 1 machine", for a group's header (T3 Code's
 * summarizeToolGroup): the two actions that matter most, in the order they
 * came, then "performed N other actions"; thoughts count only without calls.
 */
export function summary(entries: WorkEntry[]): string {
  const tools = entries.filter((e) => e.kind === "tool");
  if (tools.length === 0) return entries.length > 1 ? `Thought (×${entries.length})` : "Thought";
  const counts = new Map<string, number>();
  for (const e of tools) counts.set(action(e), (counts.get(action(e)) ?? 0) + 1);
  const groups = [...counts].map(([name, n], index) => ({ index, n, ...(actions[name] ?? otherAction) }));
  const selected = [...groups]
    .sort((a, b) => a.priority - b.priority || a.index - b.index)
    .slice(0, 2)
    .sort((a, b) => a.index - b.index);
  const labels = selected.map((g) => g.label(g.n));
  const rest = tools.length - selected.reduce((sum, g) => sum + g.n, 0);
  if (rest > 0) labels.push(`Performed ${of(rest, "other action")}`);
  const sentence = labels.map((l, i) => (i === 0 ? l : l[0].toLowerCase() + l.slice(1)));
  return sentence.length < 3 ? sentence.join(" and ") : `${sentence.slice(0, -1).join(", ")}, and ${sentence.at(-1)}`;
}

/**
 * A live thought as one line above the running call (T3 Code's
 * liveThoughtLine): its bold heading if it opens with one, else its first
 * sentence, without the markdown.
 */
export function liveThoughtLine(markdown: string): string {
  const heading = /^\s*\*\*([^*\r\n]+)\*\*[ \t]*\r?(?:\n|$)/.exec(markdown)?.[1];
  const text = (heading ?? markdown)
    .replace(/!?\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/^[ \t]*(?:#{1,6}|[-*+]|\d+\.)[ \t]+/gm, "")
    .replace(/`+|\*\*|~~/g, "")
    .replace(/(^|[^\w*])[*_]([^*_\n]+)[*_](?![\w*])/g, "$1$2")
    .replace(/\s+/g, " ")
    .trim();
  if (heading !== undefined) return text;
  const end = /[.?!]["'”’)]?(?=\s)/.exec(text);
  return end ? text.slice(0, end.index + end[0].length) : text;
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
  /** A steer cut the work off before it answered (T3 Code's superseded attempt). */
  cutOff?: boolean;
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

/** Work an interrupting steer cut off: you stopped it, or its calls were interrupted or aborted. */
const cutRow = (r: Row) =>
  stoppedRow(r) || (r.kind === "work" && r.entries.some((e) => e.kind === "tool" && !!e.call.result?.isError && /\b(?:abort|interrupt)/i.test(e.call.result.text)));

/** An answer that finished: the attempt gave one, so nothing was cut off. */
const answered = (r: Row | undefined) => r?.kind === "text" && !r.stopped && !r.error;

type FinishedTurn = {
  user: Extract<Row, { kind: "user" }>;
  /** The rows after your message, up to the next. */
  turn: Row[];
  /** Where in `turn` its last answer is: `turn.length` without one. */
  terminal: number;
  /** Your message after it, if any. */
  next?: Extract<Row, { kind: "user" }>;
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
    const next = last ? undefined : (rows[starts[n + 1]] as FinishedTurn["user"]);
    return [{ user: rows[start] as FinishedTurn["user"], turn, terminal: terminal < 0 ? turn.length : terminal, next }];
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
  for (const { user, turn, terminal, next } of finishedTurns(rows, active)) {
    // Work a steer cut off before it answered folds as the attempt it was, all of it.
    if (next?.steer && turn.some(cutRow) && !answered(turn.at(-1))) {
      const attempt = turn.filter((r) => r.kind === "work" || r.kind === "text");
      if (attempt.length > 0) out.set(attempt[0].id, { turn: user.id, label: "Superseded attempt", at: user.at, hidden: new Set(attempt.map((r) => r.id)), cutOff: true });
      continue;
    }
    // A proposed plan is what its turn is for: it stays out of the fold, as do where a new session starts and what
    // a person did to a machine meanwhile, which isn't the agent's work.
    const hidden = turn.filter(
    (r, i) =>
      i !== terminal &&
      r.kind !== "plan" &&
      r.kind !== "activity" &&
      r.kind !== "activities" &&
      r.kind !== "subagents" &&
      r.kind !== "html" &&
      r.kind !== "images" &&
      !(r.kind === "note" && r.session) &&
      !(i > terminal && r.kind === "work" && r.entries.some(failed)),
  );
    // Only answers (a failed one and its retries) and notes: no work to tell of.
    if (!hidden.some((r) => r.kind !== "note" && r.kind !== "text" && r.kind !== "switch")) continue;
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

/** Which of the agent's tool calls the chat shows (T3 Code's toolCallVisibility): all; only failed ones; none; or only final answers. */
export type ToolCallVisibility = "showAll" | "hideSuccessful" | "hideAll" | "zen";

/**
 * The rows the chat shows for a visibility (T3 Code's visibleTimelineEntries):
 * hiding successful calls keeps failures, hiding all keeps thoughts, and zen
 * keeps your messages and each turn's last answer, with approvals,
 * questions, notes and errors, which always show. `active`: the last turn is
 * still going, so its answer so far shows.
 */
export function visibleRows(rows: Row[], visibility: ToolCallVisibility, active: boolean): Row[] {
  if (visibility === "showAll") return rows;
  if (visibility === "zen") {
    const answers = turnAnswers(rows, active);
    const lastUser = rows.findLastIndex((r) => r.kind === "user");
    const live = active ? rows.findLastIndex((r) => r.kind === "text") : -1;
    return rows.filter(
      (r, i) =>
        (r.kind !== "work" && r.kind !== "text" && r.kind !== "todos") ||
        (r.kind === "text" && (answers.has(r.id) || !!r.error || (i === live && i > lastUser))),
    );
  }
  return rows.flatMap((r): Row[] => {
    if (r.kind !== "work") return [r];
    const entries = r.entries.filter((e) => e.kind === "thinking" || (visibility === "hideSuccessful" && failed(e)));
    return entries.length === 0 ? [] : [{ ...r, entries }];
  });
}
