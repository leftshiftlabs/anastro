// The Linked pull requests tab: the thread's pull requests with their state,
// after T3 Code's ThreadPullRequestsPanel (MIT; see THIRD_PARTY_NOTICES.md).
// Holding Shift shows each row's quick actions, as there.
import { useQuery } from "@tanstack/react-query";
import { ArrowUpRight, Link2, MoreHorizontal, Plus, Unlink2 } from "lucide-react";
import { type FormEvent, useEffect, useState } from "react";
import { errorMessage } from "@/api/client";
import { threadPullRequestsQuery, useLinkPullRequest, usePullRequestAction, useUnlinkPullRequest, usePullRequestEvents, useSetPullRequestStack } from "@/api/pull-requests";
import type { ThreadPullRequest } from "@/api/types";
import { ago } from "@/lib/format";
import { ACTION_LABELS, quickActions, orderPullRequests } from "@/lib/pull-requests";
import { useUi } from "@/lib/store";
import { cn } from "@/lib/utils";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../ui/menu";
import { Rows } from "../ui/skeleton";
import { showCopiedNotice } from "../ui/toast";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";
import { ActionButton, ChecksGlyph, DiffStat, PullRequestsUnavailable, StateGlyph } from "./pull-request-bits";

const SOURCE_LABELS: Record<ThreadPullRequest["source"], string> = {
  manual: "Linked by you",
  created: "Created from this thread",
  agent: "Linked by the agent",
};

/** Shift held alone: the rows show their quick actions (T3 Code's speed mode). */
function useSpeedMode() {
  const [on, setOn] = useState(false);
  useEffect(() => {
    const update = (e: KeyboardEvent) => setOn(e.shiftKey && !e.metaKey && !e.ctrlKey && !e.altKey);
    const off = () => setOn(false);
    window.addEventListener("keydown", update);
    window.addEventListener("keyup", update);
    window.addEventListener("blur", off);
    return () => {
      window.removeEventListener("keydown", update);
      window.removeEventListener("keyup", update);
      window.removeEventListener("blur", off);
    };
  }, []);
  return on;
}

function LinkForm({ thread, onDone }: { thread: string; onDone?: () => void }) {
  const [url, setUrl] = useState("");
  const link = useLinkPullRequest(thread);
  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (!url.trim()) return;
    link.mutate(url.trim(), {
      onSuccess: () => {
        setUrl("");
        onDone?.();
      },
    });
  };
  return (
    <form onSubmit={submit} className="flex w-full max-w-80 flex-col gap-1.5">
      <div className="flex gap-1.5">
        <Input
          size="sm"
          aria-label="Pull request URL or number"
          placeholder="https://github.com/owner/repo/pull/12 or #12"
          value={url}
          onChange={(e) => setUrl(e.target.value)}
        />
        <Button size="sm" variant="outline" type="submit" disabled={!url.trim() || link.isPending}>
          Link
        </Button>
      </div>
      {link.isError && (
        <p className="text-left text-destructive text-xs" role="alert">
          {errorMessage(link.error)}
        </p>
      )}
    </form>
  );
}

