import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import type { PullRequestDetail, PullRequestFiles, ThreadPullRequest } from "@/api/types";
import { useUi } from "@/lib/store";
import { fakeApi, machine, problem } from "@/test/fake-api";
import { Inspector } from "../inspector";
import { TooltipProvider } from "../ui/tooltip";
import { ToastProvider } from "../ui/toast";

vi.mock("@pierre/diffs/react", () => import("@/test/pierre").then((m) => m.diffsReact));
vi.mock("@pierre/diffs/worker/worker.js?worker&url", () => ({ default: "/diff-worker.js" }));
vi.mock("@pierre/trees/react", () => import("@/test/pierre").then((m) => m.treesReact));

const PRS = "/v1/threads/t1/pull-requests";
const PR = `${PRS}/acme/api/12`;

const row: ThreadPullRequest = {
  repo: "acme/api",
  number: 12,
  url: "https://github.com/acme/api/pull/12",
  source: "created",
  linked_at: "2026-01-02T03:04:05Z",
  summary: {
    title: "Fix the thing",
    state: "open",
    draft: false,
    author: { login: "dave-gh", bot: false },
    head_branch: "anastro/fix",
    base_branch: "main",
    additions: 3,
    deletions: 1,
    changed_files: 1,
    checks: "pending",
    updated_at: "2026-01-02T04:04:05Z",
  },
};

const detail = (over: Partial<PullRequestDetail> = {}): PullRequestDetail => ({
  repo: "acme/api",
  number: 12,
  url: "https://github.com/acme/api/pull/12",
  title: "Fix the thing",
  body: "Fixes **the thing**.",
  state: "open",
  draft: false,
  author: { login: "dave-gh", bot: false },
  head_branch: "anastro/fix",
  head_sha: "abc123",
  base_branch: "main",
  additions: 3,
  deletions: 1,
  changed_files: 1,
  commits: 1,
  comments: 2,
  mergeable: true,
  mergeable_state: "clean",
  created_at: "2026-01-02T03:04:05Z",
  updated_at: "2026-01-02T04:04:05Z",
  merge_methods: ["squash", "rebase"],
  checks_state: "pending",
  checks: [
    { name: "test", state: "success" },
    { name: "lint", state: "pending", description: "Running" },
  ],
  timeline: [
    { kind: "commit", id: "abc1234567", author: { login: "dave-gh", bot: false }, at: "2026-01-02T03:00:00Z", body: "Fix the thing\n\nLonger." },
    {
      kind: "review_comment",
      id: "601",
      author: { login: "carol-gh", bot: false },
      at: "2026-01-02T05:00:00Z",
      body: "Why call b here?",
      path: "src/lib.rs",
      line: 3,
      url: "https://github.com/acme/api/pull/12#discussion_r601",
    },
  ],
  source: "created",
  acting_as: { kind: "app", login: "anastro-test[bot]", can_act: true },
  ...over,
});

const files: PullRequestFiles = {
  files: [{ path: "src/lib.rs", status: "modified", additions: 3, deletions: 1, patch: "@@ -1,2 +1,3 @@\n-fn a() {}\n+fn a() {\n+    b();\n fn b() {}", viewed: "unviewed" }],
  viewed_available: true,
};

function renderPanel() {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={qc}>
      <ToastProvider>
        <TooltipProvider>
          <Inspector />
        </TooltipProvider>
      </ToastProvider>
    </QueryClientProvider>,
  );
}

beforeEach(() => {
  useUi.setState({ thread: "t1", panel: { open: true, width: 540 }, tabs: [], closed: [], inspector: { tab: null }, drafts: {} });
});

test("the + menu opens the linked pull requests, which show their state and open one", async () => {
  fakeApi({ "GET /v1/machines": [machine()], [`GET ${PRS}`]: { pull_requests: [row], synced_at: "2026-01-02T05:00:00Z" }, [`GET ${PR}`]: detail() });
  renderPanel();
  fireEvent.keyDown(window, { key: "l", code: "KeyL" });
  expect(useUi.getState().inspector.tab).toBe("prs");
  const list = await screen.findByLabelText("Linked pull requests");
  expect(within(list).getByText("Fix the thing")).toBeInTheDocument();
  expect(within(list).getByLabelText("Checks running")).toBeInTheDocument();
  expect(within(list).getByText("main ← anastro/fix")).toBeInTheDocument();
  expect(screen.getByText(/1 open · 1 linked/)).toBeInTheDocument();
  fireEvent.click(within(list).getByText("Fix the thing"));
  expect(useUi.getState().inspector.tab).toBe("pr:acme/api#12");
  expect(await screen.findByRole("heading", { name: "Fix the thing" })).toBeInTheDocument();
});

