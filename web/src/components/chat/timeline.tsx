import {
  BrainIcon,
  CheckIcon,
  ChevronDownIcon,
  ChevronRightIcon,
  CircleAlertIcon,
  CopyIcon,
  FileDiffIcon,
  GitCommitHorizontalIcon,
  GitForkIcon,
  HammerIcon,
  HexagonIcon,
  LinkIcon,
  ListIcon,
  ListTodoIcon,
  MessageCircleQuestionIcon,
  MonitorIcon,
  PencilIcon,
  Minimize2Icon,
  PauseIcon,
  Redo2Icon,
  RotateCcwIcon,
  SquareTerminalIcon,
  Undo2Icon,
  WrenchIcon,
  XIcon,
  ArrowRightIcon,
  ArrowRightLeftIcon,
} from "lucide-react";
import { Link } from "@tanstack/react-router";
import { isNoAccount, isNoServingAccount, providerFailure, providerFailureText, usageLimit, usageLimitText } from "@/lib/model-errors";
import {
  Fragment,
  type KeyboardEvent,
  type MouseEvent,
  type ReactNode,
  type Ref,
  useEffect,
  useImperativeHandle,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import type { Approval, Question } from "@/api/types";
import type { PageKey } from "@/lib/composer";
import type { TurnChange } from "@/lib/diff-scopes";
import { type ActivityData, activityLabel, type AttachedFile, type AutoReviewData, bashDetails, type Handoff, type QuestionData, type Steer, type TodosData, type ToolCall } from "@/lib/entries";
import { progress } from "@/lib/plans";
import { clearFind, FIND_FOLD, FIND_TEXT, findRanges, foldsHiding, paintFind, scrollToRange } from "@/lib/find";
import { formatDuration, fullStamp, stamp, upcoming } from "@/lib/format";
import { mcpTool } from "@/lib/mcp";
import { activitySummary, at, groupActivities, liveThoughtLine, type Row, summary, switchLabel, visibleRows, summaryKind, type TurnFold, turnAnswers, turnFolds, type WorkEntry, failed } from "@/lib/turns";
import { useUi } from "@/lib/store";
import { cn } from "@/lib/utils";
import { observeVisibleAnimation } from "@/lib/visibleAnimation";
import { notify } from "../notices";
import { Button } from "../ui/button";
import { ANCHORED_COPY_TOAST_TIMEOUT_MS, showCopiedToast } from "../ui/toast";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";
import { ChangedFiles } from "./changed-files";
import { MessageText } from "./context-chips";
import { ExpandedImageDialog, type ExpandedImages } from "./expanded-image-dialog";
import { Markdown } from "./markdown";
import { ToolDetails } from "./tool-details";
import { HtmlRenderView } from "./html-render";
import { FileCard, FilePreview, FileRow, MediaBlock } from "./user-media";
import { Minimap, type MinimapItem } from "./minimap";
import { useTimelineScroll } from "./timeline-scroll";
import { ProposedPlanCard, TodoList } from "./plan";
import { AssistantSelectionToolbar, QUOTABLE } from "./selection-toolbar";
import { ProviderIcon } from "./provider-icon";
import { SubagentRows, useProvider } from "./subagents";
import { WorkLogButton, WorkLogDetails, WorkLogList, WorkLogRow, WorkLogScroller } from "./work-log";

export type EntryActions = {
  rollback?(entry: number): void;
  /** On your message: roll back to before it and put it back in the composer (T3 Code's "Edit from here"). */
  edit?(entry: number): void;
  /** Whether a message of yours can be edited: there's an entry before it to roll back to. */
  editable?(entry: number): boolean;
  fork?(entry: number): void;
  /** On a side branch: go back to this entry of it (§14.7). */
  restore?(entry: number): void;
  /** Open what a committing call changed in the diff panel. */
  openDiff?(call: ToolCall): void;
  /** Open what a turn changed on a machine in the diff panel, at a file. */
  openTurnDiff?(change: TurnChange, path?: string): void;
  /** What a committing call changed on its machine, to list under it. */
  callChange?(call: ToolCall): TurnChange | undefined;
  /** Run a shell block's command from an answer in a machine's terminal. */
  runInTerminal?(command: string): void;
  /** A link that opens a new thread with this prompt in its composer, if it can carry it (T3 Code's Copy prompt link). */
  promptLink?(text: string): string | null;
  /** In an assistant's thread: whether what auto-review let through can be undone, or was. */
  review?(id: string): { undoable: boolean; undone: boolean } | undefined;
  undoReview?(id: string): void;
};

type Props = EntryActions & {
  rows: Row[];
  /** The approvals still waiting; the composer decides them. */
  pending: Approval[];
  /** The agent's questions still waiting; the composer answers them. */
  asking?: Question[];
  /** Since when the thread has been working, for "Working for 12s". */
  workingSince?: number;
  /** Show the live turn header, including before its first response arrives. */
  working?: boolean;
  /** The last turn is still going (working, waiting or failed), so it doesn't fold. */
  active?: boolean;
  /** What each turn changed, by the entry of the message that started it. */
  changes?: ReadonlyMap<number, TurnChange[]>;
  /** Above the rows: older entries, side branches. */
  before?: ReactNode;
  /** Below the rows: approvals not in the log yet, failures, queued messages. */
  after?: ReactNode;
  /** For the composer to page the timeline. */
  handle?: Ref<TimelineHandle>;
  /** Find in the thread: what to look for, the match to show, and how many there are. */
  find?: { query: string; index: number; onCount(count: number): void };
  /** What waits at the end, out of view while you read back: "2 queued" (T3 Code's scroll-to-end summary). */
  endSummary?: string | null;
  /** Where the timeline was left is kept under this, and it opens there again (T3 Code's position restore): the thread. */
  positionKey?: string;
};

export type TimelineHandle = { page(key: PageKey): void; sent(): void };

/** The thread's log as T3 Code draws a chat (§15.2), following the newest while you're at the bottom. */
export function Timeline({
  rows: all,
  pending,
  asking = [],
  workingSince,
  working = workingSince !== undefined,
  active = false,
  changes,
  before,
  after,
  handle,
  find,
  endSummary,
  positionKey,
  ...actions
}: Props) {
  // Which tool calls show (the Interface setting); while you find, zen shows the answers' turns whole but for calls.
  const toolCalls = useUi((s) => s.toolCalls);
  const finding = !!find?.query.trim();
  const visibility = finding && toolCalls === "zen" ? "hideAll" : toolCalls;
  const rows = useMemo(() => visibleRows(groupActivities(all), visibility, active), [all, visibility, active]);
  const started = useRef<number | undefined>(undefined);
  if (working) started.current ??= Date.now();
  else started.current = undefined;
  const workingIndex = rows.findLastIndex((r) => r.kind === "user" && !r.pending) + 1;
  const user = rows[workingIndex - 1];
  const since = workingSince ?? (user?.kind === "user" ? user.at : undefined) ?? started.current;
  const scroller = useRef<HTMLDivElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const spacer = useRef<HTMLDivElement>(null);
  const scroll = useTimelineScroll(scroller, content, spacer, rows, positionKey);
  const folds = useMemo(() => turnFolds(rows, active), [rows, active]);
  const answers = useMemo(() => turnAnswers(rows, active), [rows, active]);
  const [unfolded, setUnfolded] = useState<ReadonlySet<string>>(new Set());
  // A folded row's turn, by the row.
  const collapsed = new Map<string, string>();
  for (const f of folds.values()) if (!unfolded.has(f.turn)) for (const id of f.hidden) collapsed.set(id, f.turn);
  const query = find?.query.trim() ?? "";
  const toggleFold = (turn: string) => {
    // Opening a fold at the bottom shouldn't scroll it away.
    scroll.controller.current?.release();
    setUnfolded((s) => {
      const next = new Set(s);
      if (!next.delete(turn)) next.add(turn);
      return next;
    });
  };

  // While you find, folded rows are on the page but hidden, so their text counts; the match shown opens its fold.
  const shownMatch = useRef<string | null>(null);
  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el || !find || !query) {
      shownMatch.current = null;
      clearFind();
      find?.onCount(0);
      return;
    }
    const ranges = findRanges(el, query);
    find.onCount(ranges.length);
    const match = ranges[Math.min(find.index, ranges.length - 1)] ?? null;
    paintFind(ranges, match);
    const key = `${query}\n${find.index}`;
    if (!match || shownMatch.current === key) return;
    const hiding = foldsHiding(match, el);
    if (hiding.length > 0) {
      for (const f of hiding) {
        const turn = f.getAttribute("data-fold-turn");
        if (turn) setUnfolded((s) => new Set(s).add(turn));
        else f.dispatchEvent(new Event("beforematch"));
      }
      return;
    }
    shownMatch.current = key;
    scroll.controller.current?.release();
    scrollToRange(match, el);
  });
  useEffect(() => clearFind, []);
  useImperativeHandle(handle, () => ({
    page: (key) => scroll.controller.current?.page(key),
    sent: () => scroll.controller.current?.sent(),
  }));

  const minimap: MinimapItem[] = [];
  rows.forEach((r, i) => {
    if (r.kind !== "user") return;
    const answer = rows.slice(i + 1).find((x) => x.kind === "text" || x.kind === "user");
    minimap.push({ id: r.id, userText: r.text, assistantText: answer?.kind === "text" ? answer.text : undefined });
  });

  const open = new Set([...pending.map((a) => a.id), ...asking.map((q) => q.id)]);
  return (
    <div className="relative min-h-0 flex-1">
      <div ref={scroller} className="h-full overflow-x-hidden overflow-y-auto overscroll-x-none overscroll-y-contain [overflow-anchor:none] [scrollbar-gutter:stable]">
        <div ref={content} className="mx-auto w-full max-w-(--chat-content-max-width) px-5 pt-6 pb-8">
          {before}
          <ol className="flex flex-col gap-4">
            {rows.map((row, index) => {
              const fold = folds.get(row.id);
              const answering = answers.get(row.id);
              const foldedIn = collapsed.get(row.id);
              return (
                <Fragment key={row.id}>
                  {working && index === workingIndex && <li><Working since={since} /></li>}
                  {fold && (
                    <li>
                      <TurnFoldRow fold={fold} expanded={unfolded.has(fold.turn)} onToggle={() => toggleFold(fold.turn)} />
                    </li>
                  )}
                  {(foldedIn === undefined || query) && (
                    <li
                      className={cn("group/row relative", row.kind === "user" && row.groupedWithPrevious && "-mt-3")}
                      hidden={foldedIn !== undefined}
                      data-fold-turn={foldedIn}
                      data-row-id={foldedIn === undefined ? row.id : undefined}
                    >
                      <RowView
                        row={row}
                        open={open}
                        actions={actions}
                        changes={answering && changes?.get(answering.entry)}
                      />
                    </li>
                  )}
                </Fragment>
              );
            })}
            {working && workingIndex === rows.length && <li><Working since={since} /></li>}
          </ol>
          {after}
        </div>
        <div ref={spacer} aria-hidden />
      </div>
      <AssistantSelectionToolbar viewport={scroller} />
      <Minimap
        items={minimap}
        current={scroll.current}
        atEnd={scroll.atEnd}
        visible={scroll.visible}
        onSelect={(item) => scroll.controller.current?.select(item.id)}
        onWheel={(event) => scroll.controller.current?.wheel(event)}
      />
      {!scroll.following && (
        <div className="pointer-events-none absolute inset-x-0 bottom-1 z-30 flex justify-center py-1.5">
          <Button
            aria-label={endSummary ? `Scroll to end, ${endSummary}` : "Scroll to end"}
            onPointerDown={(e) => e.preventDefault()}
            onClick={() => scroll.controller.current?.followEnd()}
            className="pointer-events-auto"
            size="xs"
            variant="glass"
          >
            <ChevronDownIcon className="size-3.5" />
            Scroll to end
            {endSummary && (
              <span className="text-muted-foreground">
                <span aria-hidden>· </span>
                {endSummary}
              </span>
            )}
          </Button>
        </div>
      )}
    </div>
  );
}

