import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import {
  ArchiveIcon,
  ChevronDownIcon,
  CircleAlertIcon,
  FolderIcon,
  GitForkIcon,
  HashIcon,
  Link2Icon,
  LinkIcon,
  PanelRightIcon,
  PencilIcon,
  RotateCwIcon,
  Trash2Icon,
  XIcon,
} from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { useMachineAction } from "@/api/machines";
import { entriesQuery, machinesQuery, projectsQuery, threadQuery } from "@/api/queries";
import { entryId, loadOlder, useThreadEvents } from "@/api/threads";
import type { Approval, Branch, Machine, Question, QueuedMessage, ThreadDetail } from "@/api/types";
import { type Access, AccessPicker } from "@/components/chat/access-picker";
import { ApprovalPanel } from "@/components/chat/approval-panel";
import { ClearBanner } from "@/components/chat/clear-banner";
import { ChatDropZone, Composer, type Message } from "@/components/chat/composer";
import { TasksBanner } from "@/components/chat/plan";
import { QuestionPanel } from "@/components/chat/question-panel";
import type { ContextUsage } from "@/components/chat/context-meter";
import { modelsQuery } from "@/components/chat/model-picker";
import { QueuedMessages, type QueuedMessagesHandle } from "@/components/chat/queued-messages";
import { ThreadActivityAnnouncer } from "@/components/chat/thread-activity-announcer";
import { ThreadFindBar } from "@/components/chat/thread-find-bar";
import { Timeline, type TimelineHandle } from "@/components/chat/timeline";
import { ConfirmDialog } from "@/components/confirm";
import { DeleteThreadDialog } from "@/components/delete-thread";
import { MachineChip, ResumingBanner } from "@/components/machine";
import { notify } from "@/components/notices";
import { SideChatsMenu, sideChatDisabledReason, useStartSideChat } from "@/components/side-chat";
import { TerminalDrawerToggle } from "@/components/terminal-drawer";
import { ThreadVisitWatermark } from "@/components/thread-watermark";
import { Alert, AlertAction, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuTrigger } from "@/components/ui/menu";
import { Rows } from "@/components/ui/skeleton";
import { showCopiedNotice } from "@/components/ui/toast";
import { Tooltip, TooltipPopup, TooltipTrigger } from "@/components/ui/tooltip";
import { isClearCommand, parseSideCommand } from "@/lib/composer-menu";
import { machineCalls, type TurnChange, turnChanges } from "@/lib/diff-scopes";
import { bashDetails, contextTokens, type RawEntry, items as toItems, type ToolCall } from "@/lib/entries";
import { onFindRequest, stepFindIndex } from "@/lib/find";
import { runFailureText } from "@/lib/model-errors";
import { ago } from "@/lib/format";
import { useProactiveDiff } from "@/lib/proactive-diff";
import { promptLink } from "@/lib/prompt-links";
import { type Sent, sent, unacknowledged, withSent } from "@/lib/optimistic";
import { useDrafts } from "@/lib/drafts";
import { ALT, MOD, mod, SHIFT } from "@/lib/shortcuts";
import { drawerOf, useUi } from "@/lib/store";
import { capabilitiesOf, type Traits } from "@/lib/traits";
import { closeTerminals, runInTerminal, terminalMachine } from "@/lib/terminals";
import { editDraft, type Row, rows as toRows } from "@/lib/turns";
import { cn } from "@/lib/utils";

/** A rollback waiting for you to confirm it; `edit`, the message of yours to put back in the composer. */
type Undo = { entry: number; edit?: Extract<Row, { kind: "user" }> };

/** How full the context is when sending offers to compact it first. */
const NEARLY_FULL = 0.75;

const busy = (s: ThreadDetail["thread"]["status"]) => s === "running" || s === "waiting" || s === "starting";

