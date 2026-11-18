import { focusManager, QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import type { FsDiff, FsEntry, MachineSnapshot } from "@/api/types";
import { MENTION_TYPE } from "@/lib/chat-context";
import { useFileDrafts } from "@/lib/file-drafts";
import { stamp } from "@/lib/format";
import { useUi } from "@/lib/store";
import { type Call, fakeApi, machine, problem } from "@/test/fake-api";
import { codeView, gutterUtility, scrolls } from "@/test/pierre";
import { Inspector, useInspectorShortcuts } from "./inspector";
import { TooltipProvider } from "./ui/tooltip";

vi.mock("@pierre/diffs/react", () => import("@/test/pierre").then((m) => m.diffsReact));
vi.mock("@pierre/diffs/worker/worker.js?worker&url", () => ({ default: "/diff-worker.js" }));
vi.mock("@pierre/diffs/edit", () => import("@/test/pierre").then((m) => m.diffsEdit));
vi.mock("@pierre/trees/react", () => import("@/test/pierre").then((m) => m.treesReact));

function Harness() {
  useInspectorShortcuts();
  const open = useUi((s) => s.panel.open);
  return open ? <Inspector /> : <input aria-label="composer" />;
}

function renderInspector() {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={qc}>
      <TooltipProvider>
        <Harness />
        <input aria-label="elsewhere" />
      </TooltipProvider>
    </QueryClientProvider>,
  );
}

const entry = (id: number, kind: string, model: unknown[]) => ({ conversation_id: 1, entry: { id, kind, model } });
const call = (id: number, callId: string, command: string) =>
  entry(id, "pi.assistant", [{ role: "assistant", content: [{ type: "toolCall", id: callId, name: "bash", arguments: { machine: "auth-repro", command } }] }]);
const result = (id: number, callId: string, before: string, after: string) =>
  entry(id, "pi.tool-result", [{ role: "toolResult", toolCallId: callId, toolName: "bash", content: [], details: { exit_code: 0, fs_before: before, fs_after: after } }]);
const log = {
  entries: [
    result(6, "c2", "s1", "s2"),
    call(5, "c2", "sed -i s/a/b/ auth.ts"),
    entry(4, "pi.user", [{ role: "user", content: "fix it" }]),
    result(3, "c1", "s0", "s1"),
    call(2, "c1", "pnpm test"),
    entry(1, "pi.user", [{ role: "user", content: "reproduce" }]),
  ],
  next_before: null,
  next_after: null,
};
const history: MachineSnapshot[] = [
  { fs_id: "s2", parent: "s1", head: true, state: "portable", committed_at: new Date().toISOString() },
  { fs_id: "s1", parent: "s0", head: false, state: "portable" },
  { fs_id: "s0", parent: null, head: false, state: "portable" },
];
const fsDiff = (from: string, to: string): FsDiff => ({
  from,
  to,
  changes: [
    { path: "auth.ts", change: "modified", kind: "file", content: true, mode_before: 0o644, mode_after: 0o644 },
    { path: "notes/new.md", change: "added", kind: "file", content: true, mode_after: 0o644 },
  ],
  diff: "--- a/auth.ts\n+++ b/auth.ts\n@@ -1 +1 @@\n-a\n+b\n--- /dev/null\n+++ b/notes/new.md\n@@ -0,0 +1 @@\n+hello\n",
});
const m = machine({ head: "s2", workspace: "w1" });

beforeEach(() => {
  useUi.setState({
    panel: { open: true, width: 540 },
    diff: undefined,
    diffPrefs: { layout: "stacked", wrap: false, tree: false },
    filePrefs: { wrap: false, explorer: true },
  });
});

test("with no tab open, no tabs and a focused empty state that opens them on the thread's machines", async () => {
  fakeApi({ "GET /v1/machines": [machine({ state: "running", workspace: "w1" })] });
  useUi.setState({ thread: "t1" });
  renderInspector();
  expect(screen.queryAllByRole("tab")).toEqual([]);
  const launcher = screen.getByLabelText("Open a surface");
  expect(launcher).toHaveFocus();
  fireEvent.click(await within(launcher).findByRole("button", { name: /Files/ }));
  expect(useUi.getState()).toMatchObject({ inspector: { tab: "files", machine: "m1" }, tabs: [{ id: "files", kind: "files" }] });
  expect(screen.getByRole("tab", { name: "Files" })).toHaveAttribute("aria-selected", "true");

  act(() => useUi.setState({ tabs: [], inspector: { tab: null } }));
  fireEvent.keyDown(window, { key: "t", code: "KeyT" });
  expect(useUi.getState().inspector).toEqual({ tab: "term", machine: "m1" });
});

test("you open tabs from + (by click, letter or mod+Alt+T), close, reopen and reorder them", async () => {
  fakeApi({ "GET /v1/machines": [machine({ state: "running", workspace: "w1" })] });
  useUi.setState({ thread: "t1", inspector: { tab: null, machine: "m1" } });
  renderInspector();
  const tabs = () => screen.queryAllByRole("tab").map((t) => t.textContent);
  await within(screen.getByLabelText("Open a surface")).findByRole("button", { name: /Files/ });

  fireEvent.click(screen.getByRole("button", { name: "Add panel surface" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: /Files/ }));
  await waitFor(() => expect(screen.queryByRole("menu")).not.toBeInTheDocument());
  expect(tabs()).toEqual(["Files"]);
  for (const key of ["d", "m"]) {
    fireEvent.keyDown(document.body, { key: "†", code: "KeyT", metaKey: true, altKey: true });
    fireEvent.keyDown(await screen.findByRole("menu"), { key });
    await waitFor(() => expect(screen.queryByRole("menu")).not.toBeInTheDocument());
  }
  expect(tabs()).toEqual(["Files", "Diff", "Machine"]);
  expect(screen.getByRole("tab", { name: "Machine" })).toHaveAttribute("aria-selected", "true");

  // Dragged past the middle of the first tab, the last one goes first.
  const tab = (name: string) => screen.getByRole("tab", { name }).closest<HTMLElement>("[data-tab-id]")!;
  fireEvent.dragStart(tab("Machine"));
  fireEvent.dragOver(tab("Files"));
  fireEvent.dragEnd(tab("Machine"));
  expect(tabs()).toEqual(["Machine", "Files", "Diff"]);

  // A middle click, the ×, mod+Alt+W: each closes one; mod+Alt+Shift+T brings them back, the latest first.
  fireEvent(tab("Files"), new MouseEvent("auxclick", { bubbles: true, button: 1 }));
  fireEvent.click(screen.getByRole("button", { name: "Close Diff" }));
  expect(tabs()).toEqual(["Machine"]);
  fireEvent.keyDown(window, { key: "ˇ", code: "KeyT", metaKey: true, altKey: true, shiftKey: true });
  expect(tabs()).toEqual(["Machine", "Diff"]);
  expect(useUi.getState().inspector.tab).toBe("diff");
  fireEvent.keyDown(window, { key: "∑", code: "KeyW", ctrlKey: true, altKey: true });
  expect(tabs()).toEqual(["Machine"]);
  fireEvent.keyDown(window, { key: "ˇ", code: "KeyT", metaKey: true, altKey: true, shiftKey: true });
  fireEvent.keyDown(window, { key: "ˇ", code: "KeyT", metaKey: true, altKey: true, shiftKey: true });
  expect(tabs()).toEqual(["Machine", "Diff", "Files"]);

  // Right-click: close others, to the right, all.
  fireEvent.contextMenu(tab("Diff"));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Close to the right" }));
  expect(tabs()).toEqual(["Machine", "Diff"]);
  fireEvent.contextMenu(tab("Diff"));
  expect(await screen.findByRole("menuitem", { name: "Close to the right" })).toHaveAttribute("aria-disabled", "true");
  fireEvent.click(screen.getByRole("menuitem", { name: "Close others" }));
  expect(tabs()).toEqual(["Diff"]);
  fireEvent.contextMenu(tab("Diff"));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Close all" }));
  expect(useUi.getState()).toMatchObject({ tabs: [], panel: { open: false } });
});

