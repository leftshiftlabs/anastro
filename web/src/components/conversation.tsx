import { Check, ChevronRight, GitFork, LoaderCircle, Pause, RotateCcw, X } from "lucide-react";
import { useState } from "react";
import type { Approval } from "@/api/types";
import { type Item, type ToolCall, bashDetails, describe } from "@/lib/entries";
import { short } from "@/lib/format";
import { cn } from "@/lib/utils";
import { Button } from "./ui/button";

export type EntryActions = {
  rollback?(entry: number): void;
  fork?(entry: number): void;
  /** On a side branch: go back to this entry of it (§14.7). */
  restore?(entry: number): void;
};

type Props = EntryActions & {
  items: Item[];
  pending: Approval[];
  decide?(approval: Approval, decision: "approve" | "deny", remember: boolean): void;
};

/** The thread's log as turns: your messages, the agent's answers and tool calls, approvals (§15.2). */
export function Conversation({ items, pending, decide, ...actions }: Props) {
  const open = new Map(pending.map((a) => [a.id, a]));
  return (
    <ol className="space-y-4">
      {items.map((item) => (
        <li key={item.id} className="group relative">
          <ItemView item={item} open={open} decide={decide} />
          {item.kind !== "approval" && item.kind !== "decision" && !("streaming" in item && item.streaming) && (
            <EntryMenu entry={item.id} {...actions} />
          )}
        </li>
      ))}
    </ol>
  );
}

function EntryMenu({ entry, rollback, fork, restore }: EntryActions & { entry: number }) {
  if (!rollback && !fork && !restore) return null;
  return (
    <div className="absolute top-0 right-0 hidden gap-1 group-focus-within:flex group-hover:flex">
      {rollback && (
        <Button size="xs" variant="ghost" title="Rollback to here" onClick={() => rollback(entry)}>
          <RotateCcw className="size-3" /> Rollback to here
        </Button>
      )}
      {fork && (
        <Button size="xs" variant="ghost" title="Fork from here" onClick={() => fork(entry)}>
          <GitFork className="size-3" /> Fork from here
        </Button>
      )}
      {restore && (
        <Button size="xs" variant="ghost" title="Roll forward to here" onClick={() => restore(entry)}>
          <RotateCcw className="size-3 -scale-x-100" /> Roll forward to here
        </Button>
      )}
    </div>
  );
}

function Who({ children }: { children: string }) {
  return <span className="w-12 shrink-0 pt-px text-xs text-muted-foreground">{children}</span>;
}

function ItemView({
  item,
  open,
  decide,
}: {
  item: Item;
  open: Map<string, Approval>;
  decide?: Props["decide"];
}) {
  switch (item.kind) {
    case "user":
      return (
        <div className="flex gap-3">
          <Who>you</Who>
          <p className="whitespace-pre-wrap">{item.text}</p>
        </div>
      );
    case "assistant":
      return (
        <div className="flex gap-3">
          <Who>agent</Who>
          <div className="min-w-0 flex-1 space-y-1.5">
            {item.thinking && (
              <details className="text-xs text-muted-foreground">
                <summary className="cursor-pointer">Thinking</summary>
                <p className="mt-1 whitespace-pre-wrap">{item.thinking}</p>
              </details>
            )}
            {item.text && (
              <p className={cn("whitespace-pre-wrap", item.streaming && "after:animate-pulse after:content-['▍']")}>
                {item.text}
              </p>
            )}
            {item.tools.map((t) => (
              <ToolCallView key={t.callId} call={t} />
            ))}
          </div>
        </div>
      );
    case "approval": {
      const pending = open.get(item.approval.id);
      return pending ? (
        <ApprovalCard approval={pending} decide={decide} />
      ) : (
        <div className="flex gap-3 text-xs text-muted-foreground">
          <Who>approve</Who>
          <span className="font-mono">{item.approval.summary}</span>
        </div>
      );
    }
    case "decision":
      return (
        <div className="flex gap-3 text-xs text-muted-foreground">
          <Who>{item.approval.status === "approved" ? "✓" : "✗"}</Who>
          <span>
            {item.approval.status} <span className="font-mono">{item.approval.summary}</span>
            {item.approval.decidedBy && ` by ${item.approval.decidedBy}`}
          </span>
        </div>
      );
    case "note":
      return <p className="text-center text-xs text-muted-foreground">{item.text}</p>;
  }
}

function ToolCallView({ call }: { call: ToolCall }) {
  const [open, setOpen] = useState(false);
  const bash = bashDetails(call);
  const output = call.result?.text ?? call.live?.output;
  const icon = call.result ? (
    call.result.isError ? (
      <X className="size-3 text-red-400" aria-label="failed" />
    ) : (
      <Check className="size-3 text-emerald-400" aria-label="done" />
    )
  ) : (
    <LoaderCircle className="size-3 animate-spin text-muted-foreground" aria-label="running" />
  );
  return (
    <div className="text-xs">
      <button
        type="button"
        onClick={() => setOpen(!open)}
        aria-expanded={open}
        className="flex max-w-full items-center gap-1.5 text-muted-foreground hover:text-foreground"
      >
        <ChevronRight className={cn("size-3 shrink-0 transition-transform", open && "rotate-90")} />
        <span className="font-mono text-foreground">{call.name.replace(/_/, ".")}</span>
        <span className="truncate font-mono">{describe(call)}</span>
        {icon}
      </button>
      {open && output !== undefined && (
        <pre className="mt-1 max-h-80 overflow-auto rounded-md border bg-card p-2 font-mono whitespace-pre-wrap">
          {output}
        </pre>
      )}
      {bash?.fs_after && (
        // Each committing step shows the machine it changed and its new snapshot (§15.3).
        <div className="my-1 flex items-center gap-2 text-muted-foreground" title={`fs_before ${bash.fs_before ?? "—"}`}>
          <span className="h-px flex-1 bg-border" />
          <span>
            {String(call.args.machine ?? "")} {short(bash.fs_after, 12)}… {bash.exit_code === 0 ? "✓" : `exit ${bash.exit_code ?? "?"}`}
          </span>
          <span className="h-px flex-1 bg-border" />
        </div>
      )}
    </div>
  );
}

/** Supervised mode's pause: approve, deny, or always allow this in the project (§15.3). */
export function ApprovalCard({ approval, decide }: { approval: Approval; decide?: Props["decide"] }) {
  return (
    <div className="rounded-lg border border-amber-500/40 bg-amber-500/5 p-3" role="group" aria-label="Approval">
      <div className="flex items-center gap-2 text-xs text-amber-300">
        <Pause className="size-3" /> approve {approval.tool.replace(/_/, ".")}
      </div>
      <p className="mt-1 font-mono">{approval.summary}</p>
      {decide && (
        <div className="mt-2 flex gap-2">
          <Button size="xs" variant="default" onClick={() => decide(approval, "approve", false)}>
            Approve
          </Button>
          <Button variant="outline" size="xs" onClick={() => decide(approval, "deny", false)}>
            Deny
          </Button>
          <Button size="xs" variant="ghost" onClick={() => decide(approval, "approve", true)}>
            Always allow
          </Button>
        </div>
      )}
    </div>
  );
}
