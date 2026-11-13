import { McpInteractions } from "./chat/mcp-interactions";
// Side chats (§14.14), after T3 Code's (MIT; see THIRD_PARTY_NOTICES.md):
// useSideChat, which forks the thread's latest stable point and sends the
// question there, SideChatPane, the right panel's side chat tab, its
// SideChatTabIcon, and the thread details' "Side chats".
import { type QueryClient, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { ExternalLinkIcon, MessagesSquareIcon, Trash2Icon, XIcon } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { entriesQuery, sideChatsQuery, threadQuery } from "@/api/queries";
import { entryId, useThreadEvents } from "@/api/threads";
import type { Approval, Question, ThreadDetail } from "@/api/types";
import { type RawEntry, items as toItems } from "@/lib/entries";
import { sideChatTab, useUi } from "@/lib/store";
import { rows as toRows } from "@/lib/turns";
import { cn } from "@/lib/utils";
import { ApprovalPanel } from "./chat/approval-panel";
import { Composer, type Message } from "./chat/composer";
import { QuestionPanel } from "./chat/question-panel";
import { Timeline, type TimelineHandle } from "./chat/timeline";
import { DeleteThreadDialog } from "./delete-thread";
import { notify } from "./notices";
import { Button } from "./ui/button";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "./ui/menu";
import { Rows } from "./ui/skeleton";
import { Tooltip, TooltipPopup, TooltipTrigger } from "./ui/tooltip";

const busy = (s: ThreadDetail["thread"]["status"]) => s === "running" || s === "waiting" || s === "starting";

export type SideChatState = "needs approval" | "needs input" | "running" | null;

/** What a side chat's tab shows on its icon (T3 Code's sideChatTabState). */
export function sideChatState(d: ThreadDetail | undefined): SideChatState {
  if (!d) return null;
  if (d.pending_approvals.some((a) => a.status === "pending")) return "needs approval";
  if (d.pending_questions.some((q) => q.status === "pending")) return "needs input";
  return busy(d.thread.status) ? "running" : null;
}

/** A side chat's title and state, kept fresh while its tab is open. */
export function useSideChatTab(thread: string | undefined) {
  const d = useQuery({ ...threadQuery(thread ?? ""), enabled: !!thread, refetchInterval: 5_000 });
  return { title: d.data?.thread.title, state: sideChatState(d.data) };
}

/** The tab's icon, with a dot while it works or needs you (T3 Code's SideChatTabIcon). */
export function SideChatTabIcon({ state }: { state: SideChatState }) {
  return (
    <span className="relative flex shrink-0">
      <MessagesSquareIcon className="size-3 shrink-0" />
      {state && (
        <span
          data-side-chat-state={state}
          aria-hidden
          className={cn("absolute -top-0.5 -right-0.5 size-1.5 rounded-full", state === "running" ? "bg-muted-foreground" : "bg-info")}
        />
      )}
    </span>
  );
}

/** Why a thread can't start a side chat now, if it can't. */
export function sideChatDisabledReason(d: ThreadDetail | undefined, hasEntries: boolean): string | null {
  if (!d) return "Side chats are not ready yet. Try again in a moment.";
  if (d.thread.side_of) return "Side chats cannot start side chats.";
  if (d.thread.status === "archived") return "The thread is archived.";
  if (!hasEntries) return "Side chats start after the first message.";
  return null;
}

/**
 * Starts side chats of `parent` (T3 Code's useSideChat): forks its latest
 * stable point, asks `question` there if there is one, and shows the tab.
 */
export function useStartSideChat(parent: string | undefined) {
  const qc = useQueryClient();
  const openSideChat = useUi((s) => s.openSideChat);
  const start = useMutation({
    mutationFn: (question?: string) =>
      call(
        api.POST("/v1/threads/{id}/fork", {
          params: { path: { id: parent! } },
          body: { side_chat: true, ...(question ? { message: question } : {}) },
        }),
      ),
    onSuccess: (f) => {
      qc.setQueryData(["thread", f.thread.thread.id], f.thread);
      void qc.invalidateQueries({ queryKey: ["threads"] });
      openSideChat(f.thread.thread.id);
    },
  });
  return {
    pending: start.isPending,
    start: (question?: string) => (parent && !start.isPending ? start.mutateAsync(question) : Promise.resolve(undefined)),
  };
}

/** The entries a side chat has of its own, after where it forked. */
const ownEntries = (raw: RawEntry[], d: ThreadDetail | undefined) => raw.filter((e) => e.id > (d?.thread.forked_at_entry ?? 0));

/** Close a side chat's tab; one nothing was asked in yet goes too, as T3 Code drops an unused side chat. */
export function closeSideChat(qc: QueryClient, thread: string) {
  useUi.getState().closeTab(sideChatTab(thread).id);
  const d = qc.getQueryData<ThreadDetail>(["thread", thread]);
  const page = qc.getQueryData(entriesQuery(thread).queryKey);
  if (!d || !page || busy(d.thread.status)) return;
  if (ownEntries(page.entries.map((e) => e.entry as unknown as RawEntry), d).some((e) => e.kind === "pi.user")) return;
  void call(api.DELETE("/v1/threads/{id}", { params: { path: { id: thread }, query: { destroy_machines: true } } }))
    .then(() => {
      qc.removeQueries({ queryKey: ["thread", thread] });
      void qc.invalidateQueries({ queryKey: ["threads"] });
      void qc.invalidateQueries({ queryKey: ["machines"] });
    })
    .catch(() => undefined);
}

/** A side chat in the right panel (T3 Code's SideChatPane): its title and actions over its own compact chat. */
export function SideChatPane({ thread }: { thread: string }) {
  const timeline = useRef<TimelineHandle>(null);
  const qc = useQueryClient();
  const navigate = useNavigate();
  const detail = useQuery(threadQuery(thread));
  const entries = useQuery({ ...entriesQuery(thread), enabled: detail.isSuccess });
  const [deleting, setDeleting] = useState(false);
  const conversation = detail.data?.conversation_id;
  const [after, setAfter] = useState<{ conversation?: number | null; entry?: number }>();
  useEffect(() => {
    if (!entries.isSuccess || (after !== undefined && after.conversation === conversation)) return;
    setAfter({ conversation, entry: entries.data.entries[0] ? entryId(entries.data.entries[0]) : 0 });
  }, [entries.isSuccess, entries.data, conversation, after]);
  const live = useThreadEvents(thread, after?.entry, after !== undefined && detail.data?.thread.status !== "archived");
  const status = detail.data?.thread.status;
  const raw = useMemo(() => (entries.data?.entries ?? []).map((e) => e.entry as unknown as RawEntry), [entries.data]);
  const rows = useMemo(() => toRows(toItems(ownEntries(raw, detail.data), live), !!status && busy(status)), [raw, detail.data, live, status]);
  const refresh = () => void qc.invalidateQueries({ queryKey: ["thread", thread] });
  const failed = (what: string) => (e: Error) => notify(`${what}: ${e.message}`);
  const decide = useMutation({
    mutationFn: (d: { approval: Approval; decision: "approve" | "deny"; remember: boolean }) =>
      call(
        api.POST("/v1/threads/{id}/approvals/{approval}", {
          params: { path: { id: thread, approval: d.approval.id } },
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
          params: { path: { id: thread, question: r.question.id } },
          body: r.answers === "dismiss" ? { dismiss: true } : { answers: r.answers },
        }),
      ),
    onSuccess: refresh,
    onError: failed("Answering"),
  });
  const abort = useMutation({
    mutationFn: () => call(api.POST("/v1/threads/{id}/abort", { params: { path: { id: thread } } })),
    onSuccess: refresh,
    onError: failed("Stopping"),
  });

  if (detail.isPending)
    return (
      <div className="p-4">
        <Rows n={3} />
      </div>
    );
  if (detail.isError)
    return (
      <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-3 px-5 text-center text-muted-foreground text-xs">
        <p>{errorMessage(detail.error)}</p>
        <Button size="xs" variant="outline" onClick={() => useUi.getState().closeTab(sideChatTab(thread).id)}>
          Close
        </Button>
      </div>
    );
  const d = detail.data;
  const t = d.thread;
  const archived = t.status === "archived";
  const pendingApprovals = d.pending_approvals.filter((a) => a.status === "pending");
  const pendingQuestions = d.pending_questions.filter((q) => q.status === "pending");
  const send = (m: Message) => {
    if (m.mode === "send") timeline.current?.sent();
    const path = { id: thread };
    const extra = m.attachments.length ? { attachments: m.attachments.map(({ name, media_type, data }) => ({ name, media_type, data })) } : {};
    const request_id = crypto.randomUUID();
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
  return (
    <div data-side-chat-pane className="flex min-h-0 flex-1 flex-col">
      <div className="flex h-9 shrink-0 items-center gap-1 border-b pr-1 pl-3">
        <span className="min-w-0 flex-1 truncate text-xs font-medium">{t.title || "Side chat"}</span>
        <PaneAction
          label="Open as a thread"
          onClick={() => void navigate({ to: "/projects/$projectId/threads/$threadId", params: { projectId: t.project, threadId: t.id } })}
        >
          <ExternalLinkIcon />
        </PaneAction>
        <PaneAction label="Delete side chat" onClick={() => setDeleting(true)}>
          <Trash2Icon />
        </PaneAction>
        <PaneAction label="Close side chat" onClick={() => closeSideChat(qc, thread)}>
          <XIcon />
        </PaneAction>
      </div>
      <div className="relative flex min-h-0 flex-1 flex-col">
        {entries.isPending ? (
          <div className="p-4">
            <Rows n={3} />
          </div>
        ) : rows.length === 0 ? (
          <p className="m-auto max-w-64 px-5 text-center text-muted-foreground text-xs">
            Ask a side question. The agent here sees the thread up to where this side chat started; the thread keeps working.
          </p>
        ) : (
          <Timeline
            rows={rows}
            handle={timeline}
            positionKey={`side:${thread}`}
            pending={pendingApprovals}
            asking={pendingQuestions}
            working={busy(t.status) && t.status !== "waiting"}
            active={busy(t.status) || t.status === "failed"}
            before={<p className="mb-4 text-center text-muted-foreground text-xs">Side chat from the thread at this point</p>}
          />
        )}
      </div>
      {!archived && (
        <Composer
          draftKey={thread}
          running={busy(t.status)}
          approving={pendingApprovals.length > 0}
          placeholder="Ask a side question"
          onSend={send}
          onPageScroll={(key) => timeline.current?.page(key)}
          onStop={() => abort.mutate()}
          banners={
            <>
              <ApprovalPanel
                pending={pendingApprovals}
                deciding={decide.isPending}
                decide={(approval, decision, remember) => decide.mutate({ approval, decision, remember })}
              />
              <McpInteractions thread={thread} />
              <QuestionPanel pending={pendingQuestions} answering={respond.isPending} answer={(question, answers) => respond.mutate({ question, answers })} />
            </>
          }
        />
      )}
      <DeleteThreadDialog
        thread={t}
        sideChat
        open={deleting}
        onOpenChange={setDeleting}
        onDeleted={() => useUi.getState().closeTab(sideChatTab(thread).id)}
      />
    </div>
  );
}

function PaneAction({ label, onClick, children }: { label: string; onClick(): void; children: React.ReactNode }) {
  return (
    <Tooltip>
      <TooltipTrigger render={<Button variant="ghost" size="icon-xs" aria-label={label} onClick={onClick} />}>{children}</TooltipTrigger>
      <TooltipPopup side="bottom">{label}</TooltipPopup>
    </Tooltip>
  );
}

/** The thread's side chats, in its header once it has some (T3 Code's thread details "Side chats"): each opens its tab. */
export function SideChatsMenu({ thread }: { thread: string }) {
  const list = useQuery(sideChatsQuery(thread));
  const openSideChat = useUi((s) => s.openSideChat);
  const chats = list.data ?? [];
  if (chats.length === 0) return null;
  const working = chats.filter((t) => busy(t.status)).length;
  const label = working > 0 ? `Side chats · ${working} running` : "Side chats";
  return (
    <Menu>
      <Tooltip>
        <TooltipTrigger
          render={<MenuTrigger render={<Button variant="ghost-muted" size="xs" aria-label={label} />} />}
        >
          <MessagesSquareIcon /> {chats.length}
          {working > 0 && <span className="size-1.5 animate-status-pulse rounded-full bg-current" />}
        </TooltipTrigger>
        <TooltipPopup side="bottom">{label}</TooltipPopup>
      </Tooltip>
      <MenuPopup align="end">
        {chats.map((t) => (
          <MenuItem key={t.id} onClick={() => openSideChat(t.id)}>
            <MessagesSquareIcon />
            <span className="max-w-64 truncate">{t.title || "Side chat"}</span>
            <span className="ml-auto pl-3 text-xs text-muted-foreground">{t.status === "waiting" ? "needs you" : busy(t.status) ? "running" : ""}</span>
          </MenuItem>
        ))}
      </MenuPopup>
    </Menu>
  );
}