test("the empty state's letters wait while a menu is open, and greys out what no machine can show", async () => {
  fakeApi({ "GET /v1/machines": [machine({ state: "stopped", workspace: null })] });
  useUi.setState({ thread: "t1", inspector: { tab: "machine" } });
  renderInspector();
  const launcher = screen.getByLabelText("Open a surface");
  await within(launcher).findByRole("button", { name: /Machine/ });
  for (const label of ["Diff", "Files", "Terminal"]) {
    expect(within(launcher).queryByRole("button", { name: new RegExp(label) })).not.toBeInTheDocument();
    expect(within(launcher).getByText(label).closest("[aria-disabled]")).toHaveAttribute("aria-disabled", "true");
  }
  fireEvent.focus(within(launcher).getByText("Terminal").closest("[aria-disabled]")!);
  expect(await screen.findByText("Available when a machine is running.")).toBeInTheDocument();
  fireEvent.keyDown(window, { key: "t", code: "KeyT" });
  expect(useUi.getState().inspector).toEqual({ tab: "machine" });

  const menu = document.createElement("div");
  menu.dataset.slot = "menu-popup";
  document.body.append(menu);
  fireEvent.keyDown(window, { key: "m", code: "KeyM" });
  expect(useUi.getState().inspector).toEqual({ tab: "machine" });
  menu.remove();
  fireEvent.keyDown(window, { key: "m", code: "KeyM" });
  expect(useUi.getState().inspector).toEqual({ tab: "machine", machine: "m1" });
});

test("mod+D toggles the diff, mod+Alt+B hides and shows the panel; not while typing; mod+J isn't the panel's", () => {
  useUi.setState({ inspector: { tab: "machine" } });
  renderInspector();
  fireEvent.keyDown(screen.getByLabelText("elsewhere"), { key: "d", code: "KeyD", metaKey: true });
  expect(useUi.getState().inspector.tab).toBe("machine");
  fireEvent.keyDown(window, { key: "d", code: "KeyD", metaKey: true });
  expect(useUi.getState().inspector.tab).toBe("diff");
  fireEvent.keyDown(window, { key: "j", code: "KeyJ", metaKey: true });
  fireEvent.keyDown(window, { key: "j", code: "KeyJ", ctrlKey: true });
  expect(useUi.getState()).toMatchObject({ panel: { open: true }, inspector: { tab: "diff" } });

  // Again on the tab it shows: hidden, and back on that tab.
  fireEvent.keyDown(window, { key: "d", code: "KeyD", metaKey: true });
  expect(useUi.getState()).toMatchObject({ panel: { open: false }, inspector: { tab: "diff" } });
  fireEvent.keyDown(window, { key: "d", code: "KeyD", metaKey: true });
  expect(useUi.getState()).toMatchObject({ panel: { open: true }, inspector: { tab: "diff" } });

  fireEvent.keyDown(window, { key: "∫", code: "KeyB", metaKey: true, altKey: true });
  expect(useUi.getState().panel.open).toBe(false);
  fireEvent.keyDown(window, { key: "d", code: "KeyD", metaKey: true });
  expect(useUi.getState().panel.open).toBe(true);
  fireEvent.click(screen.getByRole("button", { name: "Toggle right panel" }));
  expect(useUi.getState().panel.open).toBe(false);
});

test("the diff of the latest turn, from the thread's calls on the machine", async () => {
  const api = fakeApi({
    "GET /v1/machines/:id": m,
    "GET /v1/threads/:id/entries": log,
    "GET /v1/machines/:id/history": history,
    "GET /v1/machines/:id/diff": (c: Call) => fsDiff(c.query.get("from")!, c.query.get("to") ?? "s2"),
  });
  useUi.setState({ tabs: [{ id: "diff", kind: "diff" }], inspector: { tab: "diff", machine: "m1" } });
  renderInspector();
  expect(await screen.findByRole("button", { name: "Diff scope: Latest turn" })).toBeInTheDocument();
  await waitFor(() => expect(screen.getAllByTestId("diff-file")).toHaveLength(2));
  expect(api.find("GET", "/v1/machines/m1/diff").map((c) => c.query.toString())).toEqual(["from=s1&to=s2"]);
  expect(screen.getByRole("group", { name: "2 additions, 1 deletions" })).toHaveTextContent("+2-1");
  expect(screen.getAllByTestId("diff-file").map((f) => f.querySelector("[data-title]")?.textContent)).toEqual(["auth.ts", "notes/new.md"]);
  expect(screen.getAllByTestId("diff-file")[1].querySelector("[data-change-type]")).toHaveTextContent("new");

  // Collapse one file, then all, then expand them again.
  fireEvent.click(screen.getByRole("button", { name: "Collapse auth.ts" }));
  expect(screen.getAllByTestId("diff-body")).toHaveLength(1);
  fireEvent.click(screen.getByRole("button", { name: "Collapse all files" }));
  expect(screen.queryAllByTestId("diff-body")).toHaveLength(0);
  fireEvent.click(screen.getByRole("button", { name: "Expand all files" }));
  expect(screen.getAllByTestId("diff-body")).toHaveLength(2);

  // Split, wrapped, with the file tree.
  fireEvent.click(screen.getByRole("button", { name: "Split diff view" }));
  fireEvent.click(screen.getByRole("button", { name: "Enable diff line wrapping" }));
  expect(screen.getByTestId("code-view")).toHaveAttribute("data-diff-style", "split");
  expect(screen.getByTestId("code-view")).toHaveAttribute("data-overflow", "wrap");
  fireEvent.click(screen.getByRole("button", { name: "Show file tree" }));
  const tree = screen.getByRole("tree", { name: "Latest turn files" });
  expect(within(tree).getAllByRole("treeitem").map((t) => t.textContent)).toEqual(["auth.ts", "notes/new.md"]);
  expect(useUi.getState().diffPrefs).toEqual({ layout: "split", wrap: true, tree: true });
});

test("tabs that overflow scroll sideways: by the wheel, by the arrows, and to the tab shown", async () => {
  fakeApi({});
  const kinds = ["diff", "files", "term", "machine"] as const;
  useUi.setState({ tabs: kinds.map((id) => ({ id, kind: id })), inspector: { tab: "diff", machine: "m1" } });
  const intoView = vi.fn();
  Element.prototype.scrollIntoView = intoView;
  try {
    renderInspector();
    const viewport = document.querySelector<HTMLElement>('[data-right-panel-tab-list] [data-slot="scroll-area-viewport"]')!;
    let left = 0;
    Object.defineProperties(viewport, {
      scrollWidth: { value: 600 },
      clientWidth: { value: 200 },
      scrollLeft: { get: () => left, set: (v: number) => (left = Math.max(0, Math.min(400, v))) },
    });
    viewport.scrollBy = vi.fn();
    expect(screen.queryByRole("group", { name: "Scroll panel tabs" })).not.toBeInTheDocument();
    fireEvent.scroll(viewport);
    expect(await screen.findByRole("button", { name: "Scroll tabs left" })).toBeDisabled();
    fireEvent.click(screen.getByRole("button", { name: "Scroll tabs right" }));
    expect(viewport.scrollBy).toHaveBeenCalledWith({ left: 150, behavior: "smooth" });

    fireEvent.wheel(viewport, { deltaY: 100 });
    expect(left).toBe(100);
    expect(screen.getByRole("button", { name: "Scroll tabs left" })).toBeEnabled();
    fireEvent.wheel(viewport, { deltaX: 0, deltaY: 1000 });
    expect(screen.getByRole("button", { name: "Scroll tabs right" })).toBeDisabled();

    expect(intoView.mock.contexts.at(-1)).toHaveAttribute("data-tab-id", "diff");
    act(() => useUi.getState().activateTab("machine"));
    expect(intoView.mock.contexts.at(-1)).toHaveAttribute("data-tab-id", "machine");
  } finally {
    delete (Element.prototype as Partial<Element>).scrollIntoView;
  }
});

