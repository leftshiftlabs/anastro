// Pull requests from a thread (§19.1): the agent opens one from a branch it
// pushed, links one it opened some other way, and writes a review guide for
// the Pull request tab. Each goes through apid with the thread's token, so it
// lands on the thread's Linked pull requests tab.
import type { Context } from "@earendil-works/chord";
import {
  defineExtension,
  defineTool,
  type Extension,
  type JsonObject,
  type ToolExecutionApi,
  type ToolExecutionResult,
} from "@earendil-works/pi-durable";
import { arr, bool, int, obj, opt, str } from "@earendil-works/pi-schema";
import type { Cluster } from "./anastrod/client";
import { gate, text, type ThreadInfo, ToolError, type ToolDeps, unwrap } from "./tools";

/** `owner/name` and the number, from `owner/name#12` or a pull request's URL. */
export function pullRef(ref: string): { owner: string; name: string; number: number } | undefined {
  const m = /^(?:https?:\/\/)?(?:www\.)?(?:[^/]+\/)?([\w.-]+)\/([\w.-]+)(?:#|\/pull\/)(\d+)/.exec(ref.trim());
  return m ? { owner: m[1]!, name: m[2]!, number: Number(m[3]) } : undefined;
}

export function pullRequestTools(deps: ToolDeps): Extension {
  const run = <A extends JsonObject>(
    body: (a: A, info: ThreadInfo, cluster: Cluster, api: ToolExecutionApi, context: Context) => Promise<ToolExecutionResult>,
  ) => {
    return async (args: A, api: ToolExecutionApi, context: Context): Promise<ToolExecutionResult> => {
      const info = deps.thread(api.conversationId);
      if (info === undefined) return text("this conversation isn't a thread", true);
      try {
        return await body(args, info, deps.cluster(info.thread), api, context);
      } catch (error) {
        if (error instanceof ToolError) return text(error.message, true);
        throw error;
      }
    };
  };

  const tools = [
    defineTool({
      name: "pull_request_open",
      description:
        "Open a GitHub pull request from a branch you've pushed (with git push from a machine), in one of the " +
        "project's repositories. It's opened as the thread's user when they've linked GitHub, else as the app, and " +
        "shows on the thread's Linked pull requests tab.",
      parameters: obj({
        repo: opt(str({ description: "owner/name; may be left out when the project has one repository" })),
        head: str({ description: "the pushed branch" }),
        base: opt(str({ description: "default: the repository's default branch" })),
        title: str(),
        body: opt(str({ description: "Markdown" })),
        draft: opt(bool()),
      }),
      execute: run(async (a, info, cluster, api, context) => {
        const denied = await gate(deps, info, api, context, {
          tool: "pull_request_open",
          summary: `open a pull request from ${a.head}${a.repo ? ` on ${a.repo}` : ""}: ${a.title}`,
          args: a,
          subject: a.repo ?? "",
        });
        if (denied) return denied;
        const pr = await unwrap(
          await cluster.POST("/v1/threads/{id}/pull-requests/open", {
            params: { path: { id: info.thread } },
            body: {
              head: a.head,
              title: a.title,
              body: a.body ?? "",
              draft: a.draft ?? false,
              ...(a.repo ? { repo: a.repo } : {}),
              ...(a.base ? { base: a.base } : {}),
            },
            signal: context.abortSignal,
          }),
        );
        return text(`opened ${pr.repo}#${pr.number}: ${pr.url}`);
      }),
    }),
    defineTool({
      name: "pull_request_link",
      description:
        "Link a pull request to this thread (its URL, or owner/name#12), so it shows on the thread's Linked pull " +
        "requests tab: one you opened without pull_request_open, or one the work is about.",
      parameters: obj({ pull_request: str({ description: "URL or owner/name#12" }) }),
      replay: "safe",
      execute: run(async (a, info, cluster, _api, context) => {
        const pr = await unwrap(
          await cluster.POST("/v1/threads/{id}/pull-requests", {
            params: { path: { id: info.thread } },
            body: { url: a.pull_request },
            signal: context.abortSignal,
          }),
        );
        return text(`linked ${pr.repo}#${pr.number}${pr.summary ? `: ${pr.summary.title}` : ""}`);
      }),
    }),
    defineTool({
      name: "pull_request_guide",
      description:
        "Write a review guide for a pull request, shown on its Guide tab: a short summary (what it does, and the " +
        "calls only a maintainer can make), then stops through the change in reading order, each a file and lines " +
        "with a note on what to look at there. Read the change first. Replaces any guide you wrote for it.",
      parameters: obj({
        pull_request: str({ description: "URL or owner/name#12" }),
        summary: str({ description: "Markdown" }),
        stops: arr(
          obj({
            title: str({ minLength: 1 }),
            path: opt(str()),
            start_line: opt(int()),
            end_line: opt(int()),
            note: str({ description: "Markdown" }),
          }),
          { minItems: 1, maxItems: 50 },
        ),
      }),
      replay: "safe",
      execute: run(async (a, info, cluster, _api, context) => {
        const ref = pullRef(a.pull_request);
        if (!ref) return text("name the pull request by its URL or as owner/name#12", true);
        await unwrap(
          await cluster.PUT("/v1/threads/{id}/pull-requests/{owner}/{name}/{number}/guide", {
            params: { path: { id: info.thread, ...ref } },
            body: { summary: a.summary, stops: a.stops },
            signal: context.abortSignal,
          }),
        );
        return text(`wrote a guide of ${a.stops.length} stop${a.stops.length === 1 ? "" : "s"} for ${ref.owner}/${ref.name}#${ref.number}`);
      }),
    }),
  ];
  return defineExtension({ name: "anastro-pull-requests", tools: tools as never });
}
