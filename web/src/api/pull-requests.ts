import { queryOptions, useMutation, useQueryClient } from "@tanstack/react-query";
import { useEffect } from "react";
import { bindSensitiveAccountUrl } from "@/lib/account-generation";
import { pullPath, splitRepo } from "@/lib/pull-requests";
import { api, call } from "./client";
import type { MergeMethod, PullRequestAction, ReviewVerdict } from "./types";

export const threadPullRequestsQuery = (thread: string) =>
  queryOptions({
    queryKey: ["thread", thread, "pull-requests"],
    queryFn: () => call(api.GET("/v1/threads/{id}/pull-requests", { params: { path: { id: thread } } })),
    refetchInterval: 60_000,
    staleTime: 15_000,
  });

export const pullRequestQuery = (thread: string, repo: string, number: number) =>
  queryOptions({
    queryKey: ["thread", thread, "pull-request", repo, number],
    queryFn: () =>
      call(api.GET("/v1/threads/{id}/pull-requests/{owner}/{name}/{number}", { params: { path: pullPath(thread, repo, number) } })),
    refetchInterval: 60_000,
    staleTime: 10_000,
  });

export const pullRequestFilesQuery = (thread: string, repo: string, number: number) =>
  queryOptions({
    queryKey: ["thread", thread, "pull-request", repo, number, "files"],
    queryFn: () =>
      call(
        api.GET("/v1/threads/{id}/pull-requests/{owner}/{name}/{number}/files", { params: { path: pullPath(thread, repo, number) } }),
      ),
    staleTime: 30_000,
  });

/** Everything the panel shows of a thread's pull requests, read again after a change. */
function useRefresh(thread: string) {
  const qc = useQueryClient();
  return () => qc.invalidateQueries({ queryKey: ["thread", thread] });
}

export function useLinkPullRequest(thread: string) {
  const refresh = useRefresh(thread);
  return useMutation({
    mutationFn: (url: string) => call(api.POST("/v1/threads/{id}/pull-requests", { params: { path: { id: thread } }, body: { url } })),
    onSuccess: refresh,
  });
}

export function useUnlinkPullRequest(thread: string) {
  const refresh = useRefresh(thread);
  return useMutation({
    mutationFn: ({ repo, number }: { repo: string; number: number }) =>
      call(api.DELETE("/v1/threads/{id}/pull-requests/{owner}/{name}/{number}", { params: { path: pullPath(thread, repo, number) } })),
    onSuccess: refresh,
  });
}

export function usePullRequestAction(thread: string) {
  const refresh = useRefresh(thread);
  return useMutation({
    mutationFn: (a: { repo: string; number: number; action: PullRequestAction; merge_method?: MergeMethod; head_sha?: string }) =>
      call(
        api.POST("/v1/threads/{id}/pull-requests/{owner}/{name}/{number}/actions", {
          params: { path: pullPath(thread, a.repo, a.number) },
          body: { action: a.action, ...(a.merge_method && { merge_method: a.merge_method }), ...(a.head_sha && { head_sha: a.head_sha }) },
        }),
      ),
    onSettled: refresh,
  });
}

export function useSubmitReview(thread: string, repo: string, number: number) {
  const refresh = useRefresh(thread);
  return useMutation({
    mutationFn: (r: { verdict: ReviewVerdict; body: string }) =>
      call(
        api.POST("/v1/threads/{id}/pull-requests/{owner}/{name}/{number}/reviews", {
          params: { path: pullPath(thread, repo, number) },
          body: r,
        }),
      ),
    onSuccess: refresh,
  });
}

export function useSetFileViewed(thread: string, repo: string, number: number) {
  const qc = useQueryClient();
  const key = pullRequestFilesQuery(thread, repo, number).queryKey;
  return useMutation({
    mutationFn: (v: { path: string; viewed: boolean }) =>
      call(
        api.PUT("/v1/threads/{id}/pull-requests/{owner}/{name}/{number}/viewed", {
          params: { path: pullPath(thread, repo, number) },
          body: v,
        }),
      ),
    // Ticked at once; put back if GitHub refuses.
    onMutate: async (v) => {
      await qc.cancelQueries({ queryKey: key });
      const before = qc.getQueryData(key);
      qc.setQueryData(key, (d) =>
        d && { ...d, files: d.files.map((f) => (f.path === v.path ? { ...f, viewed: v.viewed ? ("viewed" as const) : ("unviewed" as const) } : f)) },
      );
      return { before };
    },
    onError: (_e, _v, ctx) => qc.setQueryData(key, ctx?.before),
  });
}

/** Ask the thread's agent for a review guide: a message it answers with `pull_request_guide`. */
export function useAskForGuide(thread: string) {
  return useMutation({
    mutationFn: (pr: { repo: string; number: number; url: string }) =>
      call(
        api.POST("/v1/threads/{id}/messages", {
          params: { path: { id: thread } },
          body: {
            message:
              `Write a review guide for ${pr.repo}#${pr.number} (${pr.url}): read the change, then call pull_request_guide ` +
              "with a short summary and stops through it in reading order.",
            request_id: crypto.randomUUID(),
          },
        }),
      ),
  });
}

/** Webhook revisions invalidate every cached view, including file patches. */
export function usePullRequestEvents(thread: string) {
  const qc = useQueryClient();
  useEffect(() => {
    if (typeof EventSource === "undefined") return;
    const events = new EventSource(bindSensitiveAccountUrl(`/v1/threads/${thread}/pull-requests/events`));
    events.addEventListener("pull-requests", () => { void qc.invalidateQueries({queryKey:["thread",thread]}); });
    return () => events.close();
  },[thread,qc]);
}

export function useCreateReviewComment(thread: string, repo: string, number: number) {
  const refresh = useRefresh(thread);
  return useMutation({
    mutationFn: (body: import("./cluster").components["schemas"]["CreateReviewComment"]) => call(api.POST("/v1/threads/{id}/pull-requests/{owner}/{name}/{number}/comments", {
      params:{path:pullPath(thread,repo,number)}, body,
    })),
    onSuccess:refresh,
  });
}

export function useSetPullRequestStack(thread: string) {
  const refresh = useRefresh(thread);
  return useMutation({
    mutationFn: (v: {repo:string; numbers:number[]}) => call(api.PUT("/v1/threads/{id}/pull-requests/{owner}/{name}/stack", {
      params:{path:{id:thread,...splitRepo(v.repo)}},body:{numbers:v.numbers},
    })),
    onSuccess:refresh,
  });
}