test("the chat opens a call's diff; a file title opens it in Files", async () => {
  const api = fakeApi({
    "GET /v1/machines/:id": m,
    "GET /v1/threads/:id/entries": log,
    "GET /v1/machines/:id/history": history,
    "GET /v1/machines/:id/diff": (c: Call) => fsDiff(c.query.get("from")!, c.query.get("to") ?? "s2"),
    "GET /v1/machines/:id/files": (c: Call): FsEntry =>
      c.query.get("path")
        ? { fs_id: "s2", path: "auth.ts", kind: "file", size: 2, mode: 0o644, mtime: "2026-11-10T00:00:00Z", content: btoa("b\n") }
        : { fs_id: "s2", path: "", kind: "dir", size: 0, mode: 0o755, mtime: "2026-11-10T00:00:00Z", entries: [{ name: "auth.ts", kind: "file", size: 2 }] },
  });
  useUi.setState({ inspector: { tab: "machine" } });
  renderInspector();
  act(() => useUi.getState().inspectDiff("m1", { from: "s0", to: "s1" }));
  expect(await screen.findByRole("button", { name: "Diff scope: Turn 1" })).toBeInTheDocument();
  await waitFor(() => expect(api.find("GET", "/v1/machines/m1/diff").map((c) => c.query.get("from"))).toEqual(["s0"]));
  fireEvent.click(await screen.findByText("auth.ts", { selector: "[data-title]" }));
  expect(useUi.getState().inspector.tab).toBe("file:m1:auth.ts");
  expect(screen.getAllByRole("tab").map((t) => t.textContent)).toEqual(["Diff", "auth.ts"]);
  expect(await screen.findByTestId("source-preview")).toHaveTextContent("b");
  expect(screen.getByRole("navigation", { name: "File path" })).toHaveTextContent("auth-reproauth.ts");
});

test("lines picked in the diff's gutter take a comment, which goes into the thread's draft with the lines", async () => {
  fakeApi({
    "GET /v1/machines/:id": m,
    "GET /v1/threads/:id/entries": log,
    "GET /v1/machines/:id/history": history,
    "GET /v1/machines/:id/diff": (c: Call) => fsDiff(c.query.get("from")!, c.query.get("to") ?? "s2"),
  });
  useUi.setState({ thread: "t1", drafts: { t1: "Please:" }, tabs: [{ id: "diff", kind: "diff" }], inspector: { tab: "diff", machine: "m1" } });
  renderInspector();
  await waitFor(() => expect(screen.getAllByTestId("diff-file")).toHaveLength(2));
  expect(codeView.options).toMatchObject({ enableGutterUtility: true, enableLineSelection: true });
  const file = codeView.items[0].id;

  // Escape drops a comment unwritten.
  act(() => gutterUtility(file, { start: 1, side: "deletions", end: 1, endSide: "additions" }));
  fireEvent.keyDown(await screen.findByRole("textbox", { name: "Comment on lines 1" }), { key: "Escape" });
  expect(screen.queryByRole("textbox", { name: "Comment on lines 1" })).not.toBeInTheDocument();

  act(() => gutterUtility(file, { start: 1, side: "deletions", end: 1, endSide: "additions" }));
  const box = await screen.findByRole("textbox", { name: "Comment on lines 1" });
  expect(codeView.options).toMatchObject({ enableGutterUtility: false });
  expect(screen.getByRole("button", { name: "Comment" })).toBeDisabled();
  fireEvent.change(box, { target: { value: "Use c instead " } });
  fireEvent.keyDown(box, { key: "Enter", metaKey: true });
  const block = "auth.ts line 1:\n```diff\n@@ -1,1 +1,1 @@\n-a\n+b\n```\nUse c instead\n";
  expect(useUi.getState().drafts.t1).toBe(`Please:\n\n${block}`);
  expect(screen.getByTestId("annotation")).toHaveTextContent("Use c instead");
  expect(codeView.options).toMatchObject({ enableGutterUtility: true });

  // It shows while it's in the draft; deleting it takes it out.
  fireEvent.click(screen.getByRole("button", { name: "Delete comment" }));
  expect(useUi.getState().drafts.t1).toBe("Please:");
  expect(screen.queryByTestId("annotation")).not.toBeInTheDocument();

  act(() => useUi.setState({ thread: undefined }));
  expect(codeView.options).toMatchObject({ enableGutterUtility: false });
});