function RowView({
  row,
  open,
  actions,
  changes,
}: {
  row: Row;
  /** The approvals and questions still waiting, by ID. */
  open: ReadonlySet<string>;
  actions: EntryActions;
  /** Under a turn's last answer: what the turn changed. */
  changes?: TurnChange[];
}) {
  switch (row.kind) {
    case "html":
      return <HtmlRenderView page={row.page} />;
    case "images":
      return <PublishedImages images={row.images} />;
    case "user":
      return <UserMessage row={row} actions={actions} />;
    case "text":
      return (
        <div className="min-w-0 px-1 py-0.5">
          <div {...{ [FIND_TEXT]: "", [QUOTABLE]: row.streaming ? "" : String(row.entry) }}>
            {(row.text || !row.error) && (
              <Markdown text={row.text || (row.streaming ? "" : "(empty response)")} streaming={row.streaming} onRun={actions.runInTerminal} />
            )}
          </div>
          {row.error && <ModelError error={row.error} at={row.at} />}
          {changes?.map((c) => (
            <ChangedFiles
              key={c.machine}
              change={c}
              showMachine={changes.length > 1}
              onOpen={(path) => actions.openTurnDiff?.(c, path)}
            />
          ))}
          {!row.streaming && <AnswerActions text={row.text} entry={row.entry} at={row.at} actions={actions} />}
        </div>
      );
    case "work":
      return <WorkGroup row={row} actions={actions} />;
    case "approval":
      return open.has(row.approval.id) ? (
        <WorkLogRow
          icon={<PauseIcon className="size-4 text-warning-foreground" />}
          label={
            <span>
              Waiting for approval: <span className="font-mono">{row.approval.summary}</span>
            </span>
          }
        />
      ) : (
        <WorkLogRow
          icon={<PauseIcon className="size-4 text-icon-muted" />}
          label={<span className="font-mono">{row.approval.summary}</span>}
        />
      );
    case "decision":
      return (
        <WorkLogRow
          icon={
            row.approval.status === "approved" ? (
              <CheckIcon className="size-4 text-success-foreground" />
            ) : (
              <XIcon className="size-4 text-destructive-foreground" />
            )
          }
          label={
            <span>
              {row.approval.status === "approved" ? "Approved" : "Denied"}{" "}
              <span className="font-mono">{row.approval.summary}</span>
              {row.approval.decidedBy && ` · ${row.approval.decidedBy}`}
            </span>
          }
        />
      );
    case "question":
      return (
        <WorkLogRow
          icon={<MessageCircleQuestionIcon className={cn("size-4", open.has(row.question.id) ? "text-info-foreground" : "text-icon-muted")} />}
          label={
            open.has(row.question.id) ? (
              <span>Waiting for your answer: {questionPreview(row.question)}</span>
            ) : (
              <span>{questionPreview(row.question)}</span>
            )
          }
        />
      );
    case "answer":
      return <AnsweredQuestion question={row.question} />;
    case "plan":
      return (
        <div className="min-w-0 px-1 py-0.5" {...{ [FIND_TEXT]: "" }}>
          <ProposedPlanCard plan={row.plan} />
        </div>
      );
    case "todos":
      return <TodosUpdated todos={row.todos} />;
    case "activity":
      return <ActivityRow activity={row.activity} at={row.at} />;
    case "activities":
      return <ActivityGroup entries={row.entries} />;
    case "subagents":
      return (
        <div className="px-1 py-0.5">
          <SubagentRows ids={row.ids} />
        </div>
      );
    case "note":
      if (row.handoff) return <HandoffRow handoff={row.handoff} />;
      return (
        <div role={row.compaction ? "separator" : undefined} aria-label={row.compaction ? row.text : undefined} className="flex items-center gap-3 py-1 text-xs text-muted-foreground">
          <span className="h-px flex-1 bg-border" />
          {row.compaction ? <CompactionLabel text={row.text} active={!!row.compaction.active} /> : row.text}
          <span className="h-px flex-1 bg-border" />
        </div>
      );
    case "switch": {
      const label = switchLabel(row.from, row.to);
      return (
        <div role="separator" aria-label={`Switched ${label}`} className="flex items-center gap-3 py-1 text-xs text-muted-foreground">
          <span className="h-px flex-1 bg-border" />
          <span className="shrink-0 tabular-nums">{label}</span>
          <span className="h-px flex-1 bg-border" />
        </div>
      );
    }
  }
}

