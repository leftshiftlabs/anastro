import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { ArchiveIcon, GitForkIcon, Link2Icon, PanelRightIcon, RotateCwIcon } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { useMachineAction } from "@/api/machines";
import { entriesQuery, machinesQuery, threadQuery } from "@/api/queries";
import { entryId, loadOlder, useThreadEvents } from "@/api/threads";
import type { Approval, Branch, Machine, ThreadDetail } from "@/api/types";
import { Composer, type Message } from "@/components/chat/composer";
import { ApprovalCard, Timeline } from "@/components/chat/timeline";
import { MachineChip, ResumingBanner } from "@/components/machine";
import { notify } from "@/components/notices";
import { Button } from "@/components/ui/button";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "@/components/ui/menu";
import { Rows } from "@/components/ui/skeleton";
import { Tooltip, TooltipPopup, TooltipTrigger } from "@/components/ui/tooltip";
import { type RawEntry, items as toItems, type ToolCall } from "@/lib/entries";
import { ago } from "@/lib/format";
import { useUi } from "@/lib/store";
import { rows as toRows } from "@/lib/turns";
import { cn } from "@/lib/utils";

const busy = (s: ThreadDetail["thread"]["status"]) => s === "running" || s === "waiting" || s === "starting";

export function ThreadView({ projectId, threadId }: { projectId: string; threadId: string }) {
  const qc = useQueryClient();
  const navigate = useNavigate();
  const detail = useQuery(threadQuery(threadId));
  const entries = useQuery({ ...entriesQuery(threadId), enabled: detail.isSuccess });
  const machines = useQuery(machinesQuery({ thread: threadId }));
  const attached = useMemo(() => (machines.data ?? []).filter((m) => m.state !== "destroyed"), [machines.data]);
  const [model, setModel] = useState<string | null>(null);

  // Follow the log from where the first page ended; a new branch starts a new stream.
  const conversation = detail.data?.conversation_id;
  const [after, setAfter] = useState<{ conversation?: number | null; entry?: number }>();
  useEffect(() => {
    if (!entries.isSuccess || (after !== undefined && after.conversation === conversation)) return;
    setAfter({ conversation, entry: entries.data.entries[0] ? entryId(entries.data.entries[0]) : 0 });
  }, [entries.isSuccess, entries.data, conversation, after]);
  const live = useThreadEvents(threadId, after?.entry, after !== undefined && detail.data?.thread.status !== "archived");

  // Show an attached machine in the inspector when nothing else is.
  const { inspector, inspect, panel, setPanel } = useUi();
  useEffect(() => {
    if (attached.length > 0 && !attached.some((m) => m.id === inspector.machine)) inspect(inspector.tab, attached[0].id);
  }, [attached, inspector.machine, inspector.tab, inspect]);

  // When it started working, for "Working for 12s".
  const status = detail.data?.thread.status;
  const since = useRef<number | undefined>(undefined);
  if (status && busy(status)) since.current ??= Date.now();
  else since.current = undefined;

  const refresh = () => {
    void qc.invalidateQueries({ queryKey: ["thread", threadId] });
    void qc.invalidateQueries({ queryKey: ["threads"] });
  };
  const failed = (what: string) => (e: Error) => notify(`${what}: ${e.message}`);

  const send = (m: Message) => {
    const path = { id: threadId };
    const request_id = crypto.randomUUID();
    const extra = {
      ...(m.attachments.length ? { attachments: m.attachments.map(({ name, media_type, data }) => ({ name, media_type, data })) } : {}),
      ...(m.model && m.model !== detail.data?.thread.model ? { model: m.model } : {}),
    };
    const out =
      m.mode === "send"
        ? call(api.POST("/v1/threads/{id}/messages", { params: { path }, body: { message: m.text, request_id, ...extra } }))
        : call(
            api.POST("/v1/threads/{id}/steer", {
              params: { path },
              body: { message: m.text, mode: m.mode === "steer" ? "next_round" : m.mode, request_id, ...extra },
            }),
          );
    return out.then(refresh);
  };
  const decide = useMutation({
    mutationFn: (d: { approval: Approval; decision: "approve" | "deny"; remember: boolean }) =>
      call(
        api.POST("/v1/threads/{id}/approvals/{approval}", {
          params: { path: { id: threadId, approval: d.approval.id } },
          body: { decision: d.decision, remember: d.remember },
        }),
      ),
    onSuccess: refresh,
    onError: failed("Deciding"),
  });
  const rollback = useMutation({
    mutationFn: (to: { entry: number; branch?: number }) =>
      call(
        api.POST("/v1/threads/{id}/rollback", {
          params: { path: { id: threadId } },
          body: { to_entry: to.entry, branch: to.branch },
        }),
      ),
    onSuccess: refresh,
    onError: failed("Rolling back"),
  });
  const fork = useMutation({
    mutationFn: (at: number) =>
      call(api.POST("/v1/threads/{id}/fork", { params: { path: { id: threadId } }, body: { at_entry: at } })),
    onSuccess: (f) => {
      void qc.invalidateQueries({ queryKey: ["threads"] });
      void navigate({ to: "/projects/$projectId/threads/$threadId", params: { projectId, threadId: f.thread.thread.id } });
    },
    onError: failed("Forking"),
  });
  const control = useMutation({
    mutationFn: (op: "abort" | "retry" | "archive"): Promise<unknown> => {
      const params = { params: { path: { id: threadId } } };
      if (op === "abort") return call(api.POST("/v1/threads/{id}/abort", params));
      if (op === "retry") return call(api.POST("/v1/threads/{id}/retry", params));
      return call(api.POST("/v1/threads/{id}/archive", params));
    },
    onSuccess: refresh,
    onError: failed("Thread"),
  });

  const raw = useMemo(() => (entries.data?.entries ?? []).map((e) => e.entry as unknown as RawEntry), [entries.data]);
  const rows = useMemo(
    () => toRows(toItems(raw, live), !!status && busy(status)),
    [raw, live, status],
  );

  if (detail.isPending)
    return (
      <div className="p-4">
        <Rows n={4} />
      </div>
    );
  if (detail.isError) return <div className="p-6 text-muted-foreground">{detail.error.message}</div>;
  const d = detail.data;
  const t = d.thread;
  const archived = t.status === "archived";
  const latest = raw.reduce((max, e) => Math.max(max, e.id), 0);
  const shown = new Set(rows.flatMap((r) => (r.kind === "approval" ? [r.approval.id] : [])));
  const byName = new Map(attached.map((m) => [m.name, m]));
  const openDiff = (c: ToolCall) => {
    const ref = String(c.args.machine ?? "");
    const m = byName.get(ref) ?? attached.find((x) => x.id === ref);
    if (m) inspect("diff", m.id);
  };
  const actions = archived
    ? { openDiff }
    : {
        rollback: (entry: number) => {
          if (confirm("Roll the conversation and its machines back to here? Later turns stay as a side branch."))
            rollback.mutate({ entry });
        },
        fork: (entry: number) => fork.mutate(entry),
        openDiff,
      };

  return (
    <>
      <header className="flex h-(--workspace-topbar-height) shrink-0 items-center gap-2 border-b px-4">
        <h1 className="min-w-0 truncate text-sm font-medium">{t.title || "Untitled"}</h1>
        <StatusPill status={t.status} />
        <div className="ml-2 flex min-w-0 flex-1 items-center gap-1.5 overflow-x-auto">
          {attached.map((m) => (
            <MachineChip key={m.id} machine={m} />
          ))}
          {!archived && <AttachMachine projectId={projectId} threadId={threadId} />}
        </div>
        {t.status === "failed" && (
          <Button variant="outline" size="xs" onClick={() => control.mutate("retry")}>
            <RotateCwIcon /> Retry
          </Button>
        )}
        {!archived && latest > 0 && (
          <HeaderAction label="Fork from the latest entry" onClick={() => fork.mutate(latest)}>
            <GitForkIcon />
          </HeaderAction>
        )}
        {!archived && (
          <HeaderAction
            label="Archive"
            onClick={() => confirm("Archive this thread? Its machines are detached and stopped.") && control.mutate("archive")}
          >
            <ArchiveIcon />
          </HeaderAction>
        )}
        <HeaderAction label={panel.open ? "Hide the panel" : "Show the panel"} onClick={() => setPanel({ open: !panel.open })}>
          <PanelRightIcon />
        </HeaderAction>
      </header>
      <ResumingBanner machines={attached} />
      {entries.isPending ? (
        <div className="mx-auto w-full max-w-(--chat-content-max-width) flex-1 px-5 pt-6">
          <Rows n={4} />
        </div>
      ) : entries.isError ? (
        <p className="flex-1 p-6 text-muted-foreground">{errorMessage(entries.error)}</p>
      ) : (
        <Timeline
          rows={rows}
          pending={d.pending_approvals}
          decide={(approval, decision, remember) => decide.mutate({ approval, decision, remember })}
          workingSince={status && busy(status) && t.status !== "waiting" ? since.current : undefined}
          {...actions}
          before={
            <>
              {entries.data?.next_before != null && (
                <div className="mb-4 text-center">
                  <Button size="xs" variant="ghost-muted" onClick={() => void loadOlder(qc, threadId, entries.data!.next_before!)}>
                    Load earlier messages
                  </Button>
                </div>
              )}
              {d.branches.map((b) => (
                <SideBranch
                  key={b.conversation_id}
                  threadId={threadId}
                  branch={b}
                  restore={archived ? undefined : (entry) => rollback.mutate({ entry, branch: b.conversation_id })}
                />
              ))}
            </>
          }
          after={
            <div className="mt-4 space-y-3">
              {d.pending_approvals
                .filter((a) => a.status === "pending" && !shown.has(a.id))
                .map((a) => (
                  <ApprovalCard
                    key={a.id}
                    approval={a}
                    decide={(approval, decision, remember) => decide.mutate({ approval, decision, remember })}
                  />
                ))}
              {live?.generation?.retry && (
                <p className="rounded-xl border border-warning/32 bg-warning-surface px-3 py-2 text-xs text-warning-foreground" role="status">
                  The model call failed, retrying {ago(live.generation.retry.at)}: {live.generation.retry.error}
                </p>
              )}
              {t.status === "failed" && d.run_failure && (
                <p className="rounded-xl border border-destructive/32 bg-error-surface px-3 py-2 text-xs text-destructive-foreground">
                  The last run ended without an answer: {d.run_failure}
                </p>
              )}
            </div>
          }
        />
      )}
      {!archived && (
        <Composer
          draftKey={threadId}
          running={busy(t.status)}
          model={model ?? t.model ?? null}
          onModel={setModel}
          onSend={send}
          onStop={() => control.mutate("abort")}
          footer={
            <span className="px-1.5 text-xs text-muted-foreground" title="What the thread may do without asking (§14.4)">
              {t.access === "full" ? "Full access" : "Supervised"}
            </span>
          }
        />
      )}
    </>
  );
}