test("Files lists a directory as it's opened; each file opens in a tab of its own", async () => {
  const dir = (path: string, entries: FsEntry["entries"]): FsEntry => ({ fs_id: "s2", path, kind: "dir", size: 0, mode: 0o755, mtime: "2026-11-10T00:00:00Z", entries });
  const api = fakeApi({
    "GET /v1/machines/:id": m,
    "GET /v1/machines/:id/files": (c: Call): FsEntry => {
      const path = c.query.get("path") ?? "";
      if (path === "") return dir("", [{ name: "src", kind: "dir", size: 0 }, { name: "README.md", kind: "file", size: 6 }]);
      if (path === "src") return dir("src", [{ name: "main.rs", kind: "file", size: 12 }]);
      if (path === "src/main.rs")
        return { fs_id: "s2", path, kind: "file", size: 12, mode: 0o644, mtime: "2026-11-10T00:00:00Z", content: btoa("fn main() {}"), truncated: false };
      return { fs_id: "s2", path, kind: "file", size: 3, mode: 0o644, mtime: "2026-11-10T00:00:00Z", content: btoa("\0\x01\x02") };
    },
  });
  useUi.setState({ tabs: [{ id: "files", kind: "files" }], inspector: { tab: "files", machine: "m1" } });
  renderInspector();
  const tabs = () => screen.getAllByRole("tab").map((t) => t.textContent);
  const tree = await screen.findByRole("tree", { name: "auth-repro files" });
  await waitFor(() => expect(within(tree).getAllByRole("treeitem").map((t) => t.textContent)).toEqual(["README.md", "src/"]));
  fireEvent.click(within(tree).getByText("src/"));
  await waitFor(() => expect(within(tree).getByText("src/main.rs")).toBeInTheDocument());
  fireEvent.click(within(tree).getByText("src/main.rs"));
  expect(await screen.findByTestId("source-preview")).toHaveTextContent("fn main() {}");
  // The file takes the Files tab's place, named and drawn as the file tree draws it.
  expect(tabs()).toEqual(["main.rs"]);
  expect(await screen.findByRole("button", { name: "Close main.rs" })).toContainHTML('data-pierre-icon="file-tree-builtin-rust"');
  expect(api.find("GET", "/v1/machines/m1/files").every((c) => c.query.get("fs_id") === "s2")).toBe(true);

  fireEvent.click(within(await screen.findByRole("tree", { name: "auth-repro files" })).getByText("README.md"));
  expect(await screen.findByText("Binary file, 3 bytes.")).toBeInTheDocument();
  expect(tabs()).toEqual(["main.rs", "README.md"]);
  fireEvent.click(screen.getByRole("tab", { name: "main.rs" }));
  expect(await screen.findByTestId("source-preview")).toHaveTextContent("fn main() {}");

  // A file tab's menu copies its path; its breadcrumbs' root turns it back into Files.
  const writeText = vi.fn(async () => {});
  vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
  fireEvent.contextMenu(screen.getByRole("tab", { name: "main.rs" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Copy path" }));
  expect(writeText).toHaveBeenCalledWith("src/main.rs");
  fireEvent.click(screen.getByRole("button", { name: "auth-repro" }));
  expect(tabs()).toEqual(["Files", "README.md"]);
  expect(useUi.getState().inspector).toEqual({ tab: "files", machine: "m1" });
});

test("Files expands every folder, listing them as it goes, collapses them all, and refreshes to a new head", async () => {
  const dir = (fs: string, path: string, entries: FsEntry["entries"]): FsEntry => ({ fs_id: fs, path, kind: "dir", size: 0, mode: 0o755, mtime: "2026-11-10T00:00:00Z", entries });
  let head = "s2";
  const api = fakeApi({
    "GET /v1/machines/:id": () => ({ ...m, head }),
    "GET /v1/machines/:id/files": (c: Call): FsEntry => {
      const fs = c.query.get("fs_id")!;
      const path = c.query.get("path") ?? "";
      if (path === "") return dir(fs, "", [{ name: "src", kind: "dir", size: 0 }, ...(fs === "s3" ? [{ name: "new.md", kind: "file" as const, size: 1 }] : [])]);
      if (path === "src") return dir(fs, "src", [{ name: "lib", kind: "dir", size: 0 }]);
      return dir(fs, path, [{ name: "a.rs", kind: "file", size: 1 }]);
    },
  });
  useUi.setState({ tabs: [{ id: "files", kind: "files" }], inspector: { tab: "files", machine: "m1" } });
  renderInspector();
  const tree = await screen.findByRole("tree", { name: "auth-repro files" });
  const items = () => within(tree).getAllByRole("treeitem").map((t) => t.textContent);
  await waitFor(() => expect(items()).toEqual(["src/"]));
  fireEvent.click(screen.getByRole("button", { name: "Expand all folders" }));
  await waitFor(() => expect(items()).toEqual(["src/", "src/lib/", "src/lib/a.rs"]));
  expect(within(tree).getByText("src/lib/")).toHaveAttribute("aria-expanded", "true");
  fireEvent.click(screen.getByRole("button", { name: "Collapse all folders" }));
  expect(within(tree).getByText("src/")).toHaveAttribute("aria-expanded", "false");
  expect(within(tree).getByText("src/lib/")).toHaveAttribute("aria-expanded", "false");

  head = "s3";
  fireEvent.click(screen.getByRole("button", { name: "Refresh workspace files" }));
  await waitFor(() => expect(items()).toContain("new.md"));
  expect(api.find("GET", "/v1/machines/m1/files").some((c) => c.query.get("fs_id") === "s3")).toBe(true);
});

test("a file's crumbs: each folder's chevron lists it to browse and open from; the folder shows it in the explorer", async () => {
  const dir = (path: string, entries: FsEntry["entries"]): FsEntry => ({ fs_id: "s2", path, kind: "dir", size: 0, mode: 0o755, mtime: "2026-11-10T00:00:00Z", entries });
  const text = (path: string, body: string): FsEntry => ({ fs_id: "s2", path, kind: "file", size: body.length, mode: 0o644, mtime: "2026-11-10T00:00:00Z", content: btoa(body) });
  fakeApi({
    "GET /v1/machines/:id": m,
    "GET /v1/machines/:id/files": (c: Call): FsEntry => {
      const path = c.query.get("path") ?? "";
      if (path === "") return dir("", [{ name: "README.md", kind: "file", size: 6 }, { name: "src", kind: "dir", size: 0 }]);
      if (path === "src") return dir("src", [{ name: "main.rs", kind: "file", size: 12 }, { name: "lib", kind: "dir", size: 0 }]);
      if (path === "src/lib") return dir("src/lib", []);
      return text(path, `// ${path}`);
    },
  });
  useUi.setState({ tabs: [{ id: "files", kind: "files" }], inspector: { tab: "files", machine: "m1" } });
  renderInspector();
  act(() => useUi.getState().inspectFile("m1", "src/main.rs"));
  expect(await screen.findByTestId("source-preview")).toHaveTextContent("// src/main.rs");

  fireEvent.click(screen.getByRole("button", { name: "Browse src" }));
  const menu = await screen.findByRole("menu");
  await within(menu).findByRole("menuitemradio", { name: "main.rs" });
  expect([...menu.querySelectorAll('[role^="menuitem"]')].map((i) => i.textContent)).toEqual(["lib", "main.rs"]);
  expect(within(menu).getByRole("menuitemradio", { name: "main.rs" })).toHaveAttribute("aria-current", "page");
  fireEvent.click(within(menu).getByRole("menuitem", { name: "lib" }));
  expect(await within(menu).findByText("This folder is empty.")).toBeInTheDocument();
  fireEvent.click(within(menu).getByRole("menuitem", { name: "Back to src" }));
  expect(await within(menu).findByRole("menuitemradio", { name: "main.rs" })).toBeInTheDocument();
  expect(within(menu).queryByRole("menuitem", { name: /Back to/ })).not.toBeInTheDocument();
  fireEvent.keyDown(menu, { key: "Escape" });
  await waitFor(() => expect(screen.queryByRole("menu")).not.toBeInTheDocument());

  fireEvent.click(screen.getByRole("button", { name: "Browse auth-repro" }));
  const rootMenu = await screen.findByRole("menu");
  expect(await within(rootMenu).findByRole("menuitemradio", { name: "README.md" })).toBeInTheDocument();
  fireEvent.click(within(rootMenu).getByRole("menuitemradio", { name: "README.md" }));
  await waitFor(() => expect(useUi.getState().inspector.tab).toBe("file:m1:README.md"));
  expect(await screen.findByTestId("source-preview")).toHaveTextContent("// README.md");

  act(() => useUi.getState().activateTab("file:m1:src/main.rs"));
  fireEvent.click(await screen.findByRole("button", { name: "src" }));
  const tree = screen.getByRole("tree", { name: "auth-repro files" });
  await waitFor(() => expect(within(tree).getByText("src/")).toHaveAttribute("aria-selected", "true"));
  expect(useUi.getState().inspector.tab).toBe("file:m1:src/main.rs");
});

test("a file's word wrap and explorer stay as you left them, for every file and after a reload", async () => {
  fakeApi({
    "GET /v1/machines/:id": m,
    "GET /v1/machines/:id/files": (c: Call): FsEntry =>
      c.query.get("path")
        ? { fs_id: "s2", path: c.query.get("path")!, kind: "file", size: 2, mode: 0o644, mtime: "2026-11-10T00:00:00Z", content: btoa("b\n") }
        : { fs_id: "s2", path: "", kind: "dir", size: 0, mode: 0o755, mtime: "2026-11-10T00:00:00Z", entries: [{ name: "a.ts", kind: "file", size: 2 }, { name: "b.ts", kind: "file", size: 2 }] },
  });
  useUi.setState({ inspector: { tab: "machine" } });
  const view = renderInspector();
  act(() => useUi.getState().inspectFile("m1", "a.ts"));
  fireEvent.click(await screen.findByRole("button", { name: "Enable word wrap" }));
  fireEvent.click(screen.getByRole("button", { name: "Hide file explorer" }));
  expect(screen.queryByRole("complementary", { name: "File explorer" })).not.toBeInTheDocument();
  act(() => useUi.getState().inspectFile("m1", "b.ts"));
  expect(await screen.findByRole("button", { name: "Disable word wrap" })).toHaveAttribute("aria-pressed", "true");
  expect(screen.getByRole("button", { name: "Show file explorer" })).toHaveAttribute("aria-pressed", "false");
  expect(JSON.parse(localStorage.getItem("anastro.ui")!).state.filePrefs).toEqual({ wrap: true, explorer: false });

  view.unmount();
  const stored = localStorage.getItem("anastro.ui")!;
  useUi.setState({ filePrefs: { wrap: false, explorer: true } });
  localStorage.setItem("anastro.ui", stored);
  await act(() => useUi.persist.rehydrate());
  expect(useUi.getState().filePrefs).toEqual({ wrap: true, explorer: false });
});

test("markdown, tables and pages show rendered or as source, as you last chose for each", async () => {
  const bodies: Record<string, string> = {
    "README.md": "# Hello\n\nSome *text*.",
    "data.csv": 'name,qty\n"Ann, B",2\n',
    "page.html": "<h1>Page</h1><script>parent.hacked = true</script>",
  };
  fakeApi({
    "GET /v1/machines/:id": m,
    "GET /v1/machines/:id/files": (c: Call): FsEntry => {
      const path = c.query.get("path") ?? "";
      if (!path) return { fs_id: "s2", path, kind: "dir", size: 0, mode: 0o755, mtime: "2026-11-10T00:00:00Z", entries: [] };
      return { fs_id: "s2", path, kind: "file", size: bodies[path].length, mode: 0o644, mtime: "2026-11-10T00:00:00Z", content: btoa(bodies[path]) };
    },
  });
  useUi.setState({ inspector: { tab: "machine" } });
  renderInspector();

  act(() => useUi.getState().inspectFile("m1", "README.md"));
  expect(await screen.findByTestId("source-preview")).toHaveTextContent("# Hello");
  fireEvent.click(screen.getByRole("button", { name: "Show rendered markdown" }));
  expect(await screen.findByRole("heading", { name: "Hello" })).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Enable word wrap" })).not.toBeInTheDocument();

  act(() => useUi.getState().inspectFile("m1", "data.csv"));
  const table = await screen.findByRole("table", { name: "data.csv" });
  expect(within(table).getAllByRole("row").map((r) => [...r.children].map((c) => c.textContent))).toEqual([
    ["name", "qty"],
    ["Ann, B", "2"],
  ]);
  fireEvent.click(screen.getByRole("button", { name: "Show source" }));
  expect(await screen.findByTestId("source-preview")).toHaveTextContent("name,qty");

  act(() => useUi.getState().inspectFile("m1", "page.html"));
  const frame = await screen.findByTitle("page.html");
  expect(frame).toHaveAttribute("sandbox", "");
  expect(frame).toHaveAttribute("srcdoc", bodies["page.html"]);
  fireEvent.click(screen.getByRole("button", { name: "Show HTML source" }));
  expect(await screen.findByTestId("source-preview")).toHaveTextContent("<h1>Page</h1>");

  expect(useUi.getState().filePrefs).toMatchObject({ markdown: true, table: false, html: false });
  act(() => useUi.getState().inspectFile("m1", "README.md"));
  expect(await screen.findByRole("heading", { name: "Hello" })).toBeInTheDocument();
});

test("images, audio, video and PDFs show from their bytes, read whole; one too large says so", async () => {
  const api = fakeApi({
    "GET /v1/machines/:id": m,
    "GET /v1/machines/:id/files": (c: Call): FsEntry => {
      const path = c.query.get("path") ?? "";
      if (!path) return { fs_id: "s2", path, kind: "dir", size: 0, mode: 0o755, mtime: "2026-11-10T00:00:00Z", entries: [] };
      const big = path === "big.mp4";
      return { fs_id: "s2", path, kind: "file", size: big ? 40 << 20 : 4, mode: 0o644, mtime: "2026-11-10T00:00:00Z", content: btoa("\x89PN\0"), truncated: big };
    },
  });
  const blobs: Blob[] = [];
  const revoked: string[] = [];
  vi.stubGlobal("URL", Object.assign(class extends URL {}, {
    createObjectURL: (b: Blob) => `blob:${blobs.push(b)}`,
    revokeObjectURL: (u: string) => revoked.push(u),
  }));
  useUi.setState({ inspector: { tab: "machine" } });
  renderInspector();

  act(() => useUi.getState().inspectFile("m1", "logo.png"));
  expect(await screen.findByRole("img", { name: "logo.png" })).toHaveAttribute("src", "blob:1");
  expect(blobs[0].type).toBe("image/png");
  const read = api.find("GET", "/v1/machines/m1/files").find((c) => c.query.get("path") === "logo.png");
  expect(read?.query.get("limit")).toBe(String(16 << 20));

  act(() => useUi.getState().inspectFile("m1", "song.mp3"));
  await waitFor(() => expect(document.querySelector("audio")).toHaveAttribute("src", "blob:2"));
  expect(revoked).toContain("blob:1");
  act(() => useUi.getState().inspectFile("m1", "clip.webm"));
  await waitFor(() => expect(document.querySelector("video")).toHaveAttribute("src", "blob:3"));
  act(() => useUi.getState().inspectFile("m1", "doc.pdf"));
  expect(await screen.findByTitle("doc.pdf")).toHaveAttribute("src", "blob:4");
  expect(blobs.map((b) => b.type)).toEqual(["image/png", "audio/mpeg", "video/webm", "application/pdf"]);

  act(() => useUi.getState().inspectFile("m1", "big.mp4"));
  expect(await screen.findByText(/Too large to preview: 41,943,040 bytes/)).toBeInTheDocument();
});

test("a file opens at a line: scrolled to and marked, again when asked again, in source even when it'd render", async () => {
  const bodies: Record<string, string> = { "src/main.rs": "a\nb\nc\nd\n", "NOTES.md": "# Notes\n\none\ntwo\n" };
  fakeApi({
    "GET /v1/machines/:id": m,
    "GET /v1/machines/:id/files": (c: Call): FsEntry => {
      const path = c.query.get("path") ?? "";
      if (!path) return { fs_id: "s2", path, kind: "dir", size: 0, mode: 0o755, mtime: "2026-11-10T00:00:00Z", entries: [] };
      return { fs_id: "s2", path, kind: "file", size: 8, mode: 0o644, mtime: "2026-11-10T00:00:00Z", content: btoa(bodies[path]) };
    },
  });
  scrolls.length = 0;
  useUi.setState({ inspector: { tab: "machine" }, filePrefs: { wrap: false, explorer: true, markdown: true } });
  renderInspector();
  act(() => useUi.getState().inspectFile("m1", "src/main.rs", 3));
  await screen.findByTestId("source-preview");
  const view = () => screen.getByTestId("source-preview").closest("[data-testid=code-view]");
  expect(view()).toHaveAttribute("data-selected-lines", "3-3");
  await waitFor(() => expect(scrolls).toEqual([{ type: "line", id: "src/main.rs", lineNumber: 3, align: "center" }]));
  act(() => useUi.getState().inspectFile("m1", "src/main.rs", 99));
  await waitFor(() => expect(scrolls.at(-1)).toMatchObject({ lineNumber: 4 }));
  expect(view()).toHaveAttribute("data-selected-lines", "4-4");
  act(() => useUi.getState().inspectFile("m1", "src/main.rs", 4));
  await waitFor(() => expect(scrolls).toHaveLength(3));

  act(() => useUi.getState().inspectFile("m1", "NOTES.md", 3));
  expect(await screen.findByTestId("source-preview")).toHaveTextContent("# Notes");
  expect(view()).toHaveAttribute("data-selected-lines", "3-3");
  fireEvent.click(screen.getByRole("button", { name: "Show rendered markdown" }));
  expect(await screen.findByRole("heading", { name: "Notes" })).toBeInTheDocument();
  expect(useUi.getState().filePrefs.markdown).toBe(true);
});

test("lines picked in a file take a comment, which goes into the thread's draft with the lines", async () => {
  fakeApi({
    "GET /v1/machines/:id": m,
    "GET /v1/machines/:id/files": (c: Call): FsEntry => {
      const path = c.query.get("path") ?? "";
      if (!path) return { fs_id: "s2", path, kind: "dir", size: 0, mode: 0o755, mtime: "2026-11-10T00:00:00Z", entries: [] };
      return { fs_id: "s2", path, kind: "file", size: 8, mode: 0o644, mtime: "2026-11-10T00:00:00Z", content: btoa("a\nb\nc\nd\n") };
    },
  });
  useUi.setState({ thread: "t1", inspector: { tab: "machine" } });
  renderInspector();
  act(() => useUi.getState().inspectFile("m1", "src/main.rs"));
  await screen.findByTestId("source-preview");
  expect(codeView.options).toMatchObject({ enableGutterUtility: true, enableLineSelection: true });

  // Dragged up the line numbers from 3 to 2.
  act(() => (codeView.options?.onLineSelectionEnd as (r: unknown) => void)({ start: 3, end: 2 }));
  const box = await screen.findByRole("textbox", { name: "Comment on lines L2 to L3" });
  fireEvent.change(box, { target: { value: "Why both?" } });
  fireEvent.click(screen.getByRole("button", { name: "Comment" }));
  expect(useUi.getState().drafts.t1).toBe("src/main.rs lines 2-3:\n```rs\nb\nc\n```\nWhy both?\n");
  expect(screen.getByTestId("annotation")).toHaveAttribute("data-line", "3");
  expect(screen.getByTestId("annotation")).toHaveTextContent("Why both?");

  // One from the gutter, on a line of its own.
  act(() => gutterUtility("src/main.rs", { start: 4, end: 4 }));
  fireEvent.change(await screen.findByRole("textbox", { name: "Comment on lines L4" }), { target: { value: "Last" } });
  fireEvent.click(screen.getByRole("button", { name: "Comment" }));
  expect(useUi.getState().drafts.t1).toMatch(/Why both\?\n\nsrc\/main\.rs line 4:\n```rs\nd\n```\nLast\n$/);
});

test("a file in the tree is added to the chat or copied as a mention from its menu, or dragged there", async () => {
  fakeApi({
    "GET /v1/machines/:id": m,
    "GET /v1/machines/:id/files": (c: Call): FsEntry => {
      const path = c.query.get("path") ?? "";
      if (path === "") return { fs_id: "s2", path, kind: "dir", size: 0, mode: 0o755, mtime: "2026-11-10T00:00:00Z", entries: [{ name: "src", kind: "dir", size: 0 }, { name: "my notes.md", kind: "file", size: 1 }] };
      return { fs_id: "s2", path, kind: "dir", size: 0, mode: 0o755, mtime: "2026-11-10T00:00:00Z", entries: [] };
    },
  });
  const writeText = vi.fn(async () => {});
  vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
  useUi.setState({ thread: "t1", drafts: { t1: "Look at" }, tabs: [{ id: "files", kind: "files" }], inspector: { tab: "files", machine: "m1" } });
  renderInspector();
  const tree = await screen.findByRole("tree", { name: "auth-repro files" });
  const row = await within(tree).findByText("my notes.md");

  fireEvent.contextMenu(row);
  fireEvent.click(await screen.findByRole("menuitem", { name: "Add to chat" }));
  expect(useUi.getState().drafts.t1).toBe("Look at [my notes.md](my%20notes.md) ");
  await waitFor(() => expect(screen.queryByRole("menu")).not.toBeInTheDocument());

  fireEvent.contextMenu(within(tree).getByText("src/"));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Copy mention" }));
  expect(writeText).toHaveBeenCalledWith("[src](src)");

  // Dragged, it carries the mention, and doesn't open the file.
  const setData = vi.fn();
  fireEvent.dragStart(row, { dataTransfer: { setData } });
  expect(setData).toHaveBeenCalledWith(MENTION_TYPE, "[my notes.md](my%20notes.md)");
  fireEvent.click(row);
  expect(screen.getAllByRole("tab").map((t) => t.textContent)).toEqual(["Files"]);
  fireEvent.dragEnd(row);
  fireEvent.click(row);
  expect(screen.getAllByRole("tab").map((t) => t.textContent)).toEqual(["my notes.md"]);
});

test("searching files asks the host about the whole snapshot, not just the folders listed", async () => {
  const api = fakeApi({
    "GET /v1/machines/:id": m,
    "GET /v1/machines/:id/files": (c: Call): FsEntry => {
      const search = c.query.get("search");
      const entries: FsEntry["entries"] = search
        ? [{ name: "src/deep/auth.ts", kind: "file", size: 1 }]
        : [{ name: "src", kind: "dir", size: 0 }, { name: "README.md", kind: "file", size: 1 }];
      return { fs_id: "s2", path: "", kind: "dir", size: 0, mode: 0o755, mtime: "2026-11-10T00:00:00Z", entries, truncated: !!search };
    },
  });
  useUi.setState({ tabs: [{ id: "files", kind: "files" }], inspector: { tab: "files", machine: "m1" } });
  renderInspector();
  const tree = await screen.findByRole("tree", { name: "auth-repro files" });
  const items = () => within(tree).getAllByRole("treeitem").map((t) => t.textContent);
  await waitFor(() => expect(items()).toEqual(["README.md", "src/"]));
  fireEvent.change(screen.getByRole("searchbox", { name: "Search auth-repro files" }), { target: { value: "auth" } });
  await waitFor(() => expect(items()).toEqual(["README.md", "src/", "src/deep/", "src/deep/auth.ts"]));
  const asked = api.find("GET", "/v1/machines/m1/files").filter((c) => c.query.has("search"));
  expect(asked.map((c) => c.query.toString())).toEqual(["fs_id=s2&search=auth"]);
  expect(screen.getByText("More matches available. Refine your search.")).toBeInTheDocument();

  fireEvent.click(within(tree).getByText("src/deep/auth.ts"));
  await waitFor(() => expect(useUi.getState().inspector.tab).toBe("file:m1:src/deep/auth.ts"));
});

test("the scope menu picks all changes, or goes back to following the latest turn", async () => {
  const api = fakeApi({
    "GET /v1/machines/:id": m,
    "GET /v1/threads/:id/entries": log,
    "GET /v1/machines/:id/history": history,
    "GET /v1/machines/:id/diff": (c: Call) => fsDiff(c.query.get("from")!, c.query.get("to") ?? "s2"),
  });
  useUi.setState({ tabs: [{ id: "diff", kind: "diff" }], inspector: { tab: "diff", machine: "m1" } });
  renderInspector();
  fireEvent.click(await screen.findByRole("button", { name: "Diff scope: Latest turn" }));
  fireEvent.click(await screen.findByRole("menuitemradio", { name: "All changes" }));
  expect(await screen.findByRole("button", { name: "Diff scope: All changes" })).toBeInTheDocument();
  expect(useUi.getState().diff).toEqual({ machine: "m1", from: "s0", to: undefined });
  await waitFor(() => expect(api.find("GET", "/v1/machines/m1/diff").at(-1)?.query.toString()).toBe("from=s0"));
  fireEvent.click(screen.getByRole("button", { name: "Diff scope: All changes" }));
  fireEvent.click(await screen.findByRole("menuitemradio", { name: "Latest turn" }));
  expect(await screen.findByRole("button", { name: "Diff scope: Latest turn" })).toBeInTheDocument();
  expect(useUi.getState().diff).toBeUndefined();
});

test("the diff refreshes by its button and when the window gets focus", async () => {
  const api = fakeApi({
    "GET /v1/machines/:id": m,
    "GET /v1/threads/:id/entries": log,
    "GET /v1/machines/:id/history": history,
    "GET /v1/machines/:id/diff": (c: Call) => fsDiff(c.query.get("from")!, c.query.get("to") ?? "s2"),
  });
  useUi.setState({ tabs: [{ id: "diff", kind: "diff" }], inspector: { tab: "diff", machine: "m1" } });
  renderInspector();
  await waitFor(() => expect(screen.getAllByTestId("diff-file")).toHaveLength(2));
  const asked = (path: string) => api.find("GET", path).length;
  expect([asked("/v1/machines/m1/diff"), asked("/v1/machines/m1/history"), asked("/v1/threads/t1/entries")]).toEqual([1, 1, 1]);
  fireEvent.click(screen.getByRole("button", { name: /Refresh/ }));
  await waitFor(() => expect(asked("/v1/machines/m1/diff")).toBe(2));
  expect([asked("/v1/machines/m1/history"), asked("/v1/threads/t1/entries")]).toEqual([2, 2]);
  await waitFor(() => expect(screen.getByRole("button", { name: "Refresh diff" })).toBeInTheDocument());
  fireEvent.focus(window);
  await waitFor(() => expect(asked("/v1/machines/m1/diff")).toBe(3));
  expect(asked("/v1/machines/m1/history")).toBe(3);
});

test("the diff's file tree selects the file the chat opens, again when asked again", async () => {
  fakeApi({
    "GET /v1/machines/:id": m,
    "GET /v1/threads/:id/entries": log,
    "GET /v1/machines/:id/history": history,
    "GET /v1/machines/:id/diff": (c: Call) => fsDiff(c.query.get("from")!, c.query.get("to") ?? "s2"),
  });
  useUi.setState({ tabs: [{ id: "diff", kind: "diff" }], inspector: { tab: "diff", machine: "m1" }, diffPrefs: { layout: "stacked", wrap: false, tree: true } });
  renderInspector();
  const tree = await screen.findByRole("tree", { name: "Latest turn files" });
  const selected = () => within(tree).getAllByRole("treeitem").filter((t) => t.getAttribute("aria-selected") === "true").map((t) => t.textContent);
  expect(selected()).toEqual([]);
  act(() => useUi.getState().inspectDiff("m1", { from: "s1", to: "s2", path: "notes/new.md" }));
  await waitFor(() => expect(selected()).toEqual(["notes/new.md"]));
  fireEvent.click(within(tree).getByText("auth.ts"));
  expect(selected()).toEqual(["auth.ts"]);
  act(() => useUi.getState().inspectDiff("m1", { from: "s1", to: "s2", path: "notes/new.md" }));
  await waitFor(() => expect(selected()).toEqual(["notes/new.md"]));
});

test("with the setting, a diff's files start collapsed; the scope menu says when each turn finished", async () => {
  const done = new Date(2026, 10, 10, 9, 5).getTime();
  const timed = { ...log, entries: log.entries.map((e) => (e.entry.id === 6 ? { ...e, entry: { ...e.entry, model: [{ ...(e.entry.model[0] as object), timestamp: done }] } } : e)) };
  fakeApi({
    "GET /v1/machines/:id": m,
    "GET /v1/threads/:id/entries": timed,
    "GET /v1/machines/:id/history": history,
    "GET /v1/machines/:id/diff": (c: Call) => fsDiff(c.query.get("from")!, c.query.get("to") ?? "s2"),
  });
  useUi.setState({ tabs: [{ id: "diff", kind: "diff" }], inspector: { tab: "diff", machine: "m1" }, diffPrefs: { layout: "stacked", wrap: false, tree: false, collapsed: true } });
  renderInspector();
  await waitFor(() => expect(screen.getAllByTestId("diff-file")).toHaveLength(2));
  expect(screen.queryAllByTestId("diff-body")).toHaveLength(0);
  expect(screen.getByRole("button", { name: "Expand all files" })).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Expand auth.ts" }));
  expect(screen.getAllByTestId("diff-body")).toHaveLength(1);

  fireEvent.click(screen.getByRole("button", { name: "Diff scope: Latest turn" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Turn" }));
  const turn2 = await screen.findByRole("menuitemradio", { name: /Turn 2/ });
  expect(turn2).toHaveTextContent(stamp(done));
  expect(screen.getByRole("menuitemradio", { name: /Turn 1/ })).toHaveTextContent(/^Turn 11 call$/);
});

test("a diff past its size cap loads its other files one by one as they near the view, each retried if it fails", async () => {
  const names = ["b.ts", "c.ts", "d.ts", "e.ts", "f.ts", "g.ts"];
  const change = (path: string) => ({ path, change: "modified" as const, kind: "file" as const, content: true, mode_before: 0o644, mode_after: 0o644 });
  const section = (path: string) => `--- a/${path}\n+++ b/${path}\n@@ -1 +1 @@\n-x\n+${path}\n`;
  let failC = true;
  const api = fakeApi({
    "GET /v1/machines/:id": m,
    "GET /v1/threads/:id/entries": log,
    "GET /v1/machines/:id/history": history,
    "GET /v1/machines/:id/diff": (c: Call) => {
      const path = c.query.get("path");
      if (!path) return { from: "s1", to: "s2", changes: ["a.ts", ...names].map(change), diff: section("a.ts"), truncated: true };
      if (path === "c.ts" && failC) return problem(503, "no host");
      return { from: "s1", to: "s2", changes: [change(path)], diff: section(path), truncated: false };
    },
  });
  const observers: IntersectionObserverCallback[] = [];
  vi.stubGlobal(
    "IntersectionObserver",
    class {
      constructor(cb: IntersectionObserverCallback) {
        observers.push(cb);
      }
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener() {}, removeEventListener() {} }));
  useUi.setState({ tabs: [{ id: "diff", kind: "diff" }], inspector: { tab: "diff", machine: "m1" }, diffPrefs: { layout: "stacked", wrap: false, tree: true } });
  renderInspector();
  const shown = () => screen.getAllByTestId("diff-file").map((f) => f.querySelector("[data-title]")?.textContent);
  const asked = () => api.find("GET", "/v1/machines/m1/diff").flatMap((c) => c.query.get("path") ?? []);
  await waitFor(() => expect(shown()).toEqual(["a.ts", "b.ts", "c.ts", "d.ts", "e.ts"]));
  expect(asked()).toEqual(["b.ts", "c.ts", "d.ts", "e.ts"]);
  expect(api.find("GET", "/v1/machines/m1/diff")[1].query.toString()).toBe("from=s1&to=s2&path=b.ts");
  expect(screen.queryByText(/exceeds the size limit/)).not.toBeInTheDocument();
  expect(screen.getByRole("status", { name: "Loading diff…" })).toBeInTheDocument();
  // Every file is in the tree already.
  expect(within(screen.getByRole("tree", { name: "Latest turn files" })).getAllByRole("treeitem")).toHaveLength(7);

  act(() => {
    for (const cb of observers) cb([{ isIntersecting: true } as IntersectionObserverEntry], {} as IntersectionObserver);
  });
  await waitFor(() => expect(shown()).toEqual(["a.ts", "b.ts", "c.ts", "d.ts", "e.ts", "f.ts", "g.ts"]));
  expect(screen.queryByRole("status", { name: "Loading diff…" })).not.toBeInTheDocument();

  // c.ts failed: it can't be opened, and retries.
  expect(screen.getByRole("button", { name: "Expand c.ts" })).toBeDisabled();
  failC = false;
  fireEvent.click(screen.getByRole("button", { name: "Retry loading diff" }));
  await waitFor(() => expect(screen.getByRole("button", { name: "Collapse c.ts" })).toBeEnabled());
  expect(screen.queryByRole("button", { name: "Retry loading diff" })).not.toBeInTheDocument();
});

test("hiding whitespace changes asks for the diff without them, and is kept", async () => {
  const api = fakeApi({
    "GET /v1/machines/:id": m,
    "GET /v1/threads/:id/entries": log,
    "GET /v1/machines/:id/history": history,
    "GET /v1/machines/:id/diff": (c: Call) => fsDiff(c.query.get("from")!, c.query.get("to") ?? "s2"),
  });
  useUi.setState({ tabs: [{ id: "diff", kind: "diff" }], inspector: { tab: "diff", machine: "m1" } });
  renderInspector();
  await waitFor(() => expect(screen.getAllByTestId("diff-file")).toHaveLength(2));
  fireEvent.click(screen.getByRole("button", { name: "Hide whitespace changes" }));
  await waitFor(() =>
    expect(api.find("GET", "/v1/machines/m1/diff").map((c) => c.query.toString())).toEqual(["from=s1&to=s2", "from=s1&to=s2&ignore_whitespace=true"]),
  );
  expect(screen.getByRole("button", { name: "Show whitespace changes" })).toHaveAttribute("aria-pressed", "true");
  expect(useUi.getState().diffPrefs.ignoreWhitespace).toBe(true);
  expect(JSON.parse(localStorage.getItem("anastro.ui")!).state.diffPrefs.ignoreWhitespace).toBe(true);
});

const sha256 = async (text: string) =>
  Array.from(new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text))), (b) => b.toString(16).padStart(2, "0")).join("");
const textFile = (path: string, text: string, fsId = "s2"): FsEntry => ({
  fs_id: fsId,
  path,
  kind: "file",
  size: text.length,
  mode: 0o644,
  mtime: "2026-11-10T00:00:00Z",
  content: btoa(text),
});
const root: FsEntry = { fs_id: "s2", path: "", kind: "dir", size: 0, mode: 0o755, mtime: "2026-11-10T00:00:00Z", entries: [] };

/** A running machine whose files hold "a\n" at s2; a save `put` answers moves its head to s3, holding what was saved. */
function savingMachine(put: (c: Call) => unknown) {
  let saved: string | undefined;
  return {
    "GET /v1/machines/:id": () => machine({ head: saved === undefined ? "s2" : "s3", workspace: "w1" }),
    "GET /v1/machines/:id/files": (c: Call) => {
      const path = c.query.get("path");
      if (!path) return root;
      return c.query.get("fs_id") === "s3" ? textFile(path, saved!, "s3") : textFile(path, "a\n");
    },
    "PUT /v1/machines/:id/files": (c: Call) => {
      const answer = put(c);
      if (!(answer instanceof Response)) saved = atob((c.body as { content: string }).content);
      return answer;
    },
  };
}

test("a file is edited and saved to the running machine with mod+S; its tab marks it unsaved until then", async () => {
  useFileDrafts.setState({ drafts: {} });
  const api = fakeApi({
    "GET /v1/threads/:id": { thread: { id: "t1", status: "waiting" } },
    ...savingMachine((c) => ({ path: c.query.get("path"), sha256: "saved", fs_id: "s3" })),
  });
  useUi.setState({ thread: "t1", inspector: { tab: "machine" } });
  renderInspector();
  act(() => useUi.getState().inspectFile("m1", "src/main.rs"));
  await screen.findByTestId("source-preview");
  const writeText = vi.fn(async () => {});
  vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
  fireEvent.click(screen.getByRole("button", { name: "Copy contents" }));
  expect(writeText).toHaveBeenCalledWith("a\n");

  fireEvent.click(screen.getByRole("button", { name: "Edit file" }));
  const box = await screen.findByRole("textbox", { name: "Edit src/main.rs" });
  expect(screen.queryByTestId("unsaved")).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: /^Save/ })).toBeDisabled();
  fireEvent.change(box, { target: { value: "b\n" } });
  expect(screen.getByTestId("unsaved")).toBeInTheDocument();
  expect(screen.getByRole("tab", { name: "main.rs, unsaved" })).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Copy contents" }));
  expect(writeText).toHaveBeenLastCalledWith("b\n");

  // Switching away keeps the edit.
  act(() => useUi.getState().inspectFile("m1", "other.txt"));
  await waitFor(() => expect(screen.queryByRole("textbox", { name: "Edit src/main.rs" })).not.toBeInTheDocument());
  act(() => useUi.getState().activateTab("file:m1:src/main.rs"));
  const again = await screen.findByRole("textbox", { name: "Edit src/main.rs" });
  expect(again).toHaveValue("b\n");

  fireEvent.keyDown(again, { key: "s", metaKey: true, ctrlKey: true });
  await waitFor(() => expect(api.find("PUT", "/v1/machines/m1/files")).toHaveLength(1));
  const [put] = api.find("PUT", "/v1/machines/m1/files");
  expect(put.query.get("path")).toBe("src/main.rs");
  expect(put.body).toEqual({ content: btoa("b\n"), expected_sha256: await sha256("a\n") });
  await waitFor(() => expect(screen.queryByTestId("unsaved")).not.toBeInTheDocument());
  expect(useFileDrafts.getState().drafts["m1:src/main.rs"]).toMatchObject({ base: "b\n", sha256: "saved", fsId: "s3" });

  fireEvent.click(screen.getByRole("button", { name: "Stop editing" }));
  expect(await screen.findByTestId("source-preview")).toBeInTheDocument();
});