/** T3 Code's handoff divider: the model the context came from → the one that took it. */
function HandoffRow({ handoff }: { handoff: Handoff }) {
  const pending = handoff.to === undefined;
  const label = pending ? "Context handoff pending" : "Context handoff";
  const models = [handoff.from, handoff.to].filter(Boolean).join(" → ");
  return (
    <div
      role="separator"
      aria-label={models ? `${label}: ${models}` : label}
      className={cn("flex items-center gap-3 py-1 text-xs", handoff.failed ? "text-destructive" : "text-muted-foreground")}
    >
      <span className="h-px flex-1 bg-border" />
      <span className="inline-flex min-w-0 flex-wrap items-center justify-center gap-1.5">
        <ArrowRightLeftIcon aria-hidden className="size-3 shrink-0" />
        <span>{label}</span>
        {handoff.from && <HandoffModel model={handoff.from} />}
        {handoff.from && handoff.to && <ArrowRightIcon aria-hidden className="size-3 shrink-0" />}
        {handoff.to && <HandoffModel model={handoff.to} />}
      </span>
      <span className="h-px flex-1 bg-border" />
    </div>
  );
}

function HandoffModel({ model }: { model: string }) {
  const p = useProvider(model);
  return (
    <span className="inline-flex min-w-0 items-center gap-1" title={`${p.label} · ${model}`}>
      {p.kind && <ProviderIcon kind={p.kind} label={p.label} className="size-3" />}
      <span className="truncate font-medium text-foreground/80">{model}</span>
    </span>
  );
}

function PublishedImages({ images }: { images: { src: string; name: string }[] }) {
  const [index, setIndex] = useState<number | null>(null);
  return (
    <div className="flex min-w-0 flex-wrap gap-2">
      {images.map((image, i) => <button key={i} type="button" aria-label={`Preview ${image.name}`} className="max-w-full cursor-zoom-in" onClick={() => setIndex(i)}><img src={image.src} alt={image.name} loading="lazy" decoding="async" className="max-h-[30rem] max-w-full rounded-lg border border-border/60 object-contain" /></button>)}
      {index !== null && <ExpandedImageDialog preview={{ images, index }} onClose={() => setIndex(null)} />}
    </div>
  );
}


/**
 * What a person did to one of the thread's machines from outside it (§14.5):
 * the agent was told too. A change to the files says how to see it.
 */
function ActivityRow({ activity, at }: { activity: ActivityData; at?: number }) {
  const icon =
    activity.action === "saved" ? (
      <PencilIcon className="size-4 text-icon-muted" />
    ) : activity.action === "terminal" || activity.action === "ran" ? (
      <SquareTerminalIcon className="size-4 text-icon-muted" />
    ) : (
      <MonitorIcon className="size-4 text-icon-muted" />
    );
  const failed = activity.action === "ran" && activity.exit_code !== undefined && activity.exit_code !== 0;
  return (
    <WorkLogRow
      icon={icon}
      label={<span>{activityLabel(activity)}</span>}
      trailing={
        failed || at !== undefined ? (
          <span className="text-muted-foreground tabular-nums">
            {failed && `exit ${activity.exit_code}`}
            {failed && at !== undefined && " · "}
            {at !== undefined && stamp(at)}
          </span>
        ) : undefined
      }
    />
  );
}

