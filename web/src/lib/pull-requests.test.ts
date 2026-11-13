import { expect, test } from "vitest";
import type { PullRequestFile, TimelineItem } from "@/api/types";
import { checksSummary, commentContext, mergeBlocked, primaryAction, pullRequestPatch, quickActions } from "./pull-requests";

test("quick actions and the main action follow the state", () => {
  expect(quickActions("open", false)).toEqual(["close", "merge"]);
  expect(quickActions("open", true)).toEqual(["close", "ready"]);
  expect(quickActions("closed", false)).toEqual(["reopen"]);
  expect(quickActions("merged", false)).toEqual([]);
  expect(primaryAction({ state: "open", draft: true })).toBe("ready");
  expect(primaryAction({ state: "open", draft: false })).toBe("merge");
  expect(primaryAction({ state: "closed", draft: false })).toBe("reopen");
  expect(primaryAction({ state: "merged", draft: false })).toBeNull();
  expect(mergeBlocked({ mergeable: false })).toMatch(/conflicts/);
  expect(mergeBlocked({ mergeable: true, mergeable_state: "clean" })).toBeNull();
});

test("GitHub's per-file hunks become one git diff", () => {
  const files: PullRequestFile[] = [
    { path: "a.rs", status: "modified", additions: 1, deletions: 1, patch: "@@ -1 +1 @@\n-a\n+b" },
    { path: "new.md", status: "added", additions: 1, deletions: 0, patch: "@@ -0,0 +1 @@\n+hi" },
    { path: "b.rs", previous_path: "old.rs", status: "renamed", additions: 0, deletions: 0 },
    { path: "img.png", status: "modified", additions: 0, deletions: 0 },
  ];
  expect(pullRequestPatch(files)).toBe(
    "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-a\n+b\n" +
      "diff --git a/new.md b/new.md\nnew file mode 100644\n--- /dev/null\n+++ b/new.md\n@@ -0,0 +1 @@\n+hi\n",
  );
});

test("a comment goes into the chat quoted, with where it is", () => {
  const pr = { repo: "acme/api", number: 12, url: "https://github.com/acme/api/pull/12" };
  const item: TimelineItem = {
    kind: "review_comment",
    id: "601",
    author: { login: "carol-gh" },
    at: "2026-01-02T05:00:00Z",
    body: "Why call b here?",
    path: "src/lib.rs",
    line: 3,
    diff_hunk: "@@ -1 +1,2 @@\n+    b();",
    url: "https://github.com/acme/api/pull/12#discussion_r601",
  };
  expect(commentContext(pr, item)).toBe(
    "> @carol-gh on src/lib.rs line 3 in [acme/api#12](https://github.com/acme/api/pull/12#discussion_r601):\n" +
      ">\n> ```diff\n> @@ -1 +1,2 @@\n> +    b();\n> ```\n>\n> Why call b here?\n",
  );
  const review: TimelineItem = { kind: "review", id: "5", author: { login: "dave" }, at: "2026-01-02T05:00:00Z", body: "", state: "approved" };
  expect(commentContext(pr, review)).toBe("> @dave approved in [acme/api#12](https://github.com/acme/api/pull/12):\n");
});

test("checks add up in words", () => {
  const c = (state: "success" | "failure" | "pending") => ({ name: state, state });
  expect(checksSummary([])).toBe("No checks");
  expect(checksSummary([c("success"), c("pending"), c("failure"), c("success")])).toBe("1 failing, 1 pending, 2 passing");
});

test("stack rows follow dependencies within their repository", async () => {
  const {orderPullRequests} = await import("./pull-requests");
  const rows = [
    {repo:"acme/api",number:14,depends_on:13},
    {repo:"other/api",number:13},
    {repo:"acme/api",number:13,depends_on:12},
    {repo:"acme/api",number:12},
  ] as import("@/api/types").ThreadPullRequest[];
  expect(orderPullRequests(rows).map((p) => `${p.repo}#${p.number}`)).toEqual(["acme/api#12","acme/api#13","acme/api#14","other/api#13"]);
});