test("a save the machine refuses as changed offers to overwrite it; the agent at work is said", async () => {
  useFileDrafts.setState({ drafts: {} });
  const api = fakeApi({
    "GET /v1/threads/:id": { thread: { id: "t1", status: "running" } },
    ...savingMachine((c) =>
      (c.body as { expected_sha256?: string }).expected_sha256
        ? new Response(JSON.stringify({ type: "urn:anastro:problem:file-changed", status: 409, detail: "src/main.rs changed since it was read" }), {
            status: 409,
            headers: { "content-type": "application/problem+json" },
          })
        : { path: "src/main.rs", sha256: "mine", fs_id: "s3" },
    ),
  });
  useUi.setState({ thread: "t1", inspector: { tab: "machine" } });
  renderInspector();
  act(() => useUi.getState().inspectFile("m1", "src/main.rs"));
  fireEvent.click(await screen.findByRole("button", { name: "Edit file" }));
  fireEvent.change(await screen.findByRole("textbox", { name: "Edit src/main.rs" }), { target: { value: "mine\n" } });
  expect(await screen.findByText("The agent is working on auth-repro and may change this file too.")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: /^Save/ }));
  expect(await screen.findByText(/src\/main\.rs changed in auth-repro since you began editing/)).toBeInTheDocument();
  expect(screen.getByTestId("unsaved")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Overwrite" }));
  await waitFor(() => expect(api.find("PUT", "/v1/machines/m1/files")).toHaveLength(2));
  expect(api.find("PUT", "/v1/machines/m1/files")[1].body).toEqual({ content: btoa("mine\n") });
  await waitFor(() => expect(screen.queryByTestId("unsaved")).not.toBeInTheDocument());
  expect(screen.queryByRole("button", { name: "Overwrite" })).not.toBeInTheDocument();

});