function ActivityGroup({ entries }: { entries: Extract<Row, { kind: "activity" }>[] }) {
  const [open, setOpen] = useState(false);
  const bad = entries.some(({ activity: a }) => a.action === "ran" && a.exit_code !== undefined && a.exit_code !== 0);
  const Chevron = open ? ChevronDownIcon : ChevronRightIcon;
  return (
    <section aria-label="Machine changes" className="px-0.5">
      <WorkLogButton
        aria-expanded={open}
        onClick={() => setOpen(!open)}
        icon={<MonitorIcon className="size-4 text-icon-muted" />}
        label={
          <span className="flex items-center gap-1.5">
            <span className="truncate">{activitySummary(entries)}</span>
            {bad && <XIcon className="size-3 shrink-0 text-tool-error-icon" aria-label="a command failed" />}
            <Chevron className="size-3.5 shrink-0" />
          </span>
        }
        trailing={<RowStamp at={entries[0].at} />}
      />
      {open && (
        <WorkLogScroller>
          <WorkLogList>
            {entries.map((row) => <ActivityRow key={row.id} activity={row.activity} at={row.at} />)}
          </WorkLogList>
        </WorkLogScroller>
      )}
    </section>
  );
}

/** The first question, and how many more there were. */
function questionPreview(q: QuestionData): string {
  const first = q.questions[0]?.question ?? "A question";
  return q.questions.length > 1 ? `${first} (+${q.questions.length - 1} more)` : first;
}

/**
 * An answered question (T3 Code's question-answer row): the question and
 * what you answered on one line; open, each question with its answer.
 */
function AnsweredQuestion({ question: q }: { question: QuestionData }) {
  const [open, setOpen] = useState(false);
  const dismissed = q.status === "dismissed";
  const preview = dismissed ? "Dismissed" : (q.answers ?? []).map((a) => a.join(", ")).join(" · ");
  return (
    <WorkLogRow
      {...disclosure(open, setOpen)}
      icon={<MessageCircleQuestionIcon className="size-4 text-icon-muted" />}
      label={
        <span className="flex min-w-0 items-baseline gap-2">
          <span className="min-w-0 shrink truncate">{questionPreview(q)}</span>
          <span className={cn("min-w-0 truncate", dismissed ? "text-muted-foreground" : "text-foreground")}>{preview}</span>
        </span>
      }
      trailing={
        <ChevronRightIcon className={cn("size-3 shrink-0 text-icon-muted opacity-70 transition-transform duration-200", open && "rotate-90")} />
      }
    >
      {open && (
        <WorkLogDetails>
          {q.questions.map((item, i) => (
            <div key={i} className="space-y-1">
              <p className="text-sm whitespace-pre-wrap text-muted-foreground">{item.question}</p>
              <p className="ms-3 text-sm whitespace-pre-wrap text-foreground">
                {dismissed ? "Dismissed" : (q.answers?.[i] ?? []).join(", ")}
              </p>
            </div>
          ))}
          {q.answeredBy && <p className="text-xs text-muted-foreground">{dismissed ? "Dismissed" : "Answered"} by {q.answeredBy}</p>}
        </WorkLogDetails>
      )}
    </WorkLogRow>
  );
}

/** The agent's task list changed (T3 Code's task list row): how far along it is; open, the steps. */
function TodosUpdated({ todos }: { todos: TodosData }) {
  const [open, setOpen] = useState(false);
  const p = progress(todos.steps);
  return (
    <WorkLogRow
      {...disclosure(open, setOpen)}
      icon={<ListTodoIcon className="size-4 text-icon-muted" />}
      label={
        <span className="flex min-w-0 items-baseline gap-2">
          <span className="shrink-0">Tasks updated</span>
          <span className="min-w-0 truncate text-muted-foreground">
            {p.done} of {p.total} complete{todos.explanation ? ` · ${todos.explanation}` : ""}
          </span>
        </span>
      }
      trailing={
        <ChevronRightIcon className={cn("size-3 shrink-0 text-icon-muted opacity-70 transition-transform duration-200", open && "rotate-90")} />
      }
    >
      {open && (
        <WorkLogDetails>
          <TodoList steps={todos.steps} />
        </WorkLogDetails>
      )}
    </WorkLogRow>
  );
}
/** T3 Code's context compaction row: shimmering while the summary is made. */
function CompactionLabel({ text, active }: { text: string; active: boolean }) {
  const label = (
    <span className="flex items-center gap-1.5">
      <Minimize2Icon aria-hidden="true" className="size-3" />
      {text}
    </span>
  );
  return (
    <span ref={active ? observeVisibleAnimation : undefined} className="relative shrink-0 overflow-hidden">
      {label}
      {active && (
        <span aria-hidden className="live-activity-focus pointer-events-none absolute inset-y-0 select-none">
          <span className="live-activity-focus-counter block">
            <span className="live-activity-focus-aligned block text-foreground">{label}</span>
          </span>
        </span>
      )}
    </span>
  );
}

/**
 * Your message: a bubble on the right, its actions under it on hover (T3 Code's
 * user row). Images sit above the bubble as their own shape, or stand alone
 * without words; files without words are cards; each file opens a preview.
 */