test("holding Shift shows each row's quick actions, which act at once", async () => {
  const api = fakeApi({
    [`GET ${PRS}`]: { pull_requests: [row], synced_at: "2026-01-02T05:00:00Z" },
    [`POST ${PR}/actions`]: { acting_as: { kind: "app", login: "anastro-test[bot]", can_act: true } },
  });
  useUi.getState().inspectPullRequests();
  renderPanel();
  await screen.findByText("Fix the thing");
  expect(screen.queryByRole("button", { name: "Merge #12" })).not.toBeInTheDocument();
  fireEvent.keyDown(window, { key: "Shift", shiftKey: true });
  fireEvent.click(await screen.findByRole("button", { name: "Merge #12" }));
  await waitFor(() => expect(api.find("POST", `${PR}/actions`)).toHaveLength(1));
  expect(api.find("POST", `${PR}/actions`)[0].body).toEqual({ action: "merge" });
  fireEvent.keyUp(window, { key: "Shift", shiftKey: false });
  await waitFor(() => expect(screen.queryByRole("button", { name: "Merge #12" })).not.toBeInTheDocument());
});

test("with none linked, you link one by URL", async () => {
  let linked = false;
  const api = fakeApi({
    [`GET ${PRS}`]: () => ({ pull_requests: linked ? [row] : [], synced_at: "2026-01-02T05:00:00Z" }),
    [`POST ${PRS}`]: () => ((linked = true), row),
  });
  useUi.getState().inspectPullRequests();
  renderPanel();
  expect(await screen.findByText("No linked pull requests")).toBeInTheDocument();
  fireEvent.change(screen.getByLabelText("Pull request URL or number"), { target: { value: "https://github.com/acme/api/pull/12" } });
  fireEvent.click(screen.getByRole("button", { name: "Link" }));
  expect(await screen.findByText("Fix the thing")).toBeInTheDocument();
  expect(api.find("POST", PRS)[0].body).toEqual({ url: "https://github.com/acme/api/pull/12" });
});

test("without GitHub on the cluster, the tabs say how to turn it on", async () => {
  fakeApi({ [`GET ${PRS}`]: () => problem(503, "GitHub isn't enabled on this cluster ([integrations.github] enabled)") });
  useUi.getState().inspectPullRequests();
  renderPanel();
  expect(await screen.findByText("GitHub isn't enabled on this cluster")).toBeInTheDocument();
  expect(screen.getByText(/anastroctl apps github setup create/)).toBeInTheDocument();
});

test("a pull request's summary, merge, review, timeline and its number on mod+Shift+K", async () => {
  const writeText = vi.fn(async () => {});
  vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
  const acted = { acting_as: { kind: "app", login: "anastro-test[bot]", can_act: true } };
  const api = fakeApi({ [`GET ${PR}`]: detail(), [`POST ${PR}/actions`]: acted, [`POST ${PR}/reviews`]: acted });
  useUi.getState().inspectPullRequest("acme/api", 12);
  renderPanel();
  expect(await screen.findByRole("heading", { name: "Fix the thing" })).toBeInTheDocument();
  expect(screen.getByText(/You act on GitHub as anastro-test\[bot\], the app/)).toBeInTheDocument();
  expect(screen.getByText("Checks · 1 pending, 1 passing")).toBeInTheDocument();
  expect(screen.getByRole("tab", { name: "#12" })).toBeInTheDocument();

  fireEvent.click(screen.getByRole("button", { name: "Merge #12" }));
  await waitFor(() => expect(api.find("POST", `${PR}/actions`)).toHaveLength(1));
  expect(api.find("POST", `${PR}/actions`)[0].body).toEqual({ action: "merge", merge_method: "squash", head_sha: "abc123" });

  const submit = screen.getByRole("button", { name: "Submit review" });
  expect(submit).toBeDisabled();
  fireEvent.click(screen.getByRole("button", { name: "Request changes" }));
  fireEvent.change(screen.getByLabelText("Review summary"), { target: { value: "Please split it." } });
  fireEvent.click(submit);
  await waitFor(() => expect(api.find("POST", `${PR}/reviews`)).toHaveLength(1));
  expect(api.find("POST", `${PR}/reviews`)[0].body).toEqual({ verdict: "request_changes", body: "Please split it." });

  fireEvent.click(screen.getByRole("tab", { name: "Timeline" }));
  const timeline = await screen.findByRole("list", { name: "Timeline" });
  expect(within(timeline).getByText("commented on src/lib.rs:3")).toBeInTheDocument();
  fireEvent.click(within(timeline).getByRole("button", { name: "Add to chat" }));
  expect(useUi.getState().drafts.t1).toContain("> @carol-gh on src/lib.rs line 3 in [acme/api#12]");
  expect(useUi.getState().drafts.t1).toContain("> Why call b here?");

  fireEvent.keyDown(window, { key: "K", code: "KeyK", metaKey: true, ctrlKey: true, shiftKey: true });
  expect(writeText).toHaveBeenCalledWith("#12");
});