test("a change in the machine replaces an untouched edit, and is said over one with edits; Reload checkpoints and takes it", async () => {
  useFileDrafts.setState({ drafts: {} });
  let head = "s2";
  const bodies: Record<string, string> = { s2: "a\n", s4: "theirs\n", s5: "fresh\n", s6: "other\n" };
  const api = fakeApi({
    "GET /v1/machines/:id": () => machine({ head, workspace: "w1" }),
    "GET /v1/threads/:id": { thread: { id: "t1", status: "waiting" } },
    "GET /v1/machines/:id/files": (c: Call) => (c.query.get("path") ? textFile(c.query.get("path")!, bodies[c.query.get("fs_id")!], c.query.get("fs_id")!) : root),
    "POST /v1/machines/:id/checkpoint": () => {
      head = "s5";
      return { fs_id: "s5", fs_before: "s4" };
    },
  });
  const refetch = () =>
    act(() => {
      focusManager.setFocused(false);
      focusManager.setFocused(true);
    });
  useUi.setState({ thread: "t1", inspector: { tab: "machine" } });
  renderInspector();
  act(() => useUi.getState().inspectFile("m1", "src/main.rs"));
  fireEvent.click(await screen.findByRole("button", { name: "Edit file" }));
  expect(await screen.findByRole("textbox", { name: "Edit src/main.rs" })).toHaveValue("a\n");

  head = "s4";
  refetch();
  await waitFor(() => expect(screen.getByRole("textbox", { name: "Edit src/main.rs" })).toHaveValue("theirs\n"));
  expect(screen.queryByText(/since you began editing/)).not.toBeInTheDocument();

  fireEvent.change(screen.getByRole("textbox", { name: "Edit src/main.rs" }), { target: { value: "mine\n" } });
  head = "s6";
  refetch();
  expect(await screen.findByText(/src\/main\.rs changed in auth-repro since you began editing; saving asks/)).toBeInTheDocument();
  expect(screen.getByRole("textbox", { name: "Edit src/main.rs" })).toHaveValue("mine\n");
  head = "s4";
  fireEvent.click(screen.getByRole("button", { name: "Reload" }));
  await waitFor(() => expect(screen.getByRole("textbox", { name: "Edit src/main.rs" })).toHaveValue("fresh\n"));
  expect(api.find("POST", "/v1/machines/m1/checkpoint")).toHaveLength(1);
  expect(screen.queryByTestId("unsaved")).not.toBeInTheDocument();
  focusManager.setFocused(undefined);
});

