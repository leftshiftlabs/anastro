// The Pull request tab: one pull request's Summary, Guide, Timeline and Code,
// reviewing it, and merging, closing, reopening or marking it ready, after
// T3 Code's PullRequestDetailPanel, PullRequestReviewForm,
// PullRequestTimelineTab and PullRequestGuideTab (MIT; see THIRD_PARTY_NOTICES.md).
import { useQuery } from "@tanstack/react-query";
import {
  ArrowUpRight,
  Check,
  ChevronDown,
  FileDiff,
  GitCommitHorizontal,
  Hash,
  Link2,
  MessageSquare,
  MessageSquarePlus,
  MoreHorizontal,
  ScrollText,
  XCircle,
} from "lucide-react";
import { lazy, type ReactNode, Suspense, useEffect, useEffectEvent, useState } from "react";
import { errorMessage } from "@/api/client";
import { pullRequestQuery, useCreateReviewComment, usePullRequestEvents, useAskForGuide, usePullRequestAction, useSubmitReview } from "@/api/pull-requests";
import type { MergeMethod, PullRequestDetail, ReviewVerdict, TimelineItem } from "@/api/types";
import { addToDraft } from "@/lib/chat-context";
import { ago } from "@/lib/format";
import {
  ACTION_LABELS,
  checksSummary,
  commentContext,
  isCopyNumber,
  mergeBlocked,
  primaryAction,
  quickActions,
  timelineVerb,
} from "@/lib/pull-requests";
import { isMac, MOD, SHIFT } from "@/lib/shortcuts";
import { useUi } from "@/lib/store";
import { cn } from "@/lib/utils";
import { Markdown } from "../chat/markdown";
import { Button } from "../ui/button";
import { Menu, MenuItem, MenuPopup, MenuShortcut, MenuTrigger } from "../ui/menu";
import { Rows } from "../ui/skeleton";
import { Textarea } from "../ui/textarea";
import { showCopiedNotice } from "../ui/toast";
import { ToggleGroup, ToggleGroupItem } from "../ui/toggle-group";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";
import { ActionButton, ChecksGlyph, DiffStat, presentation, PullRequestsUnavailable } from "./pull-request-bits";

const PullRequestCode = lazy(() => import("./pull-request-code").then((m) => ({ default: m.PullRequestCode })));

export const COPY_NUMBER_SHORTCUT = `${MOD}${SHIFT}K`;

type Tab = "summary" | "guide" | "timeline" | "code";

const TABS: { value: Tab; label: string }[] = [
  { value: "summary", label: "Summary" },
  { value: "guide", label: "Guide" },
  { value: "timeline", label: "Timeline" },
  { value: "code", label: "Code" },
];

const METHOD_LABELS: Record<MergeMethod, string> = { merge: "Create a merge commit", squash: "Squash and merge", rebase: "Rebase and merge" };

/** Your words for the thread's agent, in its composer, as a block of their own. */
function addToChat(thread: string, text: string) {
  addToDraft(thread, text);
  showCopiedNotice("Added to chat");
}

function ActingNote({ d }: { d: PullRequestDetail }) {
  const a = d.acting_as;
  return (
    <p className="text-2xs text-muted-foreground" data-acting-as={a.kind}>
      {a.can_act
        ? a.kind === "user"
          ? `You act on GitHub as ${a.login}.`
          : `You act on GitHub as ${a.login}, the app: link your GitHub account (Settings → Account) to act as yourself.`
        : (a.reason ?? "You can't act on this pull request.")}
    </p>
  );
}