export function ThreadView({ projectId, threadId }: { projectId: string; threadId: string }) {
  const qc = useQueryClient();
  const navigate = useNavigate();
  const detail = useQuery(threadQuery(threadId));
  const entries = useQuery({ ...entriesQuery(threadId), enabled: detail.isSuccess });
  const machines = useQuery(machinesQuery({ thread: threadId }));
  const attached = useMemo(() => (machines.data ?? []).filter((m) => m.state !== "destroyed"), [machines.data]);
  const [model, setModel] = useState<string | null>(null);
  const [traits, setTraits] = useState<Traits | null>(null);
  const timeline = useRef<TimelineHandle>(null);
  const [undo, setUndo] = useState<Undo | null>(null);
  const [undoOpen, setUndoOpen] = useState(false);
  const setDraft = useUi((s) => s.setDraft);
  const setFiles = useDrafts((s) => s.setFiles);
  const [find, setFind] = useState({ open: false, query: "", index: 0, focus: 0 });
  const [matches, setMatches] = useState(0);
  // ⌘F finds in the thread rather than the page (T3 Code's chat.find), unless a terminal has the keys.
  useEffect(() => {
    const open = (query?: string) =>
      setFind((f) => ({ ...f, open: true, focus: f.focus + 1, ...(query !== undefined && { query, index: 0 }) }));
    const onKey = (e: KeyboardEvent) => {
      if (e.code !== "KeyF" || !mod(e) || e.shiftKey || e.altKey || e.isComposing) return;
      if (e.target instanceof Element && e.target.closest(".xterm")) return;
      e.preventDefault();
      open();
    };
    window.addEventListener("keydown", onKey);
    const off = onFindRequest(open, threadId);
    return () => {
      window.removeEventListener("keydown", onKey);
      off();
    };
  }, [threadId]);

  // Follow the log from where the first page ended; a new branch starts a new stream.
  const conversation = detail.data?.conversation_id;
  const [after, setAfter] = useState<{ conversation?: number | null; entry?: number }>();
  useEffect(() => {
    if (!entries.isSuccess || (after !== undefined && after.conversation === conversation)) return;
    setAfter({ conversation, entry: entries.data.entries[0] ? entryId(entries.data.entries[0]) : 0 });
  }, [entries.isSuccess, entries.data, conversation, after]);
  const live = useThreadEvents(threadId, after?.entry, after !== undefined && detail.data?.thread.status !== "archived");

  // The panel as this thread left it; then an attached machine in it when it shows none of them.
  const { inspector, showMachine, inspectDiff, panel, setPanel, showThread } = useUi();
  useEffect(() => {
    showThread(threadId);
    return () => showThread(undefined);
  }, [threadId, showThread]);
  useEffect(() => {
    const { machine } = useUi.getState().inspector;
    if (attached.length > 0 && !attached.some((m) => m.id === machine)) showMachine(attached[0].id);
  }, [attached, inspector.machine, showMachine]);
  // A machine's shell lasts while it's attached and running, or in the panel.
  useEffect(() => {
    if (!machines.data) return;
    const running = new Set(attached.filter((m) => m.state === "running").map((m) => m.id));
    const shown = useUi.getState().inspector.machine;
    closeTerminals((thread, machine) => thread !== threadId || running.has(machine) || machine === shown);
  }, [machines.data, attached, threadId]);
  // A shell block in an answer runs in the drawer's terminal: its machine's, the one shown's, or else the first running one's (T3 Code's run in terminal).
  const openDrawer = useUi((s) => s.openDrawer);
  const picked = useUi((s) => drawerOf(s).machine);
  const runOn = terminalMachine(attached, inspector.machine, picked)?.id;
  const runCommand = useCallback(
    (command: string) => {
      if (!runOn) return;
      runInTerminal(threadId, runOn, command);
      openDrawer(runOn);
    },
    [threadId, runOn, openDrawer],
  );

  // When it started working, for "Working for 12s".
  const status = detail.data?.thread.status;
  useProactiveDiff(threadId, status, entries.data?.entries, attached);
  const since = useRef<number | undefined>(undefined);
  if (status && busy(status)) since.current ??= Date.now();
  else since.current = undefined;

  const refresh = () => {
    void qc.invalidateQueries({ queryKey: ["thread", threadId] });
    void qc.invalidateQueries({ queryKey: ["threads"] });
  };
  const failed = (what: string) => (e: Error) => notify(`${what}: ${e.message}`);

  // Editing a queued message (T3 Code's queued-run edit): the composer takes a draft of its own, so the thread's
  // stays as it was, with the attachments the message keeps, by their index in it.
  const [editing, setEditing] = useState<{ thread: string; q: QueuedMessage; keep: number[] } | null>(null);
  const edit = editing?.thread === threadId ? editing : null;
  const draftKey = edit ? `queued-edit:${threadId}:${edit.q.id}` : threadId;
  const queue = useRef<QueuedMessagesHandle>(null);
  const [sending, setSending] = useState<Sent[]>([]);
  const beginEdit = (q: QueuedMessage) => {
    const key = `queued-edit:${threadId}:${q.id}`;
    setDraft(key, q.message);
    setFiles(key, []);
    setEditing({ thread: threadId, q, keep: q.attachments.map((_, i) => i) });
  };
  const endEdit = () => {
    if (!edit) return;
    setDraft(draftKey, "");
    setFiles(draftKey, []);
    setEditing(null);
  };
  const queued = detail.data?.queued;
  // It started before you saved: what you wrote goes back to the thread's own draft, where it isn't lost.
  useEffect(() => {
    if (!edit || !queued || queued.some((q) => q.id === edit.q.id)) return;
    const key = `queued-edit:${threadId}:${edit.q.id}`;
    const text = useUi.getState().drafts[key] ?? "";
    const files = useDrafts.getState().files[key] ?? [];
    if ((text.trim() && text !== edit.q.message) || files.length) {
      const mine = useUi.getState().drafts[threadId] ?? "";
      setDraft(threadId, mine.trim() ? `${mine}\n\n${text}` : text);
      setFiles(threadId, (have) => [...have, ...files]);
      notify("The queued message started before your edit was saved; the edit is back in the composer.");
    }
    setDraft(key, "");
    setFiles(key, []);
    setEditing(null);
  }, [edit, queued, threadId, setDraft, setFiles]);
  const queueOp = async (op: Promise<ThreadDetail | unknown>, what: string) => {
    try {
      const d = await op;
      if (d && typeof d === "object" && "queued" in d) qc.setQueryData(["thread", threadId], d as ThreadDetail);
      else refresh();
    } catch (e) {
      notify(`${what}: ${(e as Error).message}`);
    }
  };
  const queuePath = (q: QueuedMessage) => ({ params: { path: { id: threadId, queued: q.id } } });
  // T3 Code's thread.steerQueuedMessage: ⌘⇧Enter, unless a terminal has the keys.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Enter" || !mod(e) || !e.shiftKey || e.altKey || e.isComposing) return;
      if (e.target instanceof Element && e.target.closest(".xterm")) return;
      if (queue.current?.steerNext(e.repeat)) e.preventDefault();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, []);

  const send = (m: Message) => {
    if (edit) {
      const update = call(
        api.PATCH("/v1/threads/{id}/queue/{queued}", {
          ...queuePath(edit.q),
          body: {
            message: m.text,
            keep_attachments: edit.keep,
            ...(m.attachments.length ? { attachments: m.attachments.map(({ name, media_type, data }) => ({ name, media_type, data })) } : {}),
          },
        }),
      );
      return update.then((d) => {
        qc.setQueryData(["thread", threadId], d);
        setEditing(null);
      });
    }
    // `/clear` and `/side` (or `/btw`) as the whole message are commands, as in T3 Code.
    const side = parseSideCommand(m.text);
    if (side) {
      const reason = sideChatDisabledReason(detail.data, raw.length > 0);
      if (reason) return Promise.reject(new Error(reason));
      if (m.attachments.length) return Promise.reject(new Error("Side chats take text only: remove the attachments, then send it again."));
      return sideChat.start(side.question);
    }
    if (isClearCommand(m.text) && !m.attachments.length) {
      if (status && busy(status)) return Promise.reject(new Error("Stop the thread, or wait for it to finish, to clear its context."));
      return call(api.POST("/v1/threads/{id}/clear", { params: { path: { id: threadId } } })).then((d) => qc.setQueryData(["thread", threadId], d));
    }
    const path = { id: threadId };
    const request_id = crypto.randomUUID();
    const extra = {
      ...(m.attachments.length ? { attachments: m.attachments.map(({ name, media_type, data }) => ({ name, media_type, data })) } : {}),
      ...(m.model && m.model !== detail.data?.thread.model ? { model: m.model } : {}),
      ...(m.effort && m.effort !== detail.data?.thread.effort ? { effort: m.effort } : {}),
      ...(m.fast !== undefined && m.fast !== detail.data?.thread.fast ? { fast: m.fast } : {}),
    };
    const out =
      m.mode === "send"
        ? call(
            api.POST("/v1/threads/{id}/messages", {
              params: { path },
              body: { message: m.text, request_id, ...extra, ...(m.compact ? { compact: true } : {}) },
            }),
          )
        : call(
            api.POST("/v1/threads/{id}/steer", {
              params: { path },
              body: { message: m.text, mode: m.mode === "steer" ? "next_round" : m.mode, request_id, ...extra },
            }),
          );
    // It shows at once, a steer waiting to be read, until the log has it (T3 Code's optimistic messages).
    if (m.mode !== "queue") {
      const after = (entries.data?.entries ?? []).reduce((max, e) => Math.max(max, entryId(e)), 0);
      setSending((s) => [...s, sent(request_id, after, { text: m.text, attachments: m.attachments, steer: m.mode !== "send" })]);
    }
    return out.then(refresh, (e: unknown) => {
      setSending((s) => s.filter((x) => x.id !== request_id));
      throw e;
    });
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
  const respond = useMutation({
    mutationFn: (r: { question: Question; answers: string[][] | "dismiss" }) =>
      call(
        api.POST("/v1/threads/{id}/questions/{question}", {
          params: { path: { id: threadId, question: r.question.id } },
          body: r.answers === "dismiss" ? { dismiss: true } : { answers: r.answers },
        }),
      ),
    onSuccess: refresh,
    onError: failed("Answering"),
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
  const update = useMutation({
    mutationFn: (body: { title?: string; access?: Access }) =>
      call(api.PATCH("/v1/threads/{id}", { params: { path: { id: threadId } }, body })),
    onSuccess: (d) => {
      qc.setQueryData(["thread", threadId], d);
      void qc.invalidateQueries({ queryKey: ["threads"] });
    },
    onError: (e: Error, body) => notify(`${body.access ? "Changing the access mode" : "Renaming the thread"}: ${e.message}`),
  });
  const compact = useMutation({
    mutationFn: () => call(api.POST("/v1/threads/{id}/compact", { params: { path: { id: threadId } }, body: {} })),
    onSuccess: refresh,
    onError: failed("Compacting"),
  });
  // `/clear` (§14.13): the next message starts a fresh session, until you keep the current one.
  const clear = useMutation({
    mutationFn: (op: "clear" | "undo") =>
      call(
        op === "clear"
          ? api.POST("/v1/threads/{id}/clear", { params: { path: { id: threadId } } })
          : api.POST("/v1/threads/{id}/clear/undo", { params: { path: { id: threadId } } }),
      ),
    onSuccess: (d) => qc.setQueryData(["thread", threadId], d),
    onError: (e: Error, op) => {
      notify(`${op === "clear" ? "Clearing the context" : "Keeping the current session"}: ${e.message}`);
      refresh();
    },
  });
  const sideChat = useStartSideChat(threadId);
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
  const waiting = useMemo(() => unacknowledged(rows, sending), [rows, sending]);
  useEffect(() => {
    if (waiting.length < sending.length) setSending(waiting);
  }, [waiting, sending]);
  const shown = useMemo(() => withSent(rows, waiting), [rows, waiting]);
  const history = useMemo(() => rows.flatMap((r) => (r.kind === "user" ? [r.text] : [])), [rows]);
  const lastError = useMemo(() => rows.findLast((r) => r.kind === "text")?.error, [rows]);
  const changes = useMemo(
    () =>
      turnChanges(
        rows.flatMap((r) => (r.kind === "user" ? [r.entry] : [])),
        attached.map((m) => ({ id: m.id, name: m.name, calls: machineCalls(entries.data?.entries ?? [], m) })),
      ),
    [rows, attached, entries.data],
  );

  const models = useQuery(modelsQuery);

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
  // The meter shows once there's an answer to measure (T3 Code's context window snapshot).
  const usage: ContextUsage = {
    used: contextTokens(raw),
    max: capabilitiesOf(models.data?.data, model ?? t.model)?.context_window ?? null,
    ...(d.usage ? { processed: d.usage.input_tokens + d.usage.output_tokens } : {}),
  };
  const compacting = !!live?.compactions?.length;
  const context = raw.some((e) => e.kind === "pi.assistant")
    ? {
        usage,
        onCompact: () => compact.mutate(),
        compactDisabledReason: compacting ? "Compacting now" : compact.isPending ? "Starting the compaction" : null,
        // Pi compacts on its own past the window less what it keeps in reserve; this is before that.
        nearlyFull: !compacting && usage.used !== null && usage.max !== null && usage.used >= NEARLY_FULL * usage.max,
      }
    : undefined;
  const latest = raw.reduce((max, e) => Math.max(max, e.id), 0);
  /** The entry before one: where editing a message rolls back to. */
  const before = (entry: number) => raw.reduce((max, e) => (e.id < entry && e.id > max ? e.id : max), 0);
  const askUndo = (u: Undo) => {
    setUndo(u);
    setUndoOpen(true);
  };
  // A rollback restores the machines as well as the conversation (§14.7); editing puts the message back in the composer.
  const confirmUndo = () => {
    if (!undo) return;
    const { entry, edit } = undo;
    rollback.mutate(
      { entry },
      {
        onSuccess: () => {
          if (!edit) return;
          const draft = editDraft(edit);
          setDraft(threadId, draft.text);
          setFiles(threadId, draft.files);
        },
      },
    );
  };
  const pendingApprovals = d.pending_approvals.filter((a) => a.status === "pending");
  const pendingQuestions = d.pending_questions.filter((q) => q.status === "pending");
  const tasks = d.todos && (busy(t.status) || d.todos.steps.some((s) => s.status !== "completed")) ? d.todos.steps : undefined;
  const byName = new Map(attached.map((m) => [m.name, m]));
  const openDiff = (c: ToolCall) => {
    const ref = String(c.args.machine ?? "");
    const m = byName.get(ref) ?? attached.find((x) => x.id === ref);
    const details = bashDetails(c);
    if (m && details?.fs_before) inspectDiff(m.id, { from: details.fs_before, to: details.fs_after ?? undefined });
  };
  const openTurnDiff = (c: TurnChange, path?: string) => inspectDiff(c.machine, { from: c.from, to: c.to, path });
  const callChange = (c: ToolCall): TurnChange | undefined => {
    const ref = String(c.args.machine ?? "");
    const m = byName.get(ref) ?? attached.find((x) => x.id === ref);
    const details = bashDetails(c);
    return m && details?.fs_before && details.fs_after && details.fs_before !== details.fs_after
      ? { machine: m.id, name: m.name, from: details.fs_before, to: details.fs_after }
      : undefined;
  };
  const linkTo = (text: string) => promptLink(window.location.origin, text, projectId);
  const actions = archived
    ? { openDiff, openTurnDiff, callChange, promptLink: linkTo }
    : {
        openTurnDiff,
        callChange,
        promptLink: linkTo,
        rollback: (entry: number) => askUndo({ entry }),
        edit: (entry: number) => {
          const row = rows.find((r) => r.kind === "user" && r.entry === entry);
          if (row?.kind === "user") askUndo({ entry: before(entry), edit: row });
        },
        editable: (entry: number) => before(entry) > 0,
        fork: (entry: number) => fork.mutate(entry),
        openDiff,
        ...(runOn && { runInTerminal: runCommand }),
      };

  return (
    <>
      <ThreadVisitWatermark threadId={threadId} />
      <header className="flex h-(--workspace-topbar-height) shrink-0 items-center gap-2 border-b px-4">
        <Breadcrumb
          thread={t}
          onFork={!archived && latest > 0 ? () => fork.mutate(latest) : undefined}
          onArchive={archived ? undefined : () => control.mutate("archive")}
          onRename={archived ? undefined : (title) => update.mutate({ title })}
        />
        <StatusPill status={t.status} asking={pendingQuestions.length > 0 && pendingApprovals.length === 0} />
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
        <SideChatsMenu thread={threadId} />
        <TerminalDrawerToggle />
        <HeaderAction label={panel.open ? "Hide the panel" : "Show the panel"} onClick={() => setPanel({ open: !panel.open })}>
          <PanelRightIcon />
        </HeaderAction>
      </header>
      <ChatDropZone draftKey={draftKey} disabled={archived}>
        <ResumingBanner machines={attached} />
        <ThreadActivityAnnouncer
          status={
            t.status === "failed"
              ? "failed"
              : pendingApprovals.length > 0
                ? "approval"
                : pendingQuestions.length > 0
                  ? "input"
                  : busy(t.status)
                    ? "working"
                    : "idle"
          }
          request={pendingApprovals[0]?.id ?? pendingQuestions[0]?.id ?? null}
          stopped={!!rows.findLast((r) => r.kind === "text" || r.kind === "work")?.stopped}
        />
        <div className="relative flex min-h-0 flex-1 flex-col">
          {t.status === "failed" && d.run_failure && <RunFailureBanner threadId={threadId} failure={d.run_failure} error={lastError} />}
          {find.open && (
            <ThreadFindBar
              query={find.query}
              count={matches}
              index={Math.min(find.index, Math.max(0, matches - 1))}
              focus={find.focus}
              onQuery={(query) => setFind((f) => ({ ...f, query, index: 0 }))}
              onNext={() => setFind((f) => ({ ...f, index: stepFindIndex(f.index, matches, 1) }))}
              onPrevious={() => setFind((f) => ({ ...f, index: stepFindIndex(f.index, matches, -1) }))}
              onClose={() => setFind((f) => ({ ...f, open: false, query: "", index: 0 }))}
            />
          )}
          {entries.isPending ? (
            <div className="mx-auto w-full max-w-(--chat-content-max-width) flex-1 px-5 pt-6">
              <Rows n={4} />
            </div>
          ) : entries.isError ? (
            <p className="flex-1 p-6 text-muted-foreground">{errorMessage(entries.error)}</p>
          ) : (
            <Timeline
              rows={shown}
              pending={pendingApprovals}
              asking={pendingQuestions}
              workingSince={status && busy(status) && t.status !== "waiting" ? since.current : undefined}
              active={busy(t.status) || t.status === "failed"}
              changes={changes}
              handle={timeline}
              find={find.open ? { query: find.query, index: find.index, onCount: setMatches } : undefined}
              endSummary={d.queued.length > 0 ? `${d.queued.length} queued` : null}
              positionKey={threadId}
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
                  {live?.generation?.retry && (
                    <p className="rounded-xl border border-warning/32 bg-warning-surface px-3 py-2 text-xs text-warning-foreground" role="status">
                      The model call failed, retrying {ago(live.generation.retry.at)}: {live.generation.retry.error}
                    </p>
                  )}
                </div>
              }
            />
          )}
        </div>
        {!archived && (
          <Composer
            draftKey={draftKey}
            running={busy(t.status)}
            approving={pendingApprovals.length > 0}
            model={model ?? t.model ?? null}
            onModel={setModel}
            traits={traits ?? { effort: t.effort ?? null, fast: t.fast }}
            onTraits={setTraits}
            context={context}
            onSend={send}
            onStop={() => control.mutate("abort")}
            history={history}
            onPageScroll={(key) => timeline.current?.page(key)}
            footer={<AccessPicker access={t.access} onAccess={(access) => access !== t.access && update.mutate({ access })} />}
            mentions={{ project: projectId, thread: threadId, machines: attached }}
            onNewThread={() => void navigate({ to: "/projects/$projectId", params: { projectId } })}
            sideChat={{ disabledReason: sideChatDisabledReason(d, raw.length > 0) }}
            onClear={!busy(t.status) && raw.length > 0 && !d.clear_pending ? () => clear.mutate("clear") : undefined}
            editing={
              edit
                ? {
                    attachments: edit.keep.map((i) => edit.q.attachments[i]),
                    onRemoveAttachment: (at) => setEditing({ ...edit, keep: edit.keep.filter((_, j) => j !== at) }),
                  }
                : undefined
            }
            onEditQueued={() => queue.current?.editLatest(false) ?? false}
            onResume={
              t.status === "failed" ? () => call(api.POST("/v1/threads/{id}/retry", { params: { path: { id: threadId } } })).then(refresh) : undefined
            }
            banners={
              <>
                {tasks && <TasksBanner steps={tasks} />}
                {d.clear_pending && <ClearBanner onUndo={() => clear.mutate("undo")} undoing={clear.isPending} />}
                <QueuedMessages
                  ref={queue}
                  queued={d.queued}
                  editing={edit?.q.id ?? null}
                  canSteer={busy(t.status)}
                  steerShortcut={`${MOD}${SHIFT}↵`}
                  editShortcut={`${ALT}↑`}
                  onEdit={beginEdit}
                  onCancelEdit={endEdit}
                  onSteer={(q) => queueOp(call(api.POST("/v1/threads/{id}/queue/{queued}/steer", queuePath(q))), "Steering")}
                  onRemove={(q) => queueOp(call(api.DELETE("/v1/threads/{id}/queue/{queued}", queuePath(q))), "Removing from the queue")}
                  onMove={(q, position) =>
                    queueOp(call(api.PATCH("/v1/threads/{id}/queue/{queued}", { ...queuePath(q), body: { position } })), "Moving it in the queue")
                  }
                />
                <ApprovalPanel
                  pending={pendingApprovals}
                  deciding={decide.isPending}
                  decide={(approval, decision, remember) => decide.mutate({ approval, decision, remember })}
                />
                <QuestionPanel
                  pending={pendingQuestions}
                  answering={respond.isPending}
                  answer={(question, answers) => respond.mutate({ question, answers })}
                />
              </>
            }
          />
        )}
      </ChatDropZone>
      <ConfirmDialog
        open={undoOpen}
        onOpenChange={setUndoOpen}
        title={undo?.edit ? "Edit from here?" : "Roll back to here?"}
        description={
          undo?.edit
            ? "Roll the conversation and its machines back to before this message. Your prompt and attachments return to the composer; the later turns stay as a side branch."
            : "Roll the conversation and its machines back to here. The later turns stay as a side branch."
        }
        action={undo?.edit ? "Roll back and edit" : "Roll back"}
        onConfirm={confirmUndo}
      />
    </>
  );
}

/** What renaming to `title` does (T3 Code's resolveRenameCommit): blank is refused, unchanged is nothing. */
export function renameCommit(title: string, original: string): { action: "commit"; title: string } | { action: "reject-empty" } | { action: "noop" } {
  const trimmed = title.trim();
  if (trimmed.length === 0) return { action: "reject-empty" };
  if (trimmed === original) return { action: "noop" };
  return { action: "commit", title: trimmed };
}

/**
 * The thread's place, as T3 Code's header breadcrumb: its project, which
 * opens a new thread there; the thread it was forked from, if any; and its
 * title, which opens the thread's actions, and which a double-click (or
 * "Rename thread") turns into a field: Enter or leaving it saves, Escape doesn't.
 */
function Breadcrumb({
  thread: t,
  onFork,
  onArchive,
  onRename,
}: {
  thread: ThreadDetail["thread"];
  onFork?(): void;
  onArchive?(): void;
  onRename?(title: string): void;
}) {
  const navigate = useNavigate();
  const project = useQuery(projectsQuery).data?.find((p) => p.id === t.project);
  const parent = useQuery({ ...threadQuery(t.forked_from ?? ""), enabled: !!t.forked_from });
  const [archiving, setArchiving] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [menuOpen, setMenuOpen] = useState(false);
  const [renaming, setRenaming] = useState<{ thread: string; title: string } | null>(null);
  const committed = useRef(false);
  const title = t.title || "Untitled";
  const startRename = () => {
    if (!onRename) return;
    committed.current = false;
    setMenuOpen(false);
    setRenaming({ thread: t.id, title: t.title });
  };
  const commitRename = (value: string) => {
    setRenaming(null);
    const r = renameCommit(value, t.title);
    if (r.action === "reject-empty") notify("Thread title cannot be empty");
    else if (r.action === "commit") onRename?.(r.title);
  };
  // Another thread, or one you may no longer rename, ends the edit.
  const editing = renaming?.thread === t.id && onRename ? renaming.title : null;
  const crumb =
    "inline-flex min-w-0 max-w-full cursor-pointer items-center gap-1.5 rounded-sm text-muted-foreground transition-colors hover:text-foreground focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring";
  // A toast says what was copied, as T3 Code's "Thread ID copied".
  const copy = (text: string, what: string) =>
    void (navigator.clipboard?.writeText(text) ?? Promise.reject(new Error("The clipboard isn't available.")))
      .then(() => showCopiedNotice(`${what} copied`, text))
      .catch((e: Error) => notify(`Copying the ${what.toLowerCase()}: ${e.message}`));
  return (
    <nav aria-label="Thread breadcrumb" className="flex min-w-0 shrink items-center gap-2 text-sm">
      {project && (
        <>
          <Tooltip>
            <TooltipTrigger
              render={
                <button
                  type="button"
                  aria-label={`New thread in ${project.name}`}
                  onClick={() => void navigate({ to: "/projects/$projectId", params: { projectId: project.id } })}
                  className={cn(crumb, "shrink")}
                />
              }
            >
              <FolderIcon className="size-3.5 shrink-0" />
              <span className="max-w-40 truncate">{project.name}</span>
            </TooltipTrigger>
            <TooltipPopup side="top">New thread in {project.name}</TooltipPopup>
          </Tooltip>
          <span className="text-muted-foreground/60">/</span>
        </>
      )}
      {t.forked_from && (
        <>
          <Tooltip>
            <TooltipTrigger
              render={
                <button
                  type="button"
                  aria-label={`Open parent thread: ${parent.data?.thread.title ?? "the thread it was forked from"}`}
                  onClick={() =>
                    void navigate({
                      to: "/projects/$projectId/threads/$threadId",
                      params: { projectId: parent.data?.thread.project ?? t.project, threadId: t.forked_from! },
                    })
                  }
                  className={cn(crumb, "shrink-[2]")}
                />
              }
            >
              <span className="max-w-40 truncate">{parent.data?.thread.title || "Parent thread"}</span>
            </TooltipTrigger>
            <TooltipPopup side="top">{parent.data?.thread.title || "The thread this was forked from"}</TooltipPopup>
          </Tooltip>
          <span className="text-muted-foreground/60">/</span>
        </>
      )}
      {editing !== null ? (
        <input
          autoFocus
          aria-label="Thread title"
          className="min-w-0 flex-1 rounded-sm bg-transparent text-sm font-medium text-foreground outline-none ring-1 ring-inset ring-ring/50 focus:ring-ring"
          defaultValue={editing}
          maxLength={200}
          onFocus={(e) => e.currentTarget.select()}
          onBlur={(e) => {
            if (committed.current) return;
            commitRename(e.currentTarget.value);
          }}
          onKeyDown={(e) => {
            if (e.nativeEvent.isComposing || e.keyCode === 229) return;
            if (e.key === "Enter") {
              committed.current = true;
              commitRename(e.currentTarget.value);
            } else if (e.key === "Escape") {
              committed.current = true;
              setRenaming(null);
            }
          }}
        />
      ) : (
        <Menu open={menuOpen} onOpenChange={setMenuOpen}>
          <MenuTrigger
            render={
              <button
                type="button"
                aria-label={`Thread actions for ${title}`}
                title={title}
                onDoubleClick={(e) => {
                  if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
                  startRename();
                }}
                className="group/thread-title inline-flex min-w-0 cursor-pointer items-center gap-1 rounded-sm text-left focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
              />
            }
          >
            <h1 className="min-w-0 truncate font-medium">{title}</h1>
            <ChevronDownIcon className="size-3.5 shrink-0 text-muted-foreground opacity-0 transition-opacity group-hover/thread-title:opacity-100 group-focus-visible/thread-title:opacity-100 group-data-popup-open/thread-title:opacity-100" />
          </MenuTrigger>
          <MenuPopup align="start">
            <MenuItem onClick={() => copy(t.id, "Thread ID")}>
              <HashIcon /> Copy thread ID
            </MenuItem>
            <MenuItem onClick={() => copy(window.location.href, "Link")}>
              <LinkIcon /> Copy link
            </MenuItem>
            {onRename && (
              <>
                <MenuSeparator />
                <MenuItem onClick={startRename}>
                  <PencilIcon /> Rename thread
                </MenuItem>
              </>
            )}
            {onFork && (
              <>
                <MenuSeparator />
                <MenuItem onClick={onFork}>
                  <GitForkIcon /> Fork from latest
                </MenuItem>
              </>
            )}
            {onArchive && (
              <>
                <MenuSeparator />
                <MenuItem disabled={busy(t.status)} onClick={() => setArchiving(true)}>
                  <ArchiveIcon /> Archive thread
                </MenuItem>
              </>
            )}
            {!onArchive && <MenuSeparator />}
            <MenuItem variant="destructive" onClick={() => setDeleting(true)}>
              <Trash2Icon /> Delete thread
            </MenuItem>
          </MenuPopup>
        </Menu>
      )}
      {onArchive && (
        <ConfirmDialog
          open={archiving}
          onOpenChange={setArchiving}
          title="Archive this thread?"
          description="Its machines are detached and stopped."
          action="Archive"
          onConfirm={onArchive}
        />
      )}
      <DeleteThreadDialog thread={t} open={deleting} onOpenChange={setDeleting} />
    </nav>
  );
}

/** Run failures you've dismissed this session, by thread and failure. */
const dismissedFailures = new Set<string>();

/** Why the last run ended without an answer, over the top of the chat until you dismiss it (T3 Code's thread error banner). */
function RunFailureBanner({ threadId, failure, error }: { threadId: string; failure: string; error?: string }) {
  const key = `${threadId}\n${failure}`;
  const [, setDismissed] = useState(0);
  if (dismissedFailures.has(key)) return null;
  return (
    <div className="pointer-events-none absolute inset-x-0 top-0 z-20 flex flex-col">
      <div className="pointer-events-auto mx-auto w-fit max-w-[min(48rem,calc(100%-2rem))] pt-3">
        <Alert variant="error" surface="glass" controlAlignment="first-line">
          <CircleAlertIcon />
          <AlertDescription>
            <Tooltip>
              <TooltipTrigger render={<div className="line-clamp-3" />}>{runFailureText(failure, error)}</TooltipTrigger>
              <TooltipPopup side="top" className="whitespace-pre-wrap">
                {error ?? failure}
              </TooltipPopup>
            </Tooltip>
          </AlertDescription>
          <AlertAction>
            <Button
              variant="ghost"
              size="icon-xs"
              aria-label="Dismiss error"
              onClick={() => {
                dismissedFailures.add(key);
                setDismissed((n) => n + 1);
              }}
            >
              <XIcon />
            </Button>
          </AlertAction>
        </Alert>
      </div>
    </div>
  );
}

const pills: Partial<Record<ThreadDetail["thread"]["status"], [string, string]>> = {
  running: ["Working", "text-primary"],
  starting: ["Starting", "text-primary"],
  waiting: ["Waiting for approval", "text-warning-foreground"],
  failed: ["Failed", "text-destructive-foreground"],
  archived: ["Archived", "text-muted-foreground"],
};

function StatusPill({ status, asking }: { status: ThreadDetail["thread"]["status"]; asking?: boolean }) {
  const pill = status === "waiting" && asking ? (["Waiting for your answer", "text-info-foreground"] as const) : pills[status];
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