function Row({ thread, pr, speed }: { thread: string; pr: ThreadPullRequest; speed: boolean }) {
  const s = pr.summary;
  const unlink = useUnlinkPullRequest(thread);
  const act = usePullRequestAction(thread);
  const actions = s ? quickActions(s.state, s.draft) : [];
  const open = () => useUi.getState().inspectPullRequest(pr.repo, pr.number);
  return (
    <div className="group/pr-row relative flex min-h-11 items-center gap-2 rounded-md px-2 py-1.5 hover:bg-accent/60" data-pr={`${pr.repo}#${pr.number}`}>
      {s ? <StateGlyph state={s.state} draft={s.draft} /> : <Link2 aria-label="Waiting for GitHub" className="size-4 shrink-0 text-muted-foreground" />}
      <button type="button" onClick={open} className="flex min-w-0 flex-1 cursor-pointer flex-col items-start gap-0.5 text-left outline-none">
        <span className="flex w-full min-w-0 items-center gap-1.5 text-sm">
          <Tooltip>
            <TooltipTrigger render={<span className="shrink-0 font-mono text-muted-foreground text-xs" />}>#{pr.number}</TooltipTrigger>
            <TooltipPopup>
              {SOURCE_LABELS[pr.source]} · {ago(pr.linked_at)}
            </TooltipPopup>
          </Tooltip>
          <span className="truncate">{s?.title ?? pr.repo}</span>
          {pr.depends_on && <span className="text-2xs text-muted-foreground">after #{pr.depends_on}</span>}
          {s?.checks && s.state === "open" && <ChecksGlyph state={s.checks} />}
          {s && <span className="ml-auto" />}
          {s && <DiffStat additions={s.additions} deletions={s.deletions} />}
        </span>
        <span className="flex w-full min-w-0 items-center gap-1.5 text-2xs text-muted-foreground">
          {s?.author && <span className="max-w-28 truncate">{s.author.login}</span>}
          <span className="max-w-32 truncate font-mono">{pr.repo}</span>
          {s && (
            <span className="min-w-0 truncate font-mono">
              {s.base_branch} ← {s.head_branch}
            </span>
          )}
          {pr.error && <span className="truncate text-destructive">{pr.error}</span>}
          {s && <span className="ml-auto shrink-0">{ago(s.updated_at)}</span>}
        </span>
      </button>
      {speed && actions.length > 0 && (
        <div className="flex shrink-0 items-center gap-1" role="group" aria-label={`Quick actions for #${pr.number}`}>
          {actions.map((a) => (
            <ActionButton
              key={a}
              action={a}
              number={pr.number}
              pending={act.isPending}
              onClick={() => act.mutate({ repo: pr.repo, number: pr.number, action: a })}
            />
          ))}
        </div>
      )}
      {act.isError && (
        <span className="max-w-40 truncate text-destructive text-xs" role="alert" title={errorMessage(act.error)}>
          {errorMessage(act.error)}
        </span>
      )}
      <Menu>
        <MenuTrigger
          render={
            <Button
              variant="ghost"
              size="icon-xs"
              aria-label={`Actions for #${pr.number}`}
              className={cn("shrink-0 opacity-0 group-hover/pr-row:opacity-100 focus-visible:opacity-100 data-popup-open:opacity-100 max-md:opacity-100 pointer-coarse:opacity-100", speed && "hidden")}
            />
          }
        >
          <MoreHorizontal className="size-3.5" />
        </MenuTrigger>
        <MenuPopup align="end" side="bottom" sideOffset={4}>
          <MenuItem
            onClick={() => {
              void navigator.clipboard?.writeText(pr.url);
              showCopiedNotice("Link copied", pr.url);
            }}
          >
            <Link2 className="size-3.5" />
            Copy link
          </MenuItem>
          <MenuItem onClick={() => window.open(pr.url, "_blank", "noopener")}>
            <ArrowUpRight className="size-3.5" />
            Open on GitHub
          </MenuItem>
          {actions.map((a) => (
            <MenuItem key={a} onClick={() => act.mutate({ repo: pr.repo, number: pr.number, action: a })}>
              {ACTION_LABELS[a]}
            </MenuItem>
          ))}
          <MenuItem onClick={() => unlink.mutate({ repo: pr.repo, number: pr.number })}>
            <Unlink2 className="size-3.5" />
            Unlink from thread
          </MenuItem>
        </MenuPopup>
      </Menu>
    </div>
  );
}

/** The thread's pull requests (T3 Code's Linked pull requests tab). */
export function ThreadPullRequestsPanel({ thread }: { thread: string }) {
  usePullRequestEvents(thread);
  const list = useQuery(threadPullRequestsQuery(thread));
  const speed = useSpeedMode();
  const [linking, setLinking] = useState(false);
  if (list.isPending)
    return (
      <div className="p-4">
        <Rows n={3} />
      </div>
    );
  if (list.isError && !list.data) return <PullRequestsUnavailable error={list.error} retry={() => void list.refetch()} />;
  const prs = orderPullRequests(list.data.pull_requests);
  if (prs.length === 0)
    return (
      <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-2 p-6 text-center">
        <Link2 aria-hidden className="size-6 text-muted-foreground/60" />
        <p className="font-medium text-sm">No linked pull requests</p>
        <p className="max-w-60 text-muted-foreground text-xs">
          Pull requests the agent opens from this thread land here. Link one yourself from a URL or a number.
        </p>
        <LinkForm thread={thread} />
      </div>
    );
  const open = prs.filter((p) => !p.summary || p.summary.state === "open").length;
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain p-1.5" aria-label="Linked pull requests">
        {prs.map((pr) => (
          <Row key={`${pr.repo}#${pr.number}`} thread={thread} pr={pr} speed={speed} />
        ))}
      </div>
      <StackForm thread={thread} repos={[...new Set(prs.map((p) => p.repo))]} />
      {linking && (
        <div className="border-border/60 border-t p-2">
          <LinkForm thread={thread} onDone={() => setLinking(false)} />
        </div>
      )}
      <footer className="flex items-center justify-between border-border/60 border-t px-2 py-1.5 text-2xs text-muted-foreground">
        <span>
          {open} open · {prs.length} linked · synced {ago(list.data.synced_at)}
        </span>
        <Button size="xs" variant="ghost" onClick={() => setLinking((l) => !l)}>
          <Plus className="size-3.5" />
          Link
        </Button>
      </footer>
    </div>
  );
}

function StackForm({thread,repos}:{thread:string;repos:string[]}) {
  const [open,setOpen] = useState(false);
  const [repo,setRepo] = useState(repos[0] ?? "");
  const [numbers,setNumbers] = useState("");
  const save = useSetPullRequestStack(thread);
  return <div className="border-t border-border/60 p-2 text-xs">
    <Button size="xs" variant="ghost" onClick={() => setOpen(!open)}>Set stack order</Button>
    {open && <form className="flex flex-col gap-2" onSubmit={(e) => {
      e.preventDefault(); save.mutate({repo,numbers:numbers.trim() ? numbers.trim().split(/[ ,]+/).map((n) => Number(n.replace(/^#/,""))) : []},{onSuccess:() => setOpen(false)});
    }}>
      <label>Repository<select aria-label="Stack repository" value={repo} onChange={(e) => setRepo(e.target.value)}>{repos.map((r) => <option key={r}>{r}</option>)}</select></label>
      <Input aria-label="Stack merge order" value={numbers} onChange={(e) => setNumbers(e.target.value)} placeholder="12 13 14, bottom to top" />
      <p>Each layer must target the previous layer's branch. Link every layer first. Leave empty to clear.</p>
      <Button size="xs" type="submit" disabled={save.isPending}>Save stack</Button>
      {save.isError && <p role="alert">{errorMessage(save.error)}</p>}
    </form>}
  </div>;
}