function Header({ thread, d }: { thread: string; d: PullRequestDetail }) {
  const p = presentation(d.state, d.draft);
  const act = usePullRequestAction(thread);
  const [method, setMethod] = useState<MergeMethod | undefined>();
  const merge = method && d.merge_methods.includes(method) ? method : d.merge_methods[0];
  const primary = primaryAction(d);
  const blocked = primary === "merge" ? mergeBlocked(d) : null;
  const run = (action: NonNullable<ReturnType<typeof primaryAction>>) =>
    act.mutate(
      { repo: d.repo, number: d.number, action, ...(action === "merge" ? { merge_method: merge, head_sha: d.head_sha } : {}) },
      { onSuccess: (r) => showCopiedNotice(`${ACTION_LABELS[action]}: done`, `as ${r.acting_as.login}`) },
    );
  const others = quickActions(d.state, d.draft).filter((a) => a !== primary);
  return (
    <div className="flex shrink-0 flex-col gap-1.5 border-border/60 border-b px-4 pt-2 pb-2.5">
      <div className="flex min-w-0 items-center gap-2 text-xs text-muted-foreground">
        <span className={cn("inline-flex shrink-0 items-center gap-1 font-medium", p.tone)}>
          <p.Icon aria-hidden className="size-3.5" />
          {p.label}
        </span>
        <a href={d.url} target="_blank" rel="noreferrer" className="truncate font-mono hover:text-foreground">
          {d.repo}#{d.number}
        </a>
        <span className="ml-auto flex shrink-0 items-center gap-1">
          {primary && d.acting_as.can_act && (
            <span className="inline-flex">
              <Tooltip>
                <TooltipTrigger
                  render={
                    <span className="inline-flex">
                      <ActionButton action={primary} number={d.number} pending={act.isPending} onClick={() => run(primary)} />
                    </span>
                  }
                />
                <TooltipPopup>{blocked ?? (primary === "merge" && merge ? METHOD_LABELS[merge] : ACTION_LABELS[primary])}</TooltipPopup>
              </Tooltip>
              {primary === "merge" && d.merge_methods.length > 1 && (
                <Menu>
                  <MenuTrigger render={<Button size="icon-xs" variant="ghost" aria-label="Merge method" />}>
                    <ChevronDown className="size-3.5" />
                  </MenuTrigger>
                  <MenuPopup align="end">
                    {d.merge_methods.map((m) => (
                      <MenuItem key={m} onClick={() => setMethod(m)}>
                        {m === merge ? <Check className="size-3.5" /> : <span className="size-3.5" />}
                        {METHOD_LABELS[m]}
                      </MenuItem>
                    ))}
                  </MenuPopup>
                </Menu>
              )}
            </span>
          )}
          <Menu>
            <MenuTrigger render={<Button size="icon-xs" variant="ghost" aria-label="Pull request actions" />}>
              <MoreHorizontal className="size-3.5" />
            </MenuTrigger>
            <MenuPopup align="end">
              <MenuItem onClick={() => copyNumber(d.number)}>
                <Hash className="size-3.5" />
                Copy PR number
                <MenuShortcut>{COPY_NUMBER_SHORTCUT}</MenuShortcut>
              </MenuItem>
              <MenuItem
                onClick={() => {
                  void navigator.clipboard?.writeText(d.url);
                  showCopiedNotice("PR link copied", d.url);
                }}
              >
                <Link2 className="size-3.5" />
                Copy link
              </MenuItem>
              <MenuItem onClick={() => window.open(d.url, "_blank", "noopener")}>
                <ArrowUpRight className="size-3.5" />
                Open on GitHub
              </MenuItem>
              <MenuItem onClick={() => addToChat(thread, `[${d.repo}#${d.number}](${d.url}): ${d.title}\n`)}>
                <MessageSquarePlus className="size-3.5" />
                Add to chat
              </MenuItem>
              {d.acting_as.can_act &&
                others.map((a) => (
                  <MenuItem key={a} onClick={() => run(a)}>
                    {ACTION_LABELS[a]}
                  </MenuItem>
                ))}
            </MenuPopup>
          </Menu>
        </span>
      </div>
      <h2 className="font-semibold text-base leading-snug">{d.title}</h2>
      <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 text-muted-foreground text-xs">
        {d.author && <span className="font-medium text-foreground">{d.author.login}</span>}
        <span>updated {ago(d.updated_at)}</span>
        <span className="min-w-0 truncate font-mono text-2xs">
          {d.base_branch} ← {d.head_branch}
        </span>
        <span className="inline-flex items-center gap-1">
          <FileDiff aria-hidden className="size-3" />
          {d.changed_files} {d.changed_files === 1 ? "file" : "files"}
        </span>
        <DiffStat additions={d.additions} deletions={d.deletions} />
      </div>
      <ActingNote d={d} />
      {act.isError && (
        <p className="text-destructive text-xs" role="alert">
          {errorMessage(act.error)}
        </p>
      )}
    </div>
  );
}

function copyNumber(n: number) {
  void navigator.clipboard?.writeText(`#${n}`);
  showCopiedNotice("PR number copied", `#${n}`);
}

