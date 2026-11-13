// The Pull request tab's Code: its files in the Diff tab's Pierre view, each
// tickable as viewed, after T3 Code's PullRequestCodeTab and its files-viewed
// store (MIT; see THIRD_PARTY_NOTICES.md). GitHub keeps viewed per person,
// so ticking takes a linked GitHub account; a viewed file starts collapsed.
import type { CodeViewDiffItem, CodeViewItem, SelectedLineRange } from "@pierre/diffs";
import { useQuery } from "@tanstack/react-query";
import { ChevronDown, ChevronRight } from "lucide-react";
import { useMemo, useState } from "react";
import { errorMessage } from "@/api/client";
import { pullRequestFilesQuery, useCreateReviewComment, useSetFileViewed } from "@/api/pull-requests";
import type { PullRequestDetail, TimelineItem } from "@/api/types";
import { codeContext } from "@/lib/chat-context";
import { diffSelection } from "@/lib/diff-comments";
import { buildFileDiffIdentityKey, DIFF_THEMES, fnv1a32, getRenderablePatch, resolveFileDiffPath } from "@/lib/diff-rendering";
import { pullRequestPatch } from "@/lib/pull-requests";
import { useUi } from "@/lib/store";
import { Markdown } from "../chat/markdown";
import { DiffPanelLoadingState } from "../diff-panel";
import { type LineCommentGroup, selectionSide, useLineComments } from "../line-comments";
import { PREFERRED_HIGHLIGHTER, StyledDiffCodeView } from "../pierre";
import { Button } from "../ui/button";

type PrComments = LineCommentGroup & { github?: TimelineItem[] };