function UserMessage({ row, actions }: { row: Extract<Row, { kind: "user" }>; actions: EntryActions }) {
  const [expanded, setExpanded] = useState<ExpandedImages | null>(null);
  const [preview, setPreview] = useState<AttachedFile | null>(null);
  const images = row.images.map((src, i) => ({ src, name: `Image ${i + 1}` }));
  const hasText = row.text.trim() !== "";
  const mediaOnly = !hasText && row.files.length === 0 && images.length > 0;
  const mediaAboveText = images.length > 0 && !mediaOnly;
  const fileCardsOnly = !hasText && images.length === 0 && row.files.length > 0;
  const link = hasText ? actions.promptLink?.(row.text) : null;
  const mediaCorners = cn(row.groupedWithPrevious && "rounded-tr-md", (mediaAboveText || row.groupedWithNext) && "rounded-br-md");
  const messageActions = (
    <div className="flex shrink-0 items-center gap-2">
      {row.at !== undefined && <Stamp at={row.at} />}
      <div className="flex items-center gap-0.5">
        {!row.pending && <EntryButtons entry={row.entry} actions={actions} yours />}
        <CopyButton text={row.text} />
        {link && <CopyButton text={link} label="Copy prompt link" icon={<LinkIcon />} />}
      </div>
    </div>
  );
  return (
    <div className="group @container flex flex-col items-end gap-1">
      {row.steer && !row.continuesSteer && <SteerLabel steer={row.steer} unread={row.pending} />}
      <div className="relative flex max-w-[80%] min-w-0 flex-col items-end gap-1">
        {images.length > 0 && <MediaBlock images={images} corners={mediaCorners} onOpen={(index) => setExpanded({ images, index })} />}
        {fileCardsOnly &&
          row.files.map((file, i) => <FileCard key={i} file={file} onPreview={() => setPreview(file)} onDownload={download} />)}
        {!mediaOnly && !fileCardsOnly && (hasText || row.files.length > 0) && (
          <div
            className={cn(
              "relative max-w-full min-w-0 rounded-2xl bg-message p-3 text-[0.9375rem] leading-relaxed text-message-foreground",
              (mediaAboveText || row.groupedWithPrevious) && "rounded-tr-md",
              row.groupedWithNext && "rounded-br-md",
            )}
          >
            {row.files.length > 0 && (
              <div className={cn("flex flex-col gap-1", hasText && "mb-2")}>
                {row.files.map((file, i) => (
                  <FileRow key={i} file={file} onPreview={() => setPreview(file)} onDownload={download} />
                ))}
              </div>
            )}
            {hasText && <UserMessageBody text={row.text} />}
          </div>
        )}
        <div className={cn("flex pe-1", row.groupedWithNext && FLOATING_ACTIONS, ACTIONS_REVEAL)}>{messageActions}</div>
      </div>
      {expanded && <ExpandedImageDialog preview={expanded} onClose={() => setExpanded(null)} />}
      {preview && <FilePreview file={preview} onClose={() => setPreview(null)} />}
    </div>
  );
}

/** In a burst the next message is right under this one: where there's room, its actions sit beside it (T3 Code's). */
const FLOATING_ACTIONS =
  "pointer-fine:@min-[37rem]:absolute pointer-fine:@min-[37rem]:end-full pointer-fine:@min-[37rem]:top-1/2 pointer-fine:@min-[37rem]:me-2 pointer-fine:@min-[37rem]:w-max pointer-fine:@min-[37rem]:-translate-y-1/2";

const ACTIONS_REVEAL =
  "items-center opacity-0 transition-opacity duration-200 group-hover:opacity-100 focus-within:opacity-100 pointer-coarse:opacity-100";

/** Over a message that steered the running work (T3 Code's UserMessageIntentMarker); `unread` until the agent reads it. */
function SteerLabel({ steer, unread }: { steer: Steer; unread?: boolean }) {
  return (
    <Tooltip>
      <TooltipTrigger render={<div className="me-1 flex items-center justify-end gap-1 text-xs leading-none text-muted-foreground" />}>
        <Redo2Icon aria-hidden="true" className="size-3" />
        {unread ? "Steer · waiting to be read" : "Steer"}
      </TooltipTrigger>
      <TooltipPopup side="top">
        {unread
          ? "Waiting for the agent to read this. It reads steers between steps, after a running command finishes."
          : steer === "promoted"
            ? "Originally queued, then promoted to steer the active turn"
            : "Steered the active turn"}
      </TooltipPopup>
    </Tooltip>
  );
}