const VERDICTS: { value: ReviewVerdict; label: string; icon: ReactNode }[] = [
  { value: "comment", label: "Comment", icon: <MessageSquare className="size-3" /> },
  { value: "approve", label: "Approve", icon: <Check className="size-3" /> },
  { value: "request_changes", label: "Request changes", icon: <XCircle className="size-3" /> },
];

/** Comment, approve or request changes (T3 Code's PullRequestReviewForm). */
function ReviewForm({ thread, d }: { thread: string; d: PullRequestDetail }) {
  const [verdict, setVerdict] = useState<ReviewVerdict>("comment");
  const [body, setBody] = useState("");
  const submit = useSubmitReview(thread, d.repo, d.number);
  const ok = verdict === "approve" || body.trim().length > 0;
  const send = () =>
    ok &&
    !submit.isPending &&
    submit.mutate(
      { verdict, body },
      {
        onSuccess: (r) => {
          setBody("");
          showCopiedNotice(verdict === "approve" ? "Pull request approved" : verdict === "comment" ? "Review submitted" : "Changes requested", `as ${r.acting_as.login}`);
        },
      },
    );
  return (
    <section aria-label="Review" className="flex flex-col gap-2 rounded-lg border border-border/70 p-3">
      <Textarea
        aria-label="Review summary"
        rows={3}
        value={body}
        placeholder={verdict === "approve" ? "Summarize your review (optional)" : "Summarize your review"}
        onChange={(e) => setBody(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
            e.preventDefault();
            send();
          }
        }}
      />
      <div className="flex flex-wrap items-center justify-end gap-2">
        <ToggleGroup
          aria-label="Review verdict"
          variant="segmented"
          className="mr-auto"
          value={[verdict]}
          onValueChange={(v) => v[0] && setVerdict(v[0] as ReviewVerdict)}
        >
          {VERDICTS.map((v) => (
            <ToggleGroupItem key={v.value} value={v.value} aria-label={v.label} className="gap-1 px-2 text-xs">
              {v.icon}
              {v.label}
            </ToggleGroupItem>
          ))}
        </ToggleGroup>
        <Button size="xs" disabled={!ok || submit.isPending} onClick={send}>
          {submit.isPending ? "Submitting..." : "Submit review"}
        </Button>
      </div>
      {submit.isError && (
        <p className="text-destructive text-xs" role="alert">
          {errorMessage(submit.error)} Your draft is still here to try again.
        </p>
      )}
    </section>
  );
}

function Summary({ thread, d }: { thread: string; d: PullRequestDetail }) {
  return (
    <div className="flex flex-col gap-4 p-4">
      {d.body.trim() ? <Markdown text={d.body} /> : <p className="text-muted-foreground text-sm italic">No description.</p>}
      <section aria-label="Checks" className="flex flex-col gap-1">
        <h3 className="flex items-center gap-1.5 font-medium text-xs">
          {d.checks_state && <ChecksGlyph state={d.checks_state} />}
          Checks · {checksSummary(d.checks)}
        </h3>
        {d.checks.map((c) => (
          <a
            key={c.name}
            href={c.url ?? undefined}
            target="_blank"
            rel="noreferrer"
            className="flex items-center gap-1.5 text-muted-foreground text-xs hover:text-foreground"
          >
            <ChecksGlyph state={c.state === "failure" ? "failure" : c.state === "pending" ? "pending" : "success"} />
            <span className="truncate">{c.name}</span>
            {c.description && <span className="truncate text-muted-foreground/70">{c.description}</span>}
          </a>
        ))}
      </section>
      {d.acting_as.can_act && d.state === "open" && <ReviewForm thread={thread} d={d} />}
    </div>
  );
}