test("a stopped machine's file is edited but not saved: the edit stays, and Resume is at hand", async () => {
  useFileDrafts.setState({ drafts: {} });
  const api = fakeApi({
    "GET /v1/machines/:id": machine({ head: "s2", workspace: "w1", state: "stopped", desired_state: "stopped" }),
    "GET /v1/threads/:id": { thread: { id: "t1", status: "waiting" } },
    "GET /v1/machines/:id/files": (c: Call) => (c.query.get("path") ? textFile(c.query.get("path")!, "a\n") : root),
    "POST /v1/machines/:id/resume": machine({ head: "s2", workspace: "w1", desired_state: "running", state: "pending" }),
  });
  useUi.setState({ thread: "t1", inspector: { tab: "machine" } });
  renderInspector();
  act(() => useUi.getState().inspectFile("m1", "src/main.rs"));
  fireEvent.click(await screen.findByRole("button", { name: "Edit file" }));
  fireEvent.change(await screen.findByRole("textbox", { name: "Edit src/main.rs" }), { target: { value: "later\n" } });
  expect(screen.getByText("auth-repro is stopped: resume it to save. Your edits are kept until then.")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: /^Save/ })).toBeDisabled();
  fireEvent.keyDown(screen.getByRole("textbox", { name: "Edit src/main.rs" }), { key: "s", metaKey: true, ctrlKey: true });
  fireEvent.click(screen.getByRole("button", { name: "Resume" }));
  await waitFor(() => expect(api.find("POST", "/v1/machines/m1/resume")).toHaveLength(1));
  expect(api.find("PUT", "/v1/machines/m1/files")).toHaveLength(0);
  expect(screen.getByTestId("unsaved")).toBeInTheDocument();
});