function download(file: AttachedFile) {
  const url = URL.createObjectURL(new Blob([file.text], { type: "text/plain" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = file.name;
  a.click();
  setTimeout(() => URL.revokeObjectURL(url));
}

const FOLD_LINES = 8;
const FOLD_CHARS = 600;
const FADE = "linear-gradient(to bottom, black calc(100% - 1.75rem), transparent)";

/** A long message folds to a few lines that fade out, with "Show full message" (T3 Code's collapsible body). */
function UserMessageBody({ text }: { text: string }) {
  const [expanded, setExpanded] = useState(false);
  const body = useRef<HTMLDivElement>(null);
  const foldable = text.length > FOLD_CHARS || text.split("\n").length > FOLD_LINES;
  const folded = foldable && !expanded;
  // Find opens it to show a match below the fold.
  useEffect(() => {
    const el = body.current;
    if (!el || !folded) return;
    const open = () => setExpanded(true);
    el.addEventListener("beforematch", open);
    return () => el.removeEventListener("beforematch", open);
  }, [folded]);
  return (
    <>
      <div
        ref={body}
        {...{ [FIND_TEXT]: "", ...(folded ? { [FIND_FOLD]: "" } : {}) }}
        className={cn("relative wrap-anywhere", folded && "max-h-44 overflow-hidden")}
        style={folded ? { WebkitMaskImage: FADE, maskImage: FADE } : undefined}
      >
        <MessageText text={text} />
      </div>
      {foldable && (
        <div className="mt-1.5 flex items-center justify-end gap-2">
          <Button size="xs" variant="ghost-muted" aria-expanded={expanded} onClick={() => setExpanded(!expanded)} className="-ml-1">
            {expanded ? "Show less" : "Show full message"}
          </Button>
        </div>
      )}
    </>
  );
}

function AnswerActions({ text, entry, at, actions }: { text: string; entry: number; at?: number; actions: EntryActions }) {
  return (
    <div className="mt-1 flex items-center gap-2 opacity-0 transition-opacity duration-200 group-hover/row:opacity-100 focus-within:opacity-100 pointer-coarse:opacity-100">
      <div className="flex items-center gap-0.5">
        {text && <CopyButton text={text} />}
        <EntryButtons entry={entry} actions={actions} />
      </div>
      {at !== undefined && <Stamp at={at} />}
    </div>
  );
}

/** When a row happened, with the full date in a tooltip (T3 Code's timestamps). */
export function Stamp({ at, className }: { at: number; className?: string }) {
  // The clock it reads by is a setting: shown again when it changes.
  useUi((s) => s.timestampFormat);
  return (
    <Tooltip>
      <TooltipTrigger render={<span className={cn("text-xs text-muted-foreground tabular-nums", className)} />}>
        {stamp(at)}
      </TooltipTrigger>
      <TooltipPopup>{fullStamp(at)}</TooltipPopup>
    </Tooltip>
  );
}

/** A work row's stamp: out of the way until you hover or focus the row. */
function RowStamp({ at, className }: { at: number | undefined; className?: string }) {
  if (at === undefined) return null;
  return (
    <Stamp
      at={at}
      className={cn(
        "pointer-events-none absolute me-1 shrink-0 rounded-md whitespace-nowrap opacity-0 group-hover/timeline-row:pointer-events-auto group-hover/timeline-row:static group-hover/timeline-row:opacity-100 group-focus-within/timeline-row:pointer-events-auto group-focus-within/timeline-row:static group-focus-within/timeline-row:opacity-100",
        className,
      )}
    />
  );
}

/** A finished turn's work, folded: "Worked for 12s", opening to show it (T3 Code's turn fold). */
function TurnFoldRow({ fold, expanded, onToggle }: { fold: TurnFold; expanded: boolean; onToggle(): void }) {
  const Chevron = expanded ? ChevronDownIcon : ChevronRightIcon;
  // A superseded attempt: its own box, saying what cut it off (T3 Code's AttemptFoldTimelineRow).
  if (fold.cutOff)
    return (
      <button
        type="button"
        aria-expanded={expanded}
        onClick={onToggle}
        className="flex w-full cursor-pointer items-center gap-2 rounded-md border border-border/60 bg-muted/20 px-2.5 py-2 text-left transition-colors select-none hover:bg-muted/35 focus-visible:ring-2 focus-visible:ring-ring/70 focus-visible:outline-none focus-visible:ring-inset"
      >
        <Chevron className="size-3.5 shrink-0 text-muted-foreground" />
        <span className="text-xs font-medium text-foreground/80">{fold.label}</span>
        <span className="text-2xs text-muted-foreground">Cut off by a steer</span>
      </button>
    );
  return (
    <div className="group/timeline-row relative flex items-center gap-1 border-b border-border/60 pt-1 pe-0.5 pb-2">
      <button
        type="button"
        aria-expanded={expanded}
        onClick={onToggle}
        className="flex max-md:min-h-11 cursor-pointer items-center gap-1 rounded-md px-1 text-sm leading-relaxed text-muted-foreground tabular-nums transition-colors select-none hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/70 focus-visible:outline-none focus-visible:ring-inset"
      >
        <span>{fold.label}</span>
        <Chevron className="size-3.5" />
      </button>
      <RowStamp at={fold.at} className="ms-auto" />
    </div>
  );
}

function EntryButtons({ entry, actions, yours }: { entry: number; actions: EntryActions; yours?: boolean }) {
  const edit = yours && actions.edit && actions.editable?.(entry);
  return (
    <>
      {edit ? (
        <IconAction label="Edit from here" onClick={() => actions.edit?.(entry)}>
          <Undo2Icon />
        </IconAction>
      ) : (
        actions.rollback && (
          <IconAction label="Roll back to here" onClick={() => actions.rollback?.(entry)}>
            <RotateCcwIcon />
          </IconAction>
        )
      )}
      {actions.fork && (
        <IconAction label="Fork from here" onClick={() => actions.fork?.(entry)}>
          <GitForkIcon />
        </IconAction>
      )}
      {actions.restore && (
        <IconAction label="Roll forward to here" onClick={() => actions.restore?.(entry)}>
          <RotateCcwIcon className="-scale-x-100" />
        </IconAction>
      )}
    </>
  );
}

function IconAction({ label, onClick, children }: { label: string; onClick(e: MouseEvent<HTMLButtonElement>): void; children: ReactNode }) {
  return (
    <Tooltip>
      <TooltipTrigger render={<Button variant="ghost-muted" size="icon-xs" aria-label={label} onClick={onClick} />}>
        {children}
      </TooltipTrigger>
      <TooltipPopup>{label}</TooltipPopup>
    </Tooltip>
  );
}

/** Copy a message: a check and "Copied!" at the button for a second (T3 Code's MessageCopyButton). */
function CopyButton({ text, label = "Copy", icon = <CopyIcon /> }: { text: string; label?: string; icon?: ReactNode }) {
  const [copied, setCopied] = useState(false);
  return (
    <IconAction
      label={copied ? "Copied" : label}
      onClick={(e) => {
        const button = e.currentTarget;
        void (navigator.clipboard?.writeText(text) ?? Promise.reject(new Error("The clipboard isn't available.")))
          .then(() => {
            showCopiedToast(button);
            setCopied(true);
            setTimeout(() => setCopied(false), ANCHORED_COPY_TOAST_TIMEOUT_MS);
          })
          .catch((err: Error) => notify(`Copying: ${err.message}`));
      }}
    >
      {copied ? <CheckIcon className="text-primary" /> : icon}
    </IconAction>
  );
}

const toolIcons: Record<string, typeof WrenchIcon> = {
  bash: SquareTerminalIcon,
  machine_create: HexagonIcon,
  machine_list: ListIcon,
  machine_attach: MonitorIcon,
  machine_detach: MonitorIcon,
  machine_spin_down: MonitorIcon,
  machine_destroy: MonitorIcon,
  machine_move: MonitorIcon,
  fs_diff: FileDiffIcon,
  fs_checkpoint: GitCommitHorizontalIcon,
};

/**
 * The agent's work between its answers. Live, one row says what it's doing
 * (its latest thought above the running call) and opens to every step;
 * finished, a group of several folds into one line ("Ran 3 commands") you
 * can open.
 */
function WorkGroup({ row, actions }: { row: Extract<Row, { kind: "work" }>; actions: EntryActions }) {
  const [expanded, setExpanded] = useState<boolean | undefined>();
  const fold = row.entries.length > 1 && !row.live;
  const open = expanded ?? !fold;
  const anyFailed = row.entries.some(failed);
  const kind = summaryKind(row.entries);
  const Icon = kind === "reasoning" ? BrainIcon : kind === "mixed" ? HammerIcon : (toolIcons[kind] ?? WrenchIcon);
  const list = (
    <WorkLogList>
      {row.entries.map((e, i) => (
        <WorkEntryRow key={e.id} entry={e} live={row.live && i === row.entries.length - 1} actions={actions} />
      ))}
    </WorkLogList>
  );
  if (row.live) {
    const liveOpen = expanded ?? false;
    return (
      <section aria-label="Activity" className="px-0.5">
        <LiveWorkRow entries={row.entries} expanded={liveOpen} onToggle={() => setExpanded(!liveOpen)} />
        {liveOpen && <WorkLogScroller follow>{list}</WorkLogScroller>}
      </section>
    );
  }
  // An open group of thoughts only reads as them, one after another (T3 Code's reasoning trace).
  const thoughts = fold && kind === "reasoning" && (
    <WorkLogDetails>
      {row.entries.map((e) => e.kind === "thinking" && <Markdown key={e.id} text={e.text} />)}
    </WorkLogDetails>
  );
  return (
    <section aria-label="Activity" className="px-0.5">
      {fold && (
        <WorkLogButton
          aria-expanded={open}
          onClick={() => setExpanded(!open)}
          icon={<Icon className="size-4 stroke-2 text-icon-muted" />}
          label={
            <span className="flex items-center gap-1.5">
              <span className="truncate">{summary(row.entries)}</span>
              {anyFailed && <XIcon className="size-3 shrink-0 text-tool-error-icon" aria-label="a call failed" />}
            </span>
          }
          trailing={<RowStamp at={at(row.entries[0])} />}
        />
      )}
      {open && (thoughts || (fold ? <WorkLogScroller>{list}</WorkLogScroller> : list))}
    </section>
  );
}

/** What a call acts on, and the line it shows as: its command, else the tool and machine. */
function callLabel(call: ToolCall) {
  const mcp = mcpTool(call.name);
  if (mcp) return { command: undefined, machine: undefined, label: `${mcp.server} · ${mcp.tool.replace(/_/g, " ")}` };
  const command = typeof call.args.command === "string" ? call.args.command : undefined;
  const machine = typeof call.args.machine === "string" ? call.args.machine : typeof call.args.name === "string" ? call.args.name : undefined;
  return { command, machine, label: command ?? `${call.name.replace(/_/g, " ")}${machine ? ` ${machine}` : ""}` };
}

/** The last line a running call printed, for a glance at what it's doing. */
export function lastLine(output: string | undefined): string {
  const lines = (output ?? "").replace(/\x1b\[[0-9;?]*[a-zA-Z]/g, "").split(/\r?\n|\r/);
  return lines.findLast((l) => l.trim() !== "")?.trim() ?? "";
}

/** How long a call has run, from a few seconds in, ticking; nothing before (a quick call shouldn't flicker). */
function useRunning(since: number | undefined, on: boolean): string | null {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!on) return;
    const t = setInterval(() => setNow(Date.now()), 1_000);
    return () => clearInterval(t);
  }, [on]);
  if (!on || since === undefined) return null;
  const ms = now - since;
  return ms >= 3_000 ? `Running · ${formatDuration(Math.floor(ms / 1_000) * 1_000)}` : null;
}

/**
 * A live group, folded to what it's doing now: the latest thought's first
 * line over the running call, or "Thinking" (T3 Code's live work row); a
 * running call's latest line of output under it, and how long it's run.
 */
function LiveWorkRow({ entries, expanded, onToggle }: { entries: WorkEntry[]; expanded: boolean; onToggle(): void }) {
  const current = entries[entries.length - 1];
  const thought = entries.findLast((e) => e.kind === "thinking" && e.text.trim() !== "");
  const line = thought?.kind === "thinking" && !expanded ? liveThoughtLine(thought.text) : "";
  const call = current.kind === "tool" ? callLabel(current.call) : undefined;
  const Icon = current.kind === "tool" ? (toolIcons[current.call.name] ?? WrenchIcon) : BrainIcon;
  const bad = failed(current);
  const label = call?.label ?? "Thinking";
  const running = current.kind === "tool" && !current.call.result;
  const output = current.kind === "tool" && running ? lastLine(current.call.live?.output) : "";
  const elapsed = useRunning(current.kind === "tool" ? current.call.at : undefined, running);
  return (
    <button
      type="button"
      aria-expanded={expanded}
      aria-label={bad ? `${line ? `${line} ` : ""}${label}, tool call failed` : undefined}
      onClick={onToggle}
      className={cn(
        "group/live-work flex max-md:min-h-11 w-full max-w-full cursor-pointer rounded-md text-left focus-visible:ring-2 focus-visible:ring-ring/70 focus-visible:outline-none focus-visible:ring-inset",
        line ? "flex-col items-start" : "min-h-6 items-center",
      )}
    >
      {line && (
        <WorkLogRow icon={<BrainIcon className="size-4 stroke-2 text-icon-muted" />} label={<span className="line-clamp-4">{line}</span>} wrapLabel />
      )}
      <WorkLogRow
        icon={<Icon className={cn("size-4 stroke-2", bad ? "text-tool-error-icon" : "text-foreground")} />}
        label={
          <span className={cn("block truncate", call?.command && "font-mono text-(length:--font-size-code)", !bad && "live-tool-shine")}>
            {label}
          </span>
        }
        trailing={elapsed && <span className="shrink-0 text-xs text-muted-foreground tabular-nums" data-testid="running-for">{elapsed}</span>}
      />
      {output && (
        <span data-testid="running-output" className="block w-full truncate ps-6 font-mono text-xs text-muted-foreground">
          {output}
        </span>
      )}
    </button>
  );
}

function WorkEntryRow({ entry, live, actions }: { entry: WorkEntry; live: boolean; actions: EntryActions }) {
  const openDiff = actions.openDiff;
  const [open, setOpen] = useState(false);
  if (entry.kind === "thinking") {
    const fallback = entry.live ? "Thinking" : "Thought";
    return (
      <WorkLogRow
        {...disclosure(open, setOpen)}
        icon={<BrainIcon className={cn("size-4 stroke-2", live ? "text-foreground" : "text-icon-muted")} />}
        label={
          <span className={cn("block truncate", entry.live && "live-tool-shine")}>
            {entry.live || open ? fallback : <ThoughtPreview text={entry.text} fallback={fallback} />}
          </span>
        }
        trailing={<RowStamp at={entry.at} />}
      >
        {open && (
          <WorkLogDetails followLive={entry.live}>
            <Markdown text={entry.text} streaming={entry.live} />
          </WorkLogDetails>
        )}
      </WorkLogRow>
    );
  }
  const call = entry.call;
  const Icon = toolIcons[call.name] ?? WrenchIcon;
  const running = !call.result;
  const bad = failed(entry);
  const bash = bashDetails(call);
  const { command, machine, label } = callLabel(call);
  return (
    <WorkLogRow
      {...disclosure(open, setOpen, bad ? `${label}, tool call failed` : label)}
      icon={<Icon className={cn("size-4 stroke-2", bad ? "text-tool-error-icon" : running && live ? "text-foreground" : "text-icon-muted")} />}
      label={<span className={cn("block truncate", command && "font-mono text-(length:--font-size-code)", running && "live-tool-shine")}>{label}</span>}
      trailing={
        <span className="flex shrink-0 items-center gap-1.5 text-xs text-muted-foreground tabular-nums">
          {machine && command && <span className="hidden max-w-32 truncate font-mono sm:inline">{machine}</span>}
          {bash?.exit_code != null && bash.exit_code !== 0 && <span className="text-destructive-foreground">exit {bash.exit_code}</span>}
          {bash?.interrupted && <span>interrupted</span>}
          {bash?.fs_after && bash.fs_before !== bash.fs_after && openDiff && (
            <Button
              variant="ghost-muted"
              size="micro"
              onClick={(e) => {
                e.stopPropagation();
                openDiff(call);
              }}
            >
              <FileDiffIcon /> Diff
            </Button>
          )}
          {bad && !bash && <XIcon className="size-3 text-tool-error-icon" aria-label="failed" />}
          {call.review && <ReviewMark review={call.review} actions={actions} />}
          <RowStamp at={call.at} />
        </span>
      }
    >
      {open && (
        <WorkLogDetails followLive={running}>
          <ToolDetails call={call} running={running} change={actions.callChange?.(call)} onOpenChange={actions.openTurnDiff} />
        </WorkLogDetails>
      )}
    </WorkLogRow>
  );
}

/** What auto-review decided about an assistant's call (§6.3), and Undo where what it let through can be undone. */
function ReviewMark({ review, actions }: { review: AutoReviewData; actions: EntryActions }) {
  const state = actions.review?.(review.review);
  const why = [review.reason, review.model && `Reviewed by ${review.model}`].filter(Boolean).join(" · ");
  return (
    <>
      <span title={why || undefined} className={cn(review.verdict === "deny" && "text-destructive-foreground")}>
        {review.verdict === "approve" ? "Approved by review" : "Stopped by review"}
      </span>
      {state?.undone ? (
        <span>Undone</span>
      ) : (
        state?.undoable &&
        actions.undoReview && (
          <Button
            variant="ghost-muted"
            size="micro"
            onClick={(e) => {
              e.stopPropagation();
              actions.undoReview?.(review.review);
            }}
          >
            <Undo2Icon /> Undo
          </Button>
        )
      )}
    </>
  );
}

/** A work row opens like a button: click, Enter or Space (T3 Code's row toggle). Keys on its own buttons stay theirs. */
function disclosure(open: boolean, setOpen: (open: boolean) => void, label?: string) {
  return {
    role: "button" as const,
    tabIndex: 0,
    ...(label !== undefined ? { "aria-label": label } : {}),
    "aria-expanded": open,
    onClick: () => setOpen(!open),
    onKeyDown: (e: KeyboardEvent<HTMLDivElement>) => {
      if (e.target !== e.currentTarget || (e.key !== "Enter" && e.key !== " ")) return;
      e.preventDefault();
      setOpen(!open);
    },
  };
}

type MdNode = { type: string; value?: string; alt?: string | null; children?: MdNode[] };

const SPACED = new Set(["root", "blockquote", "list", "listItem", "table", "tableRow"]);

function plainText(node: MdNode): string {
  if (node.type === "html" || node.type === "definition") return "";
  if ("alt" in node) return node.alt ?? "";
  if ("value" in node) return node.value ?? "";
  if (node.children) return node.children.map(plainText).join(SPACED.has(node.type) ? " " : "");
  return node.type === "break" ? " " : "";
}

/** A thought's markdown as one line of its text, or `fallback` when it has none (T3 Code's remarkThoughtPreview). */
function remarkThoughtPreview(fallback: string) {
  return (tree: MdNode) => {
    tree.children = [{ type: "text", value: plainText(tree).replace(/\s+/g, " ").trim() || fallback }];
  };
}

/** A folded thought: its markdown read as one line. */
function ThoughtPreview({ text, fallback }: { text: string; fallback: string }) {
  return <ReactMarkdown remarkPlugins={[remarkGfm, [remarkThoughtPreview, fallback]]}>{text || fallback}</ReactMarkdown>;
}

/** An answer whose model call failed: why, and where to fix it when it's a missing account. */
function ModelError({ error, at }: { error: string; at?: number }) {
  const noAccount = isNoAccount(error);
  const noServing = !noAccount && isNoServingAccount(error);
  const limit = usageLimit(error);
  const provider = !noAccount && !noServing && !limit ? providerFailure(error) : null;
  // A usage limit is a wait, not a failure: one warning line, when to retry (T3 Code's usage limit row).
  if (limit)
    return (
      <div role="alert" className="group/timeline-row mt-1">
        <WorkLogRow
          wrapLabel
          icon={<CircleAlertIcon className="size-4 text-warning-foreground" />}
          label={<span className="text-sm font-medium text-warning-foreground">{usageLimitText(limit, upcoming)}</span>}
          trailing={at !== undefined && <Stamp at={at} />}
        />
      </div>
    );
  return (
    <div role="alert" className="mt-1 flex items-start gap-2 rounded-lg border border-destructive/32 bg-destructive/4 px-3 py-2 text-sm">
      <CircleAlertIcon className="mt-0.5 size-4 shrink-0 text-destructive-foreground" />
      <div className="min-w-0 flex-1">
        <p className="font-medium text-destructive-foreground">
          {noAccount
            ? "No model provider is linked"
            : noServing
              ? "No model account can serve this request"
              : provider
                ? "The model provider had a problem"
                : "The model call failed"}
        </p>
        <p className="text-xs break-words text-muted-foreground">
          {noAccount
            ? "This org has no linked model account, so the agent couldn't answer. Link one in Settings → Inference, then retry."
            : noServing
              ? `None of this org's model accounts can serve this request (${error}). Pick another model, or link an account for this one in Settings → Inference.`
              : provider
                ? providerFailureText(provider)
                : error}
        </p>
        {provider?.detail && <p className="mt-1 font-mono text-xs break-words text-muted-foreground/80">{provider.detail}</p>}
      </div>
      {(noAccount || noServing) && (
        <Link to="/settings/inference" className="shrink-0 text-xs font-medium text-foreground underline-offset-4 hover:underline">
          {noAccount ? "Link an account" : "Model accounts"}
        </Link>
      )}
    </div>
  );
}

/** The live turn's header uses the same divider as its finished "Worked" disclosure. */
function Working({ since }: { since?: number }) {
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(t);
  }, []);
  const s = Math.max(0, Math.floor((now - (since ?? now)) / 1000));
  const label = s < 60 ? `${s}s` : formatDuration(s * 1000);
  return (
    <div className="border-b border-border/60 pt-1 pb-2">
      <div className="flex h-6 items-baseline gap-2 px-1 text-sm leading-relaxed text-muted-foreground tabular-nums">
        <span>{since === undefined ? "Working..." : `Working for ${label}`}</span>
      </div>
    </div>
  );
}