function Guide({ thread, d }: { thread: string; d: PullRequestDetail }) {
  const ask = useAskForGuide(thread);
  const g = d.guide;
  const write = (label: string) => (
    <Button size="sm" variant="outline" disabled={ask.isPending || ask.isSuccess} onClick={() => ask.mutate(d)}>
      <ScrollText aria-hidden className="size-3.5" />
      {ask.isSuccess ? "Asked the agent" : label}
    </Button>
  );
  if (!g)
    return (
      <div className="flex flex-col items-center justify-center gap-2 px-4 py-10 text-center">
        <p className="font-medium text-sm">No review guide yet</p>
        <p className="max-w-md text-muted-foreground text-xs">
          A guide is a tour of the change: stops through the code in reading order, with the calls only a maintainer can make. The thread's
          agent writes it.
        </p>
        {d.acting_as.can_act && write("Write guide")}
        {ask.isError && <p className="text-destructive text-xs">{errorMessage(ask.error)}</p>}
      </div>
    );
  const stale = g.head_sha && g.head_sha !== d.head_sha;
  return (
    <div className="flex flex-col gap-3 p-4">
      {stale && (
        <div className="flex items-center gap-2 rounded-md border border-warning/32 bg-warning-surface px-3 py-2 text-xs" role="status">
          Written before the latest push.
          {d.acting_as.can_act && <span className="ml-auto">{write("Rewrite")}</span>}
        </div>
      )}
      <Markdown text={g.summary} />
      <ol className="flex flex-col gap-2">
        {g.stops.map((s, i) => (
          <li key={i} className="rounded-lg border border-border/70 p-3">
            <div className="flex items-center gap-2 text-sm">
              <span className="font-mono text-muted-foreground text-xs">{i + 1}</span>
              <span className="font-medium">{s.title}</span>
            </div>
            {s.path && (
              <p className="mt-0.5 font-mono text-2xs text-muted-foreground">
                {s.path}
                {s.start_line ? `:${s.start_line}${s.end_line && s.end_line !== s.start_line ? `-${s.end_line}` : ""}` : ""}
              </p>
            )}
            <div className="mt-2">
              <Markdown text={s.note} />
            </div>
          </li>
        ))}
      </ol>
    </div>
  );
}

function TimelineRow({ thread, d, item }: { thread: string; d: PullRequestDetail; item: TimelineItem }) {
  const reply = useCreateReviewComment(thread,d.repo,d.number);
  const [replying,setReplying] = useState(false);
  const [body,setBody] = useState("");
  const commit = item.kind === "commit";
  return (
    <li className="group/event flex gap-2.5 py-2" data-kind={item.kind}>
      <span className="mt-0.5 flex size-5 shrink-0 items-center justify-center rounded-full bg-muted text-muted-foreground">
        {commit ? <GitCommitHorizontal className="size-3" /> : item.kind === "review" ? <Check className="size-3" /> : <MessageSquare className="size-3" />}
      </span>
      <div className="min-w-0 flex-1">
        <div className="flex min-w-0 items-center gap-1.5 text-xs text-muted-foreground">
          <span className="font-semibold text-foreground">{item.author?.login ?? "ghost"}</span>
          <span className="truncate">{timelineVerb(item)}</span>
          {commit && <code className="font-mono text-2xs">{item.id.slice(0, 7)}</code>}
          <span className="shrink-0">{ago(item.at)}</span>
          {!commit && item.body.trim() !== "" && (
            <Tooltip>
              <TooltipTrigger
                render={
                  <Button
                    size="icon-xs"
                    variant="ghost"
                    aria-label="Add to chat"
                    className="ml-auto opacity-0 group-hover/event:opacity-100 focus-visible:opacity-100 max-md:opacity-100 pointer-coarse:opacity-100"
                    onClick={() => addToChat(thread, commentContext(d, item))}
                  />
                }
              >
                <MessageSquarePlus className="size-3.5" />
              </TooltipTrigger>
              <TooltipPopup>Add to chat</TooltipPopup>
            </Tooltip>
          )}
        </div>
        {commit ? (
          <p className="mt-0.5 truncate text-sm">{item.body.split("\n")[0]}</p>
        ) : (
          item.body.trim() && (
            <div className="mt-1.5 text-sm">
              <Markdown text={item.body} />
            </div>
          )
        )}
        {item.kind === "review_comment" && d.acting_as.can_act && <div className="mt-2">
          <Button size="xs" variant="ghost" onClick={() => setReplying(!replying)}>Reply on GitHub</Button>
          {replying && <form onSubmit={(event) => {event.preventDefault(); reply.mutate({body,in_reply_to:Number(item.in_reply_to ?? item.id)},{onSuccess:() => {setReplying(false);setBody("");}});}}>
            <Textarea aria-label="GitHub reply" disabled={reply.isPending} value={body} onChange={(event) => setBody(event.target.value)} />
            <Button type="submit" size="xs" disabled={!body.trim() || reply.isPending}>Post reply as {d.acting_as.login}</Button>
            {reply.isError && <p role="alert">{errorMessage(reply.error)}</p>}
          </form>}
        </div>}
      </div>
    </li>
  );
}