test("viewers see why they can't act, and a merged one offers nothing", async () => {
  fakeApi({
    [`GET ${PR}`]: detail({
      state: "merged",
      acting_as: { kind: "app", login: "anastro-test[bot]", can_act: false, reason: "viewers of the project can't act on its pull requests" },
    }),
  });
  useUi.getState().inspectPullRequest("acme/api", 12);
  renderPanel();
  expect(await screen.findByText("viewers of the project can't act on its pull requests")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: /Merge #12|Reopen #12/ })).not.toBeInTheDocument();
  expect(screen.queryByLabelText("Review summary")).not.toBeInTheDocument();
});

test("the Guide tab shows the agent's stops, or asks it for them", async () => {
  const api = fakeApi({ [`GET ${PR}`]: detail(), "POST /v1/threads/t1/messages": { id: "q" } });
  useUi.getState().inspectPullRequest("acme/api", 12);
  const view = renderPanel();
  fireEvent.click(await screen.findByRole("tab", { name: "Guide" }));
  fireEvent.click(screen.getByRole("button", { name: "Write guide" }));
  await waitFor(() => expect(api.find("POST", "/v1/threads/t1/messages")).toHaveLength(1));
  expect((api.find("POST", "/v1/threads/t1/messages")[0].body as { message: string }).message).toContain("pull_request_guide");
  view.unmount();

  fakeApi({
    [`GET ${PR}`]: detail({
      guide: { summary: "Read the core first.", head_sha: "old", stops: [{ title: "The fix", path: "src/lib.rs", start_line: 1, end_line: 3, note: "Calls b." }] },
    }),
  });
  renderPanel();
  fireEvent.click(await screen.findByRole("tab", { name: "Guide" }));
  expect(screen.getByText("The fix")).toBeInTheDocument();
  expect(screen.getByText("src/lib.rs:1-3")).toBeInTheDocument();
  expect(screen.getByText("Written before the latest push.")).toBeInTheDocument();
});

test("the Code tab shows its files in the diff view, and ticks them viewed", async () => {
  const api = fakeApi({ [`GET ${PR}`]: detail(), [`GET ${PR}/files`]: files, [`PUT ${PR}/viewed`]: undefined });
  useUi.getState().inspectPullRequest("acme/api", 12);
  renderPanel();
  fireEvent.click(await screen.findByRole("tab", { name: "Code" }));
  await waitFor(() => expect(screen.getAllByTestId("diff-file")).toHaveLength(1));
  expect(screen.getByText("1 file · 0 viewed")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("checkbox", { name: "Viewed src/lib.rs" }));
  await waitFor(() => expect(api.find("PUT", `${PR}/viewed`)).toHaveLength(1));
  expect(api.find("PUT", `${PR}/viewed`)[0].body).toEqual({ path: "src/lib.rs", viewed: true });
  expect(screen.getByRole("checkbox", { name: "Viewed src/lib.rs" })).toBeChecked();
  expect(screen.queryAllByTestId("diff-body")).toHaveLength(0);
});

test("replies to GitHub review comments preserve the selected identity", async () => {
  const api = fakeApi({"GET /v1/machines":[machine()],[`GET ${PR}`]:detail({acting_as:{kind:"user",login:"alice-gh",can_act:true}}),[`POST ${PR}/comments`]:{acting_as:{kind:"user",login:"alice-gh",can_act:true}}});
  useUi.getState().inspectPullRequest("acme/api",12);
  renderPanel();
  fireEvent.click(await screen.findByRole("tab",{name:"Timeline"}));
  fireEvent.click(await screen.findByRole("button",{name:"Reply on GitHub"}));
  fireEvent.change(screen.getByLabelText("GitHub reply"),{target:{value:"Thanks, fixed."}});
  fireEvent.click(screen.getByRole("button",{name:"Post reply as alice-gh"}));
  await waitFor(() => expect(api.find("POST",`${PR}/comments`).map((call) => call.body)).toEqual([{body:"Thanks, fixed.",in_reply_to:601}]));
});
