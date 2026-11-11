// Sub-agents (§14.16) as T3 Code shows them: in the parent's timeline a row
// per sub-agent (its provider's mark with a status dot, its title, its answer
// or where it is, how long it's been), grouped when several start together;
// in the sub-agent, "Subagent of · {parent}" atop its timeline and a bar over
// its composer with its model, status and "Open parent"; in the parent, a
// line when one waits on a person.
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import {
  ArrowUpLeftIcon,
  BotIcon,
  CheckIcon,
  ChevronRightIcon,
  CircleDashedIcon,
  CircleSlashIcon,
  CircleXIcon,
  MessageCircleIcon,
  ShieldQuestionIcon,
} from "lucide-react";
import { useEffect, useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { subagentsQuery, threadQuery } from "@/api/queries";
import type { Approval, Subagent, Thread } from "@/api/types";
import { formatDuration } from "@/lib/format";
import { cn } from "@/lib/utils";
import { notify } from "../notices";
import { ApprovalPanel } from "./approval-panel";
import { modelsQuery } from "./model-picker";
import { ProviderIcon } from "./provider-icon";
import { Button } from "../ui/button";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";

export type SubagentStatus = Subagent["status"];

/** The provider a model is served by, from the org's model list, else guessed from its name. */
export function useProvider(model: string | null | undefined): { kind: string; label: string } {
  const models = useQuery(modelsQuery).data?.data ?? [];
  const m = models.find((x) => x.id === model);
  if (m) return { kind: m.account_kind, label: m.owned_by };
  const name = (model ?? "").toLowerCase();
  if (name.startsWith("claude")) return { kind: "anthropic", label: "Anthropic" };
  if (/^(gpt|o\d|codex)/.test(name)) return { kind: "openai", label: "OpenAI" };
  return { kind: "", label: model ?? "?" };
}

/** T3 Code's status labels and dot colours. */
export function statusLabel(s: SubagentStatus): string {
  switch (s) {
    case "running":
      return "Running";
    case "waiting":
      return "Waiting";
    case "done":
      return "Completed";
    case "failed":
      return "Failed";
    case "cancelled":
      return "Stopped";
  }
}

function dot(s: SubagentStatus): string {
  return s === "running" || s === "waiting" ? "bg-info" : s === "done" ? "bg-success" : s === "failed" ? "bg-destructive" : "bg-muted-foreground/50";
}

const settled = (s: SubagentStatus) => s === "done" || s === "failed" || s === "cancelled";

/** How long it's been at it: since it started, until it settled. */
function useElapsed(sub: Subagent): string {
  const [now, setNow] = useState(() => Date.now());
  const done = settled(sub.status);
  useEffect(() => {
    if (done) return;
    const t = setInterval(() => setNow(Date.now()), 1_000);
    return () => clearInterval(t);
  }, [done]);
  const start = Date.parse(sub.thread.created_at);
  const end = done ? Date.parse(sub.thread.last_activity_at) : now;
  return formatDuration(Math.max(0, end - start));
}

/** Markdown as one plain line, for a preview. */
function plain(md: string): string {
  return md
    .replace(/```[\s\S]*?```/g, " ")
    .replace(/[`*_#>[\]]/g, "")
    .replace(/\(https?:[^)]*\)/g, "")
    .replace(/\s+/g, " ")
    .trim();
}

function Avatar({ sub, className }: { sub: Subagent; className?: string }) {
  const p = useProvider(sub.thread.model);
  return (
    <span className={cn("relative flex size-6 shrink-0 items-center justify-center rounded-full border bg-background", className)}>
      {p.kind ? <ProviderIcon kind={p.kind} label={p.label} className="size-3.5" /> : <BotIcon className="size-3.5 text-muted-foreground" />}
      <span aria-hidden className={cn("absolute -right-0.5 -bottom-0.5 size-2 rounded-full ring-2 ring-background", dot(sub.status))} />
    </span>
  );
}

function useOpen() {
  const navigate = useNavigate();
  return (t: Pick<Thread, "id" | "project">) =>
    void navigate({ to: "/projects/$projectId/threads/$threadId", params: { projectId: t.project, threadId: t.id } });
}

/** One sub-agent in its parent's timeline (T3 Code's SubagentTimelineLink). */
export function SubagentRow({ sub }: { sub: Subagent }) {
  const open = useOpen();
  const elapsed = useElapsed(sub);
  const title = sub.thread.title.replace(/^Subagent:\s*/i, "") || "Sub-agent";
  const second = sub.answer ? plain(sub.answer) : sub.failure ? sub.failure : sub.status === "waiting" ? "Waiting on a person" : statusLabel(sub.status);
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <button
            type="button"
            aria-label={`Open ${title}`}
            onClick={() => open(sub.thread)}
            className="group flex w-full cursor-pointer items-center gap-2.5 rounded-lg px-2 py-1.5 text-left hover:bg-accent/60"
          />
        }
      >
        <Avatar sub={sub} />
        <span className="min-w-0 flex-1">
          <span className="block truncate text-xs font-medium text-foreground">{title}</span>
          <span className="block truncate text-xs text-muted-foreground">{second}</span>
        </span>
        <span className={cn("shrink-0 text-xs", sub.status === "failed" ? "text-destructive-foreground" : "text-muted-foreground")}>
          {statusLabel(sub.status)}
        </span>
        <span className="shrink-0 text-xs text-muted-foreground tabular-nums">{elapsed}</span>
        <ChevronRightIcon className="size-3.5 shrink-0 text-muted-foreground" aria-hidden />
      </TooltipTrigger>
      <TooltipPopup side="top" align="start" className="max-w-sm">
        <SubagentCard sub={sub} elapsed={elapsed} />
      </TooltipPopup>
    </Tooltip>
  );
}

/** A sub-agent's hover card (T3 Code's SubagentTooltipContent). */
function SubagentCard({ sub, elapsed }: { sub: Subagent; elapsed: string }) {
  const p = useProvider(sub.thread.model);
  const Icon = sub.status === "done" ? CheckIcon : sub.status === "failed" ? CircleXIcon : sub.status === "cancelled" ? CircleSlashIcon : CircleDashedIcon;
  return (
    <div data-testid="subagent-card" className="flex flex-col gap-1.5 py-0.5 text-xs">
      <span className="flex items-center gap-1.5">
        {p.kind ? <ProviderIcon kind={p.kind} label={p.label} className="size-3.5" /> : <BotIcon className="size-3.5" aria-hidden />}
        <span className="font-medium">{sub.thread.model ?? "Default model"}</span>
        {sub.thread.effort && <span className="text-muted-foreground">· {sub.thread.effort}</span>}
        {p.label && p.kind && <span className="text-muted-foreground">· {p.label}</span>}
      </span>
      <span className="flex items-center gap-1.5">
        <Icon className={cn("size-3.5", sub.status === "failed" && "text-destructive-foreground", sub.status === "done" && "text-success-foreground")} aria-hidden />
        <span>{sub.status === "waiting" ? "Waiting on a person" : statusLabel(sub.status)}</span>
        <span className="text-muted-foreground tabular-nums">· {elapsed}</span>
        {sub.machines.length > 0 && (
          <span className="text-muted-foreground">
            · {sub.machines.length} {sub.machines.length === 1 ? "machine" : "machines"}
          </span>
        )}
      </span>
      {(sub.answer || sub.failure) && (
        <span className="line-clamp-6 whitespace-pre-line text-muted-foreground">{sub.answer ? plain(sub.answer) : sub.failure}</span>
      )}
    </div>
  );
}

/** "2 working · 1 done · 1 failed" (T3 Code's group summary). */
export function groupSummary(subs: Subagent[]): string {
  const n = (f: (s: SubagentStatus) => boolean) => subs.filter((s) => f(s.status)).length;
  const parts = [
    [n((s) => s === "running" || s === "waiting"), "working"],
    [n((s) => s === "done"), "done"],
    [n((s) => s === "failed"), "failed"],
    [n((s) => s === "cancelled"), "stopped"],
  ] as const;
  return parts
    .filter(([k]) => k > 0)
    .map(([k, label]) => `${k} ${label}`)
    .join(" · ");
}

/**
 * The sub-agents a turn started, by the IDs its `agent_spawn` calls
 * returned: one row each, or several as one row that opens to them,
 * faded once none is at work (T3 Code's V2SubagentGroup).
 */
export function SubagentRows({ ids }: { ids: string[] }) {
  // Whose they are: the first one's parent (rows of a side chat's are the side chat's).
  const first = useQuery({ ...threadQuery(ids[0] ?? ""), enabled: ids.length > 0 });
  const parent = first.data?.thread.spawned_by ?? "";
  const all = useQuery({ ...subagentsQuery(parent), enabled: !!parent }).data ?? [];
  const subs = ids.map((id) => all.find((s) => s.thread.id === id)).filter((s): s is Subagent => !!s);
  const [open, setOpen] = useState(false);
  if (subs.length === 0) return null;
  if (subs.length === 1) return <SubagentRow sub={subs[0]} />;
  const active = subs.some((s) => !settled(s.status));
  return (
    <div className={cn(!open && !active && "opacity-55 hover:opacity-100")}>
      <button
        type="button"
        aria-expanded={open}
        onClick={() => setOpen((o) => !o)}
        className="flex w-full cursor-pointer items-center gap-2.5 rounded-lg px-2 py-1.5 text-left hover:bg-accent/60"
      >
        <span className="flex shrink-0 -space-x-2">
          {subs.slice(0, 3).map((s) => (
            <Avatar key={s.thread.id} sub={s} />
          ))}
        </span>
        {subs.length > 3 && <span className="text-xs text-muted-foreground">+{subs.length - 3}</span>}
        <span className="min-w-0 flex-1 truncate text-xs">
          <span className="font-medium text-foreground">{subs.length} subagents</span>
          <span className="text-muted-foreground"> · {groupSummary(subs)}</span>
        </span>
        <ChevronRightIcon className={cn("size-3.5 shrink-0 text-muted-foreground transition-transform", open && "rotate-90")} aria-hidden />
      </button>
      {open && (
        <div className="ml-4 border-l pl-2">
          {subs.map((s) => (
            <SubagentRow key={s.thread.id} sub={s} />
          ))}
        </div>
      )}
    </div>
  );
}

/** Atop a sub-agent's timeline: whose it is (T3 Code's "Subagent of" divider). */
export function SubagentOf({ thread: t }: { thread: Thread }) {
  const open = useOpen();
  const parent = useQuery({ ...threadQuery(t.spawned_by ?? ""), enabled: !!t.spawned_by });
  if (!t.spawned_by) return null;
  const title = parent.data?.thread.title || "Parent thread";
  return (
    <div className="mb-4 flex items-center gap-3 text-2xs text-muted-foreground">
      <span className="h-px flex-1 bg-border" />
      <BotIcon className="size-3.5 shrink-0" aria-hidden />
      <span className="truncate">Subagent of · {title}</span>
      <button
        type="button"
        className="shrink-0 cursor-pointer underline-offset-2 hover:text-foreground hover:underline"
        onClick={() => open({ id: t.spawned_by!, project: parent.data?.thread.project ?? t.project })}
      >
        Open parent thread
      </button>
      <span className="h-px flex-1 bg-border" />
    </div>
  );
}

/** Over a sub-agent's composer: its model and where it is, and the way back (T3 Code's subagent bar). */
export function SubagentBar({ thread: t }: { thread: Thread }) {
  const open = useOpen();
  const subs = useQuery({ ...subagentsQuery(t.spawned_by ?? ""), enabled: !!t.spawned_by }).data ?? [];
  const parent = useQuery({ ...threadQuery(t.spawned_by ?? ""), enabled: !!t.spawned_by });
  const p = useProvider(t.model);
  const me = subs.find((s) => s.thread.id === t.id);
  if (!t.spawned_by) return null;
  return (
    <div className="mx-auto mb-2 flex w-full max-w-(--chat-content-max-width) items-center gap-2 px-5 text-xs text-muted-foreground" role="status">
      {p.kind ? <ProviderIcon kind={p.kind} label={p.label} className="size-3.5" /> : <BotIcon className="size-3.5" aria-hidden />}
      <span className="truncate">{t.model ?? "Default model"}</span>
      {me && (
        <>
          <span aria-hidden>·</span>
          <span className={cn(me.status === "failed" && "text-destructive-foreground")}>
            <MeElapsed sub={me} />
          </span>
        </>
      )}
      <Button
        size="xs"
        variant="ghost"
        className="ml-auto"
        onClick={() => open({ id: t.spawned_by!, project: parent.data?.thread.project ?? t.project })}
      >
        <ArrowUpLeftIcon className="size-3.5" aria-hidden /> Open parent
      </Button>
    </div>
  );
}

/** "Working 1m 2s", "Completed in 3m" (T3 Code's formatProviderSubagentStatus). */
function MeElapsed({ sub }: { sub: Subagent }) {
  const elapsed = useElapsed(sub);
  switch (sub.status) {
    case "running":
      return <>Working {elapsed}</>;
    case "waiting":
      return <>Waiting</>;
    case "done":
      return <>Completed in {elapsed}</>;
    case "failed":
      return <>Failed</>;
    case "cancelled":
      return <>Cancelled</>;
  }
}

/** At the end of the parent's timeline: the sub-agents that wait on a person, each to open (T3 Code's childInputNowItem). */
export function SubagentsNeedYou({ parent }: { parent: string }) {
  const open = useOpen();
  const waiting = (useQuery(subagentsQuery(parent)).data ?? []).filter((s) => s.status === "waiting");
  if (waiting.length === 0) return null;
  const approval = waiting.every((s) => s.thread.waiting_on === "approval");
  const question = waiting.every((s) => s.thread.waiting_on === "question");
  const Icon = approval ? ShieldQuestionIcon : MessageCircleIcon;
  const head =
    waiting.length > 1 ? `${waiting.length} subagents need you` : approval ? "Subagent needs approval" : question ? "Subagent needs input" : "Subagent needs you";
  return (
    <div role="alert" className="flex flex-wrap items-center gap-x-2 gap-y-1 rounded-xl border border-info/32 bg-info/6 px-3 py-2 text-xs">
      <Icon className="size-3.5 shrink-0 text-info-foreground" aria-hidden />
      <span className="font-medium text-foreground">{head}:</span>
      {waiting.map((s, i) => (
        <span key={s.thread.id} className="flex items-center gap-1">
          <button type="button" className="cursor-pointer text-foreground underline underline-offset-2" onClick={() => open(s.thread)}>
            {s.thread.title}
          </button>
          <Button size="xs" variant="ghost" onClick={() => open(s.thread)}>
            {s.thread.waiting_on === "question" ? "Open question" : "Open approval"}
          </Button>
          {i < waiting.length - 1 && <span aria-hidden>·</span>}
        </span>
      ))}
    </div>
  );
}


/**
 * Over the parent's composer: each pending approval of its sub-agents, at
 * any depth, to decide here (T3 Code's ChildThreadApprovals).
 */
export function SubagentApprovals({ parent, depth = 1 }: { parent: string; depth?: number }) {
  const subs = useQuery(subagentsQuery(parent)).data ?? [];
  return subs
    .filter((s) => !settled(s.status) && s.thread.id !== parent)
    .map((s) => (
      <div key={s.thread.id} className="contents">
        {s.status === "waiting" && s.thread.waiting_on === "approval" && <ChildApprovals sub={s} />}
        {/* Sub-agents go at most three deep. */}
        {depth < 3 && <SubagentApprovals parent={s.thread.id} depth={depth + 1} />}
      </div>
    ));
}

function ChildApprovals({ sub }: { sub: Subagent }) {
  const qc = useQueryClient();
  const child = useQuery({ ...threadQuery(sub.thread.id), refetchInterval: 3_000 });
  const decide = useMutation({
    mutationFn: (d: { approval: Approval; decision: "approve" | "deny"; remember: boolean }) =>
      call(
        api.POST("/v1/threads/{id}/approvals/{approval}", {
          params: { path: { id: sub.thread.id, approval: d.approval.id } },
          body: { decision: d.decision, remember: d.remember },
        }),
      ),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ["thread", sub.thread.id] });
      void qc.invalidateQueries({ queryKey: ["threads", "subagents"] });
    },
    onError: (e) => notify(`Deciding for ${sub.thread.title}: ${errorMessage(e)}`),
  });
  const pending = child.data?.pending_approvals ?? [];
  if (pending.length === 0) return null;
  return (
    <ApprovalPanel
      from={sub.thread.title}
      pending={pending}
      deciding={decide.isPending}
      decide={(approval, decision, remember) => decide.mutate({ approval, decision, remember })}
    />
  );
}