export function PullRequestCode({ thread, d }: { thread: string; d: PullRequestDetail }) {
  const theme = useUi((s) => s.theme);
  const prefs = useUi((s) => s.diffPrefs);
  const q = useQuery(pullRequestFilesQuery(thread, d.repo, d.number));
  const setViewed = useSetFileViewed(thread, d.repo, d.number);
  const [selectedLines, setSelectedLines] = useState<{ id: string; range: SelectedLineRange } | null>(null);
  const postComment = useCreateReviewComment(thread,d.repo,d.number);
  const comments = useLineComments(thread, () => setSelectedLines(null), d.acting_as.can_act ? {
    label:`Post on GitHub as ${d.acting_as.login}`,
    send: (c) => {
      const file = parsed.find((f) => c.item === `pr:${d.number}:${buildFileDiffIdentityKey(f)}`);
      if (!file) throw new Error("Reload the changed file before commenting");
      return postComment.mutateAsync({body:c.text,path:resolveFileDiffPath(file),line:c.line,side:c.side === "deletions" ? "LEFT" : "RIGHT",head_sha:d.head_sha,...(c.startLine ? {start_line:c.startLine,start_side:c.startSide === "deletions" ? "LEFT" : "RIGHT"}: {})});
    },
  } : undefined);
  // Your own opening and closing, over what being viewed implies.
  const [toggled, setToggled] = useState<ReadonlyMap<string, boolean>>(new Map());
  const files = q.data?.files;
  const patch = useMemo(
    () => (files ? getRenderablePatch(pullRequestPatch(files), `pr:${d.repo}#${d.number}:${d.head_sha}`) : null),
    [files, d.repo, d.number, d.head_sha],
  );
  if (q.isPending) return <DiffPanelLoadingState label="Loading changes..." />;
  if (q.isError)
    return (
      <div className="flex flex-1 flex-col items-center justify-center gap-3 px-6 text-center text-xs" role="alert">
        <p className="text-destructive">{errorMessage(q.error)}</p>
        <Button size="xs" variant="outline" onClick={() => void q.refetch()}>
          Try again
        </Button>
      </div>
    );
  const byPath = new Map(q.data.files.map((f) => [f.path, f]));
  const parsed = patch?.kind === "files" ? patch.files : [];
  const viewedCount = q.data.files.filter((f) => f.viewed === "viewed").length;
  const isCollapsed = (path: string) => toggled.get(path) ?? byPath.get(path)?.viewed === "viewed";
  const toggle = (path: string) => setToggled((t) => new Map(t).set(path, !isCollapsed(path)));
  const timelineVersion = fnv1a32(JSON.stringify(d.timeline));
  const items: CodeViewDiffItem<PrComments>[] = parsed.map((fileDiff) => {
    const key = buildFileDiffIdentityKey(fileDiff);
    const path = resolveFileDiffPath(fileDiff);
    const collapsed = isCollapsed(path);
    const at = `pr:${d.number}:${key}`;
    const annotations: {side:"additions"|"deletions";lineNumber:number;metadata:PrComments}[] = comments.annotations(at);
    for (const comment of d.timeline) {
      if (comment.kind !== "review_comment" || comment.path !== path || !comment.line || comment.outdated) continue;
      const side = comment.side === "LEFT" ? "deletions" : "additions";
      const existing = annotations.find((a) => a.side === side && a.lineNumber === comment.line);
      if (existing) (existing.metadata.github ??= []).push(comment);
      else annotations.push({side,lineNumber:comment.line,metadata:{entries:[],github:[comment]}});
    }
    return {
      id: key,
      type: "diff",
      fileDiff,
      collapsed,
      annotations,
      version: fnv1a32(`${key}:${collapsed ? 1 : 0}:${byPath.get(path)?.viewed ?? ""}:${comments.signature(at)}:${d.updated_at}:${timelineVersion}`),
    };
  });
  const pathOf = new Map(parsed.map((f) => [buildFileDiffIdentityKey(f), resolveFileDiffPath(f)]));
  const fileOf = new Map(parsed.map((f) => [buildFileDiffIdentityKey(f), f]));
  const withoutPatch = q.data.files.filter((f) => !f.patch);

  // Lines picked in the gutter go into the thread's draft, as in the Diff tab.
  const beginComment = (range: SelectedLineRange | null, context: { item: CodeViewItem<LineCommentGroup> }) => {
    const f = context.item.type === "diff" ? fileOf.get(context.item.id) : undefined;
    const lines = f && range ? diffSelection(f, range) : null;
    if (!f || !range || !lines) return;
    comments.begin({
      item: `pr:${d.number}:${context.item.id}`,
      side: selectionSide(range),
      line: range.end,
      ...(range.start !== range.end ? {startLine:range.start,startSide:range.side} : {}),
      rangeLabel: lines.rangeLabel,
      context: codeContext(`${d.repo}#${d.number} ${resolveFileDiffPath(f)}`, lines.start, lines.end, lines.diff, "diff"),
    });
  };

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex shrink-0 items-center justify-between gap-2 border-border/60 border-b px-3 py-1.5 text-2xs text-muted-foreground">
        <span>
          {q.data.files.length} {q.data.files.length === 1 ? "file" : "files"}
          {q.data.viewed_available && ` · ${viewedCount} viewed`}
        </span>
        {!q.data.viewed_available && <span>Link your GitHub account (Settings → Account) to tick files viewed.</span>}
        {setViewed.isError && <span className="text-destructive">{errorMessage(setViewed.error)}</span>}
      </div>
      {withoutPatch.length > 0 && (
        <p className="shrink-0 px-3 py-1 text-2xs text-muted-foreground/75">
          GitHub shows no diff for {withoutPatch.map((f) => f.path).join(", ")} (binary or too large).
        </p>
      )}
      {items.length === 0 ? (
        <div className="flex flex-1 items-center justify-center text-muted-foreground text-xs">No changes to show.</div>
      ) : (
        <StyledDiffCodeView
          key={d.head_sha}
          className="h-full min-h-0 flex-1 overflow-auto"
          items={items}
          renderHeaderPrefix={(item) => {
            const path = pathOf.get(item.id) ?? "";
            return (
              <button
                type="button"
                aria-label={item.collapsed ? `Expand ${path}` : `Collapse ${path}`}
                className="inline-flex size-5 cursor-pointer items-center justify-center text-muted-foreground hover:text-foreground"
                onClick={() => toggle(path)}
              >
                {item.collapsed ? <ChevronRight className="size-3.5" /> : <ChevronDown className="size-3.5" />}
              </button>
            );
          }}
          renderHeaderFilenameSuffix={(item) => {
            const path = pathOf.get(item.id) ?? "";
            const f = byPath.get(path);
            if (!q.data.viewed_available || !f) return null;
            const viewed = f.viewed === "viewed";
            return (
              <label className="ms-2 inline-flex cursor-pointer items-center gap-1 text-2xs text-muted-foreground" title={f.viewed === "dismissed" ? "Changed since you viewed it" : undefined}>
                <input
                  type="checkbox"
                  aria-label={`Viewed ${path}`}
                  checked={viewed}
                  onChange={(e) => {
                    setViewed.mutate({ path, viewed: e.target.checked });
                    setToggled((t) => {
                      const next = new Map(t);
                      next.delete(path);
                      return next;
                    });
                  }}
                />
                {f.viewed === "dismissed" ? "Viewed (changed)" : "Viewed"}
              </label>
            );
          }}
          selectedLines={selectedLines}
          onSelectedLinesChange={setSelectedLines}
          renderAnnotation={(...[annotation]) => <>
            {annotation.metadata.entries.length > 0 && comments.render(annotation.metadata)}
            {annotation.metadata.github && <div className="border-y border-border/50 bg-muted/30 p-3 text-xs">
            {annotation.metadata.github.map((comment) => <div key={comment.id}>
              <a href={comment.url ?? undefined} target="_blank" rel="noreferrer" className="text-muted-foreground">{comment.author?.login ?? "GitHub"} on GitHub</a>
              <Markdown text={comment.body} />
            </div>)}
          </div>}
          </>}
          options={{
            diffStyle: prefs.layout === "split" ? "split" : "unified",
            lineDiffType: "none",
            overflow: prefs.wrap ? "wrap" : "scroll",
            theme: DIFF_THEMES,
            preferredHighlighter: PREFERRED_HIGHLIGHTER,
            themeType: theme,
            stickyHeaders: true,
            enableGutterUtility: comments.enabled && !comments.writing,
            enableLineSelection: comments.enabled && !comments.writing,
            onGutterUtilityClick: beginComment,
          }}
        />
      )}
    </div>
  );
}