test("a machine without a workspace has nothing to diff", async () => {
  fakeApi({ "GET /v1/machines/:id": machine({ workspace: null, head: null }) });
  useUi.setState({ tabs: [{ id: "diff", kind: "diff" }], inspector: { tab: "diff", machine: "m1" } });
  renderInspector();
  expect(await screen.findByText(/keeps its files on its host/)).toBeInTheDocument();
});

test("the machine tab lists what the package firewall refused for it", async () => {
  fakeApi({
    "GET /v1/machines/:id": m,
    "GET /v1/machines/:id/history": history,
    "GET /v1/machines/:id/package-refusals": [
      { ecosystem: "npm", package: "evil", version: "1.0.0", action: "refused", reason: "malware", ids: ["MAL-2025-1"], at: new Date().toISOString() },
      { ecosystem: "Maven", package: "com.evil:lib", version: "2.0", action: "left_out", reason: "malware", ids: ["MAL-2025-2"], at: new Date().toISOString() },
      { ecosystem: "PyPI", package: "requests", version: null, action: "refused", reason: "unchecked", ids: [], at: new Date().toISOString() },
    ],
  });
  useUi.setState({ tabs: [{ id: "machine", kind: "machine" }], inspector: { tab: "machine", machine: "m1" } });
  renderInspector();
  const group = await screen.findByRole("region", { name: "Package firewall" });
  const rows = within(group).getAllByRole("listitem").map((li) => li.textContent);
  expect(rows[0]).toContain("evil@1.0.0 malware (MAL-2025-1), download refused");
  expect(rows[1]).toContain("com.evil:lib:2.0 malware (MAL-2025-2), left out of its versions");
  expect(rows[2]).toContain("requests refused: OSV couldn't be reached to check it");
});
