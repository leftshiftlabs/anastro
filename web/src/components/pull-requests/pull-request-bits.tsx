// Shared pieces of the Pull request tabs, after T3 Code's pullRequestIcons,
// PullRequestsUnavailableState and PullRequestSpeedActions (MIT; see THIRD_PARTY_NOTICES.md).
import {
  CircleCheck,
  CircleDot,
  CircleX,
  GitMerge,
  GitPullRequestArrow,
  GitPullRequestClosed,
  GitPullRequestDraft,
  type LucideIcon,
} from "lucide-react";
import { ApiError, errorMessage } from "@/api/client";
import type { ChecksState, PullRequestAction, PullRequestState } from "@/api/types";
import { ACTION_LABELS } from "@/lib/pull-requests";
import { cn } from "@/lib/utils";
import { Button } from "../ui/button";
import { Spinner } from "../ui/spinner";

export const STATE_PRESENTATION: Record<PullRequestState | "draft", { label: string; tone: string; Icon: LucideIcon }> = {
  open: { label: "Open", tone: "text-emerald-600 dark:text-emerald-300/90", Icon: GitPullRequestArrow },
  draft: { label: "Draft", tone: "text-zinc-500 dark:text-zinc-400/80", Icon: GitPullRequestDraft },
  closed: { label: "Closed", tone: "text-red-600 dark:text-red-300/90", Icon: GitPullRequestClosed },
  merged: { label: "Merged", tone: "text-violet-600 dark:text-violet-300/90", Icon: GitMerge },
};

export const presentation = (state: PullRequestState, draft: boolean) => STATE_PRESENTATION[state === "open" && draft ? "draft" : state];

export function StateGlyph({ state, draft, className }: { state: PullRequestState; draft: boolean; className?: string }) {
  const p = presentation(state, draft);
  return <p.Icon role="img" aria-label={p.label} className={cn("size-4 shrink-0", p.tone, className)} />;
}

const CHECKS: Record<ChecksState, { label: string; tone: string; Icon: LucideIcon }> = {
  success: { label: "Checks passed", tone: "text-emerald-600 dark:text-emerald-300/90", Icon: CircleCheck },
  failure: { label: "Checks failed", tone: "text-red-600 dark:text-red-300/90", Icon: CircleX },
  pending: { label: "Checks running", tone: "text-amber-600 dark:text-amber-300/90", Icon: CircleDot },
};

export function ChecksGlyph({ state }: { state: ChecksState }) {
  const c = CHECKS[state];
  return <c.Icon role="img" aria-label={c.label} className={cn("size-3.5 shrink-0", c.tone)} />;
}

export function DiffStat({ additions, deletions }: { additions: number; deletions: number }) {
  return (
    <span className="inline-flex shrink-0 gap-1 font-mono text-2xs tabular-nums">
      <span className="text-emerald-600 dark:text-emerald-300/90">+{additions}</span>
      <span className="text-red-600 dark:text-red-300/90">-{deletions}</span>
    </span>
  );
}

/**
 * What the tabs show when GitHub isn't there to read (T3 Code's
 * PullRequestsUnavailableState): off on this cluster, no app yet, or an error.
 */
export function PullRequestsUnavailable({ error, retry }: { error: unknown; retry?: () => void }) {
  const status = error instanceof ApiError ? error.status : 0;
  const [title, how] =
    status === 503
      ? [
          "GitHub isn't enabled on this cluster",
          "A cluster admin turns it on with [integrations.github] enabled = true in the cluster's config, then registers the GitHub App: Settings → Integrations → GitHub, or anastroctl apps github setup create.",
        ]
      : status === 409
        ? [
            "This cluster has no GitHub App yet",
            "A cluster admin registers it (Settings → Integrations → GitHub, or anastroctl apps github setup create), and an org admin installs it on the org's repositories (anastroctl apps github installation add).",
          ]
        : ["Pull requests unavailable", null];
  return (
    <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-2 px-6 text-center" role="status">
      <p className="font-medium text-sm">{title}</p>
      {how && <p className="max-w-80 text-muted-foreground text-xs">{how}</p>}
      <p className="max-w-80 text-muted-foreground/70 text-xs">{errorMessage(error)}</p>
      {retry && status !== 503 && status !== 409 && (
        <Button size="xs" variant="outline" onClick={retry}>
          Try again
        </Button>
      )}
    </div>
  );
}

const ACTION_ICONS: Record<PullRequestAction, LucideIcon> = {
  merge: GitMerge,
  close: GitPullRequestClosed,
  reopen: GitPullRequestArrow,
  ready: GitPullRequestArrow,
};

/** One quick action (T3 Code's speed actions): what it does to #n, right away. */
export function ActionButton({
  action,
  number,
  pending,
  disabled,
  onClick,
  size = "xs",
}: {
  action: PullRequestAction;
  number: number;
  pending: boolean;
  disabled?: boolean;
  onClick: () => void;
  size?: "xs" | "sm";
}) {
  const Icon = ACTION_ICONS[action];
  const label = ACTION_LABELS[action];
  return (
    <Button
      size={size}
      variant={action === "close" ? "destructive-outline" : action === "merge" ? "default" : "outline"}
      disabled={pending || disabled}
      aria-label={`${label} #${number}`}
      onClick={onClick}
    >
      {pending ? <Spinner className="size-3" /> : <Icon aria-hidden className="size-3" />}
      {label}
    </Button>
  );
}