const pills: Partial<Record<ThreadDetail["thread"]["status"], [string, string]>> = {
  running: ["Working", "text-primary"],
  starting: ["Starting", "text-primary"],
  waiting: ["Waiting for approval", "text-warning-foreground"],
  failed: ["Failed", "text-destructive-foreground"],
  archived: ["Archived", "text-muted-foreground"],
};

function StatusPill({ status }: { status: ThreadDetail["thread"]["status"] }) {
  const pill = pills[status];
  if (!pill) return null;
  return (
    <span className={cn("flex shrink-0 items-center gap-1.5 text-xs", pill[1])}>
      {(status === "running" || status === "starting") && <span className="size-1.5 animate-status-pulse rounded-full bg-current" />}
      {pill[0]}
    </span>
  );
}

function HeaderAction({ label, onClick, children }: { label: string; onClick(): void; children: React.ReactNode }) {
  return (
    <Tooltip>
      <TooltipTrigger render={<Button variant="ghost" size="icon-xs" aria-label={label} onClick={onClick} />}>{children}</TooltipTrigger>
      <TooltipPopup>{label}</TooltipPopup>
    </Tooltip>
  );
}

/** Turns a rollback left behind, collapsed (§15.3). */
function SideBranch({ threadId, branch, restore }: { threadId: string; branch: Branch; restore?: (entry: number) => void }) {
  const [open, setOpen] = useState(false);
  const entries = useQuery({ ...entriesQuery(threadId, branch.conversation_id), enabled: open });
  const rows = useMemo(
    () =>
      toRows(
        toItems(
          (entries.data?.entries ?? [])
            .map((e) => e.entry as unknown as RawEntry)
            .filter((e) => e.id > branch.left_at_entry),
        ),
        false,
      ),
    [entries.data, branch.left_at_entry],
  );
  return (
    <details
      className="mb-4 rounded-2xl border border-dashed border-muted-foreground/40 px-3 py-2 text-muted-foreground"
      onToggle={(e) => setOpen(e.currentTarget.open)}
    >
      <summary className="cursor-pointer text-xs">Side branch, rolled back to entry {branch.left_at_entry}</summary>
      <div className="mt-3 opacity-80">
        {entries.isPending ? (
          <Rows n={2} />
        ) : (
          <ol className="flex flex-col gap-3">
            {rows.map((r) =>
              r.kind === "user" || r.kind === "text" ? (
                <li key={r.id} className={cn("flex items-center gap-2 text-sm", r.kind === "user" && "justify-end")}>
                  <span className={cn("line-clamp-3", r.kind === "user" && "rounded-2xl bg-message px-3 py-1.5")}>{r.text}</span>
                  {restore && (
                    <Button size="micro" variant="ghost-muted" onClick={() => restore(r.entry)}>
                      Roll forward to here
                    </Button>
                  )}
                </li>
              ) : null,
            )}
          </ol>
        )}
      </div>
    </details>
  );
}

/** Hand an unattached machine in the project to this thread (§14.3). */
function AttachMachine({ projectId, threadId }: { projectId: string; threadId: string }) {
  const machines = useQuery(machinesQuery({ project: projectId, attached: false }));
  const act = useMachineAction();
  const free = (machines.data ?? []).filter((m: Machine) => m.state !== "destroyed" && m.desired_state !== "destroyed");
  if (free.length === 0) return null;
  return (
    <Menu>
      <MenuTrigger render={<Button variant="ghost-muted" size="xs" />}>
        <Link2Icon /> Attach
      </MenuTrigger>
      <MenuPopup align="start">
        {free.map((m) => (
          <MenuItem key={m.id} onClick={() => act.mutate({ kind: "attach", machine: m, thread: threadId })}>
            <span className="font-mono text-xs">{m.name}</span>
            <span className="ml-auto text-xs text-muted-foreground">{m.state}</span>
          </MenuItem>
        ))}
      </MenuPopup>
    </Menu>
  );
}
