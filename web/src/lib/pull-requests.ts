// What the Pull request tabs work out from GitHub's answers, after T3 Code's
// pullRequestDetail.logic and pullRequestList.logic (MIT; see THIRD_PARTY_NOTICES.md).
import type { PullRequestAction, PullRequestDetail, PullRequestFile, PullRequestState, TimelineItem } from "@/api/types";

export const splitRepo = (repo: string) => {
  const [owner = "", name = ""] = repo.split("/");
  return { owner, name };
};

/** A pull request's path under its thread's, as the API takes it. */
export const pullPath = (thread: string, repo: string, number: number) => ({ id: thread, ...splitRepo(repo), number });

/** What a row's quick actions (T3 Code's speed actions) offer for a pull request in this state. */
export function quickActions(state: PullRequestState, draft: boolean): PullRequestAction[] {
  if (state === "merged") return [];
  if (state === "closed") return ["reopen"];
  return draft ? ["close", "ready"] : ["close", "merge"];
}

export const ACTION_LABELS: Record<PullRequestAction, string> = {
  merge: "Merge",
  close: "Close",
  reopen: "Reopen",
  ready: "Ready for review",
};

/** The header's main action: merge an open one, mark a draft ready, reopen a closed one. */
export function primaryAction(d: Pick<PullRequestDetail, "state" | "draft">): PullRequestAction | null {
  if (d.state === "merged") return null;
  if (d.state === "closed") return "reopen";
  return d.draft ? "ready" : "merge";
}

/** Why merging won't work now, as GitHub reports it; null when it should. */
export function mergeBlocked(d: Pick<PullRequestDetail, "mergeable" | "mergeable_state">): string | null {
  if (d.mergeable === false || d.mergeable_state === "dirty") return "It has conflicts with its base branch.";
  if (d.mergeable_state === "blocked") return "Branch protection blocks it: required reviews or checks.";
  if (d.mergeable_state === "behind") return "Its branch is behind its base.";
  return null;
}

/**
 * Its files as one git diff for the Code tab: GitHub gives each file's
 * hunks alone, without the headers a diff parser reads.
 */
export function pullRequestPatch(files: PullRequestFile[]): string {
  return files
    .filter((f) => f.patch)
    .map((f) => {
      const from = f.previous_path ?? f.path;
      const head = [`diff --git a/${from} b/${f.path}`];
      if (f.status === "added") head.push("new file mode 100644");
      if (f.status === "removed") head.push("deleted file mode 100644");
      if (f.status === "renamed" && f.previous_path) head.push(`rename from ${f.previous_path}`, `rename to ${f.path}`);
      head.push(`--- ${f.status === "added" ? "/dev/null" : `a/${from}`}`, `+++ ${f.status === "removed" ? "/dev/null" : `b/${f.path}`}`);
      return `${head.join("\n")}\n${f.patch!.replace(/\n?$/, "\n")}`;
    })
    .join("");
}

const VERDICTS: Record<string, string> = {
  approved: "approved",
  changes_requested: "requested changes",
  commented: "reviewed",
  dismissed: "had a review dismissed",
};

/** What a timeline row says happened. */
export function timelineVerb(item: TimelineItem): string {
  switch (item.kind) {
    case "commit":
      return "committed";
    case "review":
      return VERDICTS[item.state ?? ""] ?? "reviewed";
    case "review_comment":
      return item.path ? `commented on ${item.path}${item.line ? `:${item.line}` : ""}` : "commented on a line";
    default:
      return "commented";
  }
}

/** A comment or review as it goes into a message (T3 Code's Add to chat on a remark): who, where, and what, quoted. */
export function commentContext(pr: { repo: string; number: number; url: string }, item: TimelineItem): string {
  const who = item.author ? `@${item.author.login}` : "someone";
  const where = item.path ? ` on ${item.path}${item.line ? ` line ${item.line}` : ""}` : "";
  const kind = item.kind === "review" ? `${who} ${timelineVerb(item)}` : `${who}${where}`;
  const lines = [`> ${kind} in [${pr.repo}#${pr.number}](${item.url ?? pr.url}):`];
  if (item.diff_hunk) lines.push(">", "> ```diff", ...item.diff_hunk.split("\n").slice(-6).map((l) => `> ${l}`), "> ```");
  if (item.body.trim()) lines.push(">", ...item.body.trim().split("\n").map((l) => (l.trim() ? `> ${l}` : ">")));
  return `${lines.join("\n")}\n`;
}

/** Checks in a word or two: "3 passing", "1 failing, 2 passing". */
export function checksSummary(checks: PullRequestDetail["checks"]): string {
  if (checks.length === 0) return "No checks";
  const count = (states: string[]) => checks.filter((c) => states.includes(c.state)).length;
  const parts = [
    [count(["failure"]), "failing"],
    [count(["pending"]), "pending"],
    [count(["success", "neutral", "skipped"]), "passing"],
  ] as const;
  return parts
    .filter(([n]) => n > 0)
    .map(([n, w]) => `${n} ${w}`)
    .join(", ");
}

/** Copy `#12` (T3 Code's pullRequest.copyNumber, mod+Shift+K). */
export const isCopyNumber = (e: KeyboardEvent, mac: boolean) =>
  (mac ? e.metaKey : e.ctrlKey) && e.shiftKey && !e.altKey && e.code === "KeyK";

/** Stable dependency order within each repository. Missing parents stay visible. */
export function orderPullRequests(rows: import("@/api/types").ThreadPullRequest[]) {
  const out: typeof rows = [];
  const seen = new Set<string>();
  const visit = (row: (typeof rows)[number]) => {
    const key = `${row.repo}#${row.number}`;
    if (seen.has(key)) return;
    seen.add(key);
    const parent = rows.find((r) => r.repo === row.repo && r.number === row.depends_on);
    if (parent) visit(parent);
    out.push(row);
  };
  rows.forEach(visit);
  return out;
}