function Timeline({ thread, d }: { thread: string; d: PullRequestDetail }) {
  const [order, setOrder] = useState<"newest" | "oldest">("newest");
  const items = order === "newest" ? [...d.timeline].reverse() : d.timeline;
  return (
    <div className="flex flex-col px-4 py-2">
      <div className="flex items-center justify-between text-2xs text-muted-foreground">
        <span>
          {d.commits} {d.commits === 1 ? "commit" : "commits"} · {d.comments} {d.comments === 1 ? "comment" : "comments"}
        </span>
        <Button size="xs" variant="ghost" onClick={() => setOrder(order === "newest" ? "oldest" : "newest")}>
          {order === "newest" ? "Newest first" : "Oldest first"}
        </Button>
      </div>
      {items.length === 0 ? (
        <p className="py-6 text-center text-muted-foreground text-xs">Nothing yet.</p>
      ) : (
        <ol aria-label="Timeline">
          {items.map((item) => (
            <TimelineRow key={`${item.kind}:${item.id}`} thread={thread} d={d} item={item} />
          ))}
        </ol>
      )}
    </div>
  );
}

/** One pull request (T3 Code's PullRequestDetailPanel); mod+Shift+K copies its number. */
export function PullRequestPanel({ thread, repo, number }: { thread: string; repo: string; number: number }) {
  usePullRequestEvents(thread);
  const q = useQuery(pullRequestQuery(thread, repo, number));
  const [tab, setTab] = useState<Tab>("summary");
  const onKey = useEffectEvent((e: KeyboardEvent) => {
    if (!isCopyNumber(e, isMac) || e.defaultPrevented) return;
    const target = e.composedPath()[0] ?? e.target;
    if (target instanceof Element && target.closest("[data-terminal-id]")) return;
    e.preventDefault();
    e.stopPropagation();
    if (!e.repeat) copyNumber(number);
  });
  useEffect(() => {
    const listener = (e: KeyboardEvent) => onKey(e);
    window.addEventListener("keydown", listener, true);
    return () => window.removeEventListener("keydown", listener, true);
  }, []);
  if (q.isPending)
    return (
      <div className="p-4">
        <Rows n={4} />
      </div>
    );
  if (q.isError && !q.data) return <PullRequestsUnavailable error={q.error} retry={() => void q.refetch()} />;
  const d = q.data;
  return (
    <div className="flex h-full min-h-0 w-full flex-col bg-background" aria-label={`Pull request #${number}`}>
      <Header thread={thread} d={d} />
      <div role="tablist" aria-label="Pull request" className="flex shrink-0 items-center gap-1 border-border/60 border-b px-3 py-1">
        {TABS.map((t) => (
          <button
            key={t.value}
            type="button"
            role="tab"
            aria-selected={tab === t.value}
            onClick={() => setTab(t.value)}
            className={cn(
              "cursor-pointer rounded-md px-2 py-1 text-xs",
              tab === t.value ? "bg-accent text-foreground" : "text-muted-foreground hover:bg-accent/60 hover:text-foreground",
            )}
          >
            {t.label}
          </button>
        ))}
      </div>
      <div className={cn("min-h-0 flex-1", tab === "code" ? "flex flex-col" : "overflow-y-auto")}>
        {tab === "summary" ? (
          <Summary thread={thread} d={d} />
        ) : tab === "guide" ? (
          <Guide thread={thread} d={d} />
        ) : tab === "timeline" ? (
          <Timeline thread={thread} d={d} />
        ) : (
          <Suspense
            fallback={
              <div className="p-4">
                <Rows n={3} />
              </div>
            }
          >
            <PullRequestCode thread={thread} d={d} />
          </Suspense>
        )}
      </div>
    </div>
  );
}

/** The tab's title: its number, then its title once read. */
export function usePullRequestTitle(thread: string | undefined, repo: string, number: number) {
  const q = useQuery({ ...pullRequestQuery(thread ?? "", repo, number), enabled: !!thread });
  return q.data ? `#${number} ${q.data.title}` : `#${number}`;
}

/** Opening the Pull request tab from the + menu: the thread's newest linked pull request. */
export function openLatestPullRequest(prs: { repo: string; number: number }[] | undefined) {
  const pr = prs?.[0];
  if (pr) useUi.getState().inspectPullRequest(pr.repo, pr.number);
}
