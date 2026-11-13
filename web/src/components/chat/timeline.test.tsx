import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { createRef, useState } from "react";
import { expect, test, vi } from "vitest";
import { machineDiffQuery } from "@/api/queries";
import { fullStamp, stamp } from "@/lib/format";
import { useUi } from "@/lib/store";
import type { ToolCall } from "@/lib/entries";
import type { Row } from "@/lib/turns";
import { ToastProvider } from "../ui/toast";
import { TooltipProvider } from "../ui/tooltip";
import { Timeline, type TimelineHandle } from "./timeline";

function renderTimeline(rows: Row[], props: Partial<Parameters<typeof Timeline>[0]> = {}) {
  return render(
    <TooltipProvider delay={0}>
      <Timeline rows={rows} pending={[]} {...props} />
    </TooltipProvider>,
  );
}

const call = {
  callId: "c1",
  name: "bash",
  args: { machine: "auth-repro", command: "pnpm test" },
  result: { entry: 3, isError: false, text: "1 failed", details: { exit_code: 0, fs_before: "a", fs_after: "b" } },
};

test("user rows, answers, work rows and folds say when they happened", async () => {
  const t = (min: number) => new Date().setHours(9, min, 0, 0);
  renderTimeline([
    { kind: "user", id: "u", entry: 1, text: "hi", images: [], files: [], at: t(1) },
    { kind: "text", id: "a", entry: 2, text: "hello", streaming: false, at: t(2) },
    {
      kind: "work",
      id: "w",
      entry: 3,
      live: false,
      entries: [
        { kind: "thinking", id: "th", entry: 3, text: "hmm", live: false, at: t(3) },
        { kind: "tool", id: "t", entry: 3, call: { ...call, at: t(4) } },
      ],
    },
    { kind: "text", id: "s", entry: 4, text: "streaming", streaming: true, at: t(5) },
  ]);
  for (const min of [1, 2, 3]) expect(screen.getByText(stamp(t(min)))).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: /Ran 1 command/ }));
  expect(screen.getAllByText(stamp(t(3)))).toHaveLength(2);
  expect(screen.getByText(stamp(t(4)))).toBeInTheDocument();
  // A streaming answer has no time yet.
  expect(screen.queryByText(stamp(t(5)))).not.toBeInTheDocument();

  await userEvent.hover(screen.getByText(stamp(t(1))));
  expect(await screen.findByText(fullStamp(t(1)))).toBeInTheDocument();
});

test("a finished turn's work folds behind how long it took, until you open it", () => {
  const turn: Row[] = [
    { kind: "user", id: "u", entry: 1, text: "fix it", images: [], files: [], at: 1_000 },
    { kind: "work", id: "w", entry: 2, live: false, entries: [{ kind: "tool", id: "t", entry: 2, call }] },
    { kind: "text", id: "a", entry: 4, text: "Fixed.", streaming: false, at: 9_000 },
  ];
  const { rerender } = renderTimeline(turn);
  const fold = screen.getByRole("button", { name: "Worked for 8.0s" });
  expect(fold).toHaveAttribute("aria-expanded", "false");
  expect(screen.queryByRole("button", { name: "pnpm test" })).not.toBeInTheDocument();
  expect(screen.getByText("Fixed.")).toBeInTheDocument();
  fireEvent.click(fold);
  expect(fold).toHaveAttribute("aria-expanded", "true");
  expect(screen.getByRole("button", { name: "pnpm test" })).toBeInTheDocument();

  // Still going: nothing folds.
  rerender(
    <TooltipProvider delay={0}>
      <Timeline rows={turn} pending={[]} active />
    </TooltipProvider>,
  );
  expect(screen.queryByRole("button", { name: /Worked for/ })).not.toBeInTheDocument();
});

test("a running turn's header ticks above its work, then becomes the finished disclosure", () => {
  vi.useFakeTimers();
  try {
    vi.setSystemTime(91_000);
    const rows: Row[] = [
      { kind: "user", id: "u", entry: 1, text: "fix it", images: [], files: [], at: 1_000 },
      { kind: "work", id: "w", entry: 2, live: true, entries: [{ kind: "tool", id: "t", entry: 2, call: { ...call, result: undefined } }] },
    ];
    const { rerender } = renderTimeline(rows, { active: true, working: true });
    const header = screen.getByText("Working for 1m 30s");
    expect(header.compareDocumentPosition(screen.getByRole("button", { name: "pnpm test" })) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    act(() => vi.advanceTimersByTime(1_000));
    expect(screen.getByText("Working for 1m 31s")).toBeInTheDocument();
    rerender(
      <TooltipProvider>
        <Timeline rows={[
          rows[0],
          { ...rows[1] as Extract<Row, { kind: "work" }>, live: false },
          { kind: "text", id: "a", entry: 3, text: "Fixed.", streaming: false, at: 92_000 },
        ]} pending={[]} />
      </TooltipProvider>,
    );
    expect(screen.queryByText(/^Working for/)).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Worked for 1m 31s" })).toHaveAttribute("aria-expanded", "false");
    expect(screen.getByText("Fixed.")).toBeInTheDocument();
  } finally {
    vi.useRealTimers();
  }
});

test("a turn can show Working before its first response, using the supplied start time", () => {
  renderTimeline([{ kind: "user", id: "u", entry: 1, text: "go", images: [], files: [] }], { workingSince: Date.now() - 12_000, active: true });
  expect(screen.getByText("Working for 12s")).toBeInTheDocument();
});

test("many machine deletions collapse together and expand to their names and timestamps", () => {
  const rows: Row[] = ["one", "two", "three"].map((name, i) => ({
    kind: "activity", id: `activity-${i}`, entry: i, at: 10_000 + i * 1000,
    activity: { action: "destroyed", by: { id: "alex", kind: "user", name: "Alex" }, machine: { id: name, name } },
  }));
  renderTimeline(rows);
  const group = screen.getByRole("button", { name: /Alex destroyed 3 machines/ });
  expect(group).toHaveAttribute("aria-expanded", "false");
  expect(screen.queryByText("Alex destroyed one")).not.toBeInTheDocument();
  fireEvent.click(group);
  expect(group).toHaveAttribute("aria-expanded", "true");
  const details = screen.getByRole("region", { name: "Tool calls" });
  for (const row of rows) {
    if (row.kind !== "activity") continue;
    expect(within(details).getByText(`Alex destroyed ${row.activity.machine.name}`)).toBeInTheDocument();
    expect(within(details).getAllByText(stamp(row.at!)).length).toBeGreaterThan(0);
  }
  fireEvent.click(group);
  expect(screen.queryByRole("region", { name: "Tool calls" })).not.toBeInTheDocument();
});

test("a failed command remains visible in a collapsed machine changes summary", () => {
  const activity = { action: "ran" as const, by: { id: "alex", kind: "user" as const, name: "Alex" }, machine: { id: "m", name: "machine" }, command: "make" };
  renderTimeline([
    { kind: "activity", id: "a", entry: 1, activity: { ...activity, exit_code: 0 } },
    { kind: "activity", id: "b", entry: 2, activity: { ...activity, exit_code: 1 } },
  ]);
  expect(screen.getByLabelText("a command failed")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: /Alex made 2 machine changes/ }));
  expect(screen.getByText("exit 1")).toBeInTheDocument();
});

test("work a steer cut off folds as a superseded attempt; an attempt that answered folds as usual", () => {
  const interrupted = { ...call, result: { ...call.result, details: { exit_code: 130, interrupted: true } } };
  const rows = (answer?: Row): Row[] => [
    { kind: "user", id: "u", entry: 1, text: "fix it", images: [], files: [], at: 1_000 },
    { kind: "work", id: "w", entry: 2, live: false, entries: [{ kind: "tool", id: "t", entry: 2, call: interrupted }] },
    ...(answer ? [answer] : []),
    { kind: "user", id: "s", entry: 5, text: "no, the other test", images: [], files: [], steer: "steer" },
    { kind: "text", id: "b", entry: 6, text: "On it.", streaming: false },
  ];
  const { unmount } = renderTimeline(rows());
  const fold = screen.getByRole("button", { name: /Superseded attempt/ });
  expect(fold).toHaveTextContent("Cut off by a steer");
  expect(screen.queryByRole("button", { name: "pnpm test" })).not.toBeInTheDocument();
  fireEvent.click(fold);
  expect(screen.getByRole("button", { name: "pnpm test" })).toBeInTheDocument();
  unmount();

  renderTimeline(rows({ kind: "text", id: "a", entry: 4, text: "Done.", streaming: false }));
  expect(screen.queryByRole("button", { name: /Superseded attempt/ })).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: /You stopped/ })).toBeInTheDocument();
});

test("a finished turn lists what it changed, and opens the turn's diff", async () => {
  const change = { machine: "m1", name: "auth-repro", from: "s0", to: "s1" };
  const qc = new QueryClient();
  qc.setQueryData(machineDiffQuery("m1", "s0", "s1").queryKey, {
    from: "s0",
    to: "s1",
    changes: [
      { path: "src/auth.ts", kind: "file", change: "modified", content: true },
      { path: "src/session.ts", kind: "file", change: "added", content: true },
    ],
    diff: ["--- a/src/auth.ts", "+++ b/src/auth.ts", "@@ -1 +1 @@", "-a", "+b", "--- /dev/null", "+++ b/src/session.ts", "@@ -0,0 +1,2 @@", "+x", "+y"].join("\n"),
  });
  const openTurnDiff = vi.fn();
  render(
    <QueryClientProvider client={qc}>
      <TooltipProvider delay={0}>
        <Timeline
          rows={[
            { kind: "user", id: "u", entry: 1, text: "fix it", images: [], files: [] },
            { kind: "text", id: "a", entry: 4, text: "Fixed.", streaming: false },
          ]}
          pending={[]}
          changes={new Map([[1, [change]]])}
          openTurnDiff={openTurnDiff}
        />
      </TooltipProvider>
    </QueryClientProvider>,
  );
  expect(await screen.findByText("2 changed files")).toBeInTheDocument();
  // The card's total, and the folder's.
  expect(screen.getAllByRole("group", { name: "3 additions, 1 deletions" })).toHaveLength(2);
  expect(screen.queryByText("auth.ts")).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Expand all folders" }));
  fireEvent.click(screen.getByRole("button", { name: /session\.ts/ }));
  expect(openTurnDiff).toHaveBeenLastCalledWith(change, "src/session.ts");
  fireEvent.click(screen.getByRole("button", { name: "Open diff" }));
  expect(openTurnDiff).toHaveBeenLastCalledWith(change, "src/auth.ts");
});

test("an open group scrolls within a capped height that grows with the rows you open", () => {
  const second = { ...call, callId: "c2", args: { machine: "auth-repro", command: "pnpm lint" } };
  const resized: (() => void)[] = [];
  vi.stubGlobal(
    "ResizeObserver",
    class {
      constructor(callback: () => void) {
        resized.push(callback);
      }
      observe() {}
      disconnect() {}
    },
  );
  renderTimeline([
    {
      kind: "work",
      id: "w",
      entry: 2,
      live: false,
      entries: [
        { kind: "tool", id: "t1", entry: 2, call },
        { kind: "tool", id: "t2", entry: 2, call: second },
      ],
    },
  ]);
  fireEvent.click(screen.getByRole("button", { name: /Ran 2 commands/ }));
  const region = screen.getByRole("region", { name: "Tool calls" });
  expect(region.style.maxHeight).toMatch(/^calc\(0px \+ min\(18rem, 50dvh\)\)$/);
  const row = within(region).getByRole("button", { name: "pnpm lint" });
  vi.spyOn(row, "offsetHeight", "get").mockReturnValue(124);
  fireEvent.click(row);
  act(() => resized.forEach((r) => r()));
  expect(region.style.maxHeight).toMatch(/^calc\(100px \+ min\(18rem, 50dvh\)\)$/);
});

test("a live group shows its latest thought above the running call, and opens to every step", () => {
  const running = { ...call, callId: "c2", result: undefined, args: { machine: "auth-repro", command: "pnpm lint" } };
  renderTimeline([
    {
      kind: "work",
      id: "w",
      entry: 2,
      live: true,
      entries: [
        { kind: "tool", id: "t1", entry: 2, call },
        { kind: "thinking", id: "th", entry: 3, text: "**Lint next**\n\nthen ship", live: false },
        { kind: "tool", id: "t2", entry: 3, call: running },
      ],
    },
  ]);
  const live = screen.getByRole("button", { name: "Lint next pnpm lint" });
  expect(within(live).getByText("pnpm lint")).toHaveClass("live-tool-shine");
  expect(screen.queryByRole("button", { name: "pnpm test" })).not.toBeInTheDocument();
  fireEvent.click(live);
  expect(live).toHaveAttribute("aria-expanded", "true");
  // Open, the steps show, and the thought is in them rather than over the call.
  expect(within(live).queryByText("Lint next")).not.toBeInTheDocument();
  const steps = screen.getByRole("region", { name: "Tool calls" });
  expect(within(steps).getByRole("button", { name: "pnpm test" })).toBeInTheDocument();
  expect(within(steps).getByText("Lint next then ship")).toBeInTheDocument();
});

test("a thought folds to one line of its text, and opens as markdown", () => {
  renderTimeline([
    { kind: "work", id: "w", entry: 2, live: false, entries: [{ kind: "thinking", id: "th", entry: 2, text: "# Plan\n\nRun **the** `tests`", live: false }] },
  ]);
  const row = screen.getByRole("button", { name: "Plan Run the tests" });
  fireEvent.click(row);
  expect(within(row).getByText("Thought")).toBeInTheDocument();
  expect(within(row).getByRole("heading", { name: "Plan" })).toBeInTheDocument();
  expect(within(row).getByText("the").tagName).toBe("STRONG");
});

test("a long message folds until you ask for all of it", () => {
  const long = Array.from({ length: 12 }, (_, i) => `line ${i + 1}`).join("\n");
  renderTimeline([
    { kind: "user", id: "u1", entry: 1, text: long, images: [], files: [] },
    { kind: "user", id: "u2", entry: 2, text: "short", images: [], files: [] },
  ]);
  const body = screen.getByText(/line 12/).closest("[data-find-text]");
  expect(body).toHaveClass("max-h-44", "overflow-hidden");
  const toggle = screen.getByRole("button", { name: "Show full message" });
  expect(screen.getAllByRole("button", { name: /Show full message|Show less/ })).toHaveLength(1);
  fireEvent.click(toggle);
  expect(body).not.toHaveClass("max-h-44");
  expect(toggle).toHaveTextContent("Show less");
  expect(toggle).toHaveAttribute("aria-expanded", "true");
});

test("attached images open in a gallery, and files download", async () => {
  const createObjectURL = vi.fn((_blob: Blob) => "blob:notes");
  vi.stubGlobal(
    "URL",
    class extends URL {
      static createObjectURL = createObjectURL;
      static revokeObjectURL = vi.fn();
    },
  );
  const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});
  renderTimeline([
    {
      kind: "user",
      id: "u",
      entry: 1,
      text: "",
      images: ["data:image/png;base64,AA", "data:image/png;base64,BB"],
      files: [{ name: "notes.md", text: "# notes\n" }],
    },
  ]);
  fireEvent.click(screen.getByRole("button", { name: "Preview Image 2" }));
  const dialog = await screen.findByRole("dialog");
  expect(within(dialog).getByText("Image 2 (2/2)")).toBeInTheDocument();
  fireEvent.keyDown(within(dialog).getByRole("region", { name: "Image 2, zoomable image" }), { key: "ArrowRight" });
  expect(within(dialog).getByText("Image 1 (1/2)")).toBeInTheDocument();
  fireEvent.click(within(dialog).getByRole("button", { name: "Previous media" }));
  expect(within(dialog).getByText("Image 2 (2/2)")).toBeInTheDocument();
  fireEvent.click(within(dialog).getByRole("button", { name: "Close image preview" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());

  fireEvent.click(screen.getByRole("button", { name: "Download notes.md" }));
  expect(click).toHaveBeenCalled();
  expect(await createObjectURL.mock.calls[0][0].text()).toBe("# notes\n");
  click.mockRestore();
});

test("images sit above the bubble, several as one collage; files without words are cards that preview", async () => {
  const { container } = renderTimeline([
    { kind: "user", id: "u1", entry: 1, text: "look", images: ["data:image/png;base64,AA", "data:image/png;base64,BB", "data:image/png;base64,CC"], files: [] },
    { kind: "user", id: "u2", entry: 2, text: "", images: [], files: [{ name: "notes.md", text: "# notes\n" }] },
  ]);
  const collage = screen.getByRole("button", { name: "Preview Image 1" }).closest(".grid")!;
  expect(collage).toHaveClass("grid-cols-[3fr_2fr]");
  // The collage comes before the bubble with the words, not inside it.
  const bubble = screen.getByText("look").closest(".bg-message")!;
  expect(bubble.contains(collage)).toBe(false);
  expect(collage.compareDocumentPosition(bubble) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  expect(container.querySelector(".bg-message .grid")).toBeNull();

  expect(screen.getByText("MD · 8 B")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Preview notes.md" }));
  const dialog = await screen.findByRole("dialog");
  expect(within(dialog).getByText("notes.md")).toBeInTheDocument();
  expect(await within(dialog).findByText(/# notes/)).toBeInTheDocument();
});

test("an answer with no text says so, with nothing to copy", () => {
  renderTimeline([
    { kind: "text", id: "a", entry: 2, text: "", streaming: false },
    { kind: "text", id: "b", entry: 3, text: "", streaming: true },
  ]);
  expect(screen.getAllByText("(empty response)")).toHaveLength(1);
  expect(screen.queryByRole("button", { name: "Copy" })).not.toBeInTheDocument();
});

test("copying a message says \"Copied!\" at the button, for a moment", async () => {
  const writeText = vi.fn(async () => {});
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
  render(
    <ToastProvider>
      <TooltipProvider delay={0}>
        <Timeline rows={[{ kind: "text", id: "a", entry: 2, text: "Fixed it.", streaming: false }]} pending={[]} />
      </TooltipProvider>
    </ToastProvider>,
  );
  fireEvent.click(screen.getByRole("button", { name: "Copy" }));
  expect(writeText).toHaveBeenCalledWith("Fixed it.");
  expect(await screen.findByText("Copied!")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Copied" })).toBeInTheDocument();
  await waitFor(() => expect(screen.getByRole("button", { name: "Copy" })).toBeInTheDocument(), { timeout: 2000 });
});

test("work rows open from the keyboard, and their own buttons keep their keys", () => {
  const openDiff = vi.fn();
  renderTimeline(
    [
      {
        kind: "work",
        id: "w",
        entry: 2,
        live: false,
        entries: [{ kind: "tool", id: "t", entry: 2, call }],
      },
    ],
    { openDiff },
  );
  const row = screen.getByRole("button", { name: "pnpm test" });
  expect(row).toHaveAttribute("tabindex", "0");
  expect(row).toHaveAttribute("aria-expanded", "false");
  fireEvent.keyDown(row, { key: "Enter" });
  expect(row).toHaveAttribute("aria-expanded", "true");
  expect(screen.getByText("1 failed")).toBeInTheDocument();
  fireEvent.keyDown(row, { key: " " });
  expect(row).toHaveAttribute("aria-expanded", "false");

  fireEvent.keyDown(screen.getByRole("button", { name: "Diff" }), { key: "Enter" });
  expect(row).toHaveAttribute("aria-expanded", "false");
});

test("read back, it offers to scroll to the end; the composer pages it", () => {
  vi.useFakeTimers();
  try {
    const handle = createRef<TimelineHandle>();
    const { container } = renderTimeline([{ kind: "user", id: "u", entry: 1, text: "hi", images: [], files: [] }], { handle });
    const scroller = container.querySelector(".overflow-y-auto") as HTMLDivElement;
    Object.defineProperties(scroller, {
      scrollHeight: { value: 2000, configurable: true },
      clientHeight: { value: 500, configurable: true },
    });
    expect(screen.queryByRole("button", { name: "Scroll to end" })).not.toBeInTheDocument();

    scroller.scrollTop = 200;
    fireEvent.scroll(scroller);
    act(() => vi.advanceTimersByTime(20));
    fireEvent.click(screen.getByRole("button", { name: "Scroll to end" }));
    act(() => vi.advanceTimersByTime(1000));
    expect(scroller.scrollTop).toBe(1500);

    act(() => handle.current!.page("PageUp"));
    act(() => vi.advanceTimersByTime(300));
    expect(scroller.scrollTop).toBe(1036);
    act(() => handle.current!.page("PageDown"));
    act(() => vi.advanceTimersByTime(300));
    expect(scroller.scrollTop).toBe(1500);

    scroller.scrollTop = 1500;
    fireEvent.scroll(scroller);
    act(() => vi.advanceTimersByTime(20));
    expect(screen.queryByRole("button", { name: "Scroll to end" })).not.toBeInTheDocument();
  } finally {
    vi.useRealTimers();
  }
});

test("the minimap leaves the bottom before jumping, and new output keeps the selected turn in view", () => {
  vi.stubGlobal("matchMedia", () => ({ matches: true }));
  const rows: Row[] = [
    { kind: "user", id: "u1", entry: 1, text: "first", images: [], files: [] },
    { kind: "text", id: "a1", entry: 2, text: "answer", streaming: false },
    { kind: "user", id: "u2", entry: 3, text: "last", images: [], files: [] },
  ];
  const { container, rerender } = renderTimeline(rows);
  const scroller = container.querySelector(".overflow-y-auto") as HTMLDivElement;
  Object.defineProperties(scroller, { scrollHeight: { value: 2000, configurable: true }, clientHeight: { value: 500, configurable: true } });
  const rect = (top: number) => ({ top, bottom: top + 100, left: 0, right: 0, width: 0, height: 100, x: 0, y: top, toJSON: () => ({}) });
  vi.spyOn(scroller, "getBoundingClientRect").mockReturnValue(rect(0));
  vi.spyOn(container.querySelector('[data-row-id="u1"]')!, "getBoundingClientRect").mockImplementation(() => rect(100 - scroller.scrollTop));
  scroller.scrollTop = 1500;
  fireEvent.scroll(scroller);
  expect(screen.getByRole("button", { name: "Next turn" })).toBeDisabled();
  expect(screen.getByTestId("timeline-minimap").querySelectorAll("[data-in-view=true]")).toHaveLength(1);

  fireEvent.click(screen.getByRole("button", { name: /Jump to message/ }), { clientY: 0 });
  expect(scroller.scrollTop).toBe(76);
  // A new render can arrive before the browser emits the first smooth-scroll event.
  rerender(<TooltipProvider><Timeline rows={[...rows, { kind: "text", id: "a2", entry: 4, text: "new output", streaming: true }]} pending={[]} /></TooltipProvider>);
  expect(scroller.scrollTop).toBe(76);
});

test("reading upward near the bottom stays put when output arrives during a smooth jump", () => {
  const rows: Row[] = [{ kind: "user", id: "u", entry: 1, text: "first", images: [], files: [] }];
  const { container, rerender } = renderTimeline(rows);
  const scroller = container.querySelector(".overflow-y-auto") as HTMLDivElement;
  Object.defineProperties(scroller, { scrollHeight: { value: 2000, configurable: true }, clientHeight: { value: 500, configurable: true } });
  scroller.scrollTop = 1500;
  fireEvent.scroll(scroller);
  scroller.scrollTop = 1492;
  fireEvent.scroll(scroller);
  rerender(<TooltipProvider><Timeline rows={[...rows, { kind: "text", id: "a", entry: 2, text: "new output", streaming: true }]} pending={[]} /></TooltipProvider>);
  expect(scroller.scrollTop).toBe(1492);
});

test("wheel scrolling over the minimap reaches the chat in pixels, lines and pages, and preserves pinch zoom", () => {
  vi.stubGlobal("matchMedia", () => ({ matches: true }));
  const { container } = renderTimeline([
    { kind: "user", id: "u1", entry: 1, text: "first", images: [], files: [] },
    { kind: "user", id: "u2", entry: 2, text: "last", images: [], files: [] },
  ]);
  const scroller = container.querySelector(".overflow-y-auto") as HTMLDivElement;
  Object.defineProperty(scroller, "clientHeight", { value: 500, configurable: true });
  const scrollBy = vi.fn();
  scroller.scrollBy = scrollBy;
  const marker = screen.getByRole("button", { name: /Jump to message/ });
  expect(fireEvent.wheel(marker, { deltaY: -120 })).toBe(false);
  expect(scrollBy).toHaveBeenLastCalledWith({ top: -120, behavior: "instant" });
  fireEvent.wheel(marker, { deltaY: 3, deltaMode: 1 });
  expect(scrollBy).toHaveBeenLastCalledWith({ top: 48, behavior: "instant" });
  fireEvent.wheel(marker, { deltaY: 1, deltaMode: 2 });
  expect(scrollBy).toHaveBeenLastCalledWith({ top: 500, behavior: "instant" });
  expect(fireEvent.wheel(marker, { deltaY: 120, ctrlKey: true })).toBe(true);
  expect(fireEvent.wheel(marker, { deltaX: 120, deltaY: 0 })).toBe(true);
  expect(scrollBy).toHaveBeenCalledTimes(3);
});

test("an answer refused for a usage limit is a warning saying when to retry, not a failure", () => {
  renderTimeline([{ kind: "text", id: "a", entry: 2, text: "", streaming: false, error: 'limit reached on "work", resets at 2026-11-11T15:00:00Z' }]);
  expect(screen.getByRole("alert")).toHaveTextContent(/^Usage limit reached\. Retry after .+\(.+\)\.$/);
  expect(screen.queryByText("The model call failed")).not.toBeInTheDocument();
});

test("a thread you read back in opens where you left it; one left at its end opens at its end", () => {
  const rows: Row[] = [
    { kind: "user", id: "u1", entry: 1, text: "hi", images: [], files: [] },
    { kind: "text", id: "a1", entry: 2, text: "hello", streaming: false },
    { kind: "user", id: "u2", entry: 3, text: "more", images: [], files: [] },
  ];
  // Rows a hundred pixels each, under a view at the top of the page.
  const rect = vi.spyOn(Element.prototype, "getBoundingClientRect").mockImplementation(function (this: Element) {
    const id = this.getAttribute("data-row-id");
    const scroller = this.closest(".overflow-y-auto") as HTMLElement | null;
    const top = id ? rows.findIndex((r) => r.id === id) * 100 - (scroller?.scrollTop ?? 0) : 0;
    return { top, bottom: top + 100, left: 0, right: 0, width: 0, height: 100, x: 0, y: top, toJSON: () => ({}) };
  });
  const scrollerOf = (c: HTMLElement) => {
    const el = c.querySelector(".overflow-y-auto") as HTMLDivElement;
    Object.defineProperties(el, { scrollHeight: { value: 2000, configurable: true }, clientHeight: { value: 500, configurable: true } });
    return el;
  };
  const first = renderTimeline(rows, { positionKey: "read-back" });
  const el = scrollerOf(first.container);
  el.scrollTop = 150;
  fireEvent.scroll(el);
  first.unmount();
  const again = renderTimeline(rows, { positionKey: "read-back" });
  expect((again.container.querySelector(".overflow-y-auto") as HTMLDivElement).scrollTop).toBe(150);
  again.unmount();
  rect.mockRestore();

  const end = renderTimeline(rows, { positionKey: "at-end" });
  const atEnd = scrollerOf(end.container);
  atEnd.scrollTop = 1500;
  fireEvent.scroll(atEnd);
  end.unmount();
  const back = renderTimeline(rows, { positionKey: "at-end" });
  expect(screen.queryByRole("button", { name: "Scroll to end" })).not.toBeInTheDocument();
  back.unmount();
});

test("the scroll-to-end pill says what waits at the end", async () => {
  const { container } = renderTimeline([{ kind: "user", id: "u", entry: 1, text: "hi", images: [], files: [] }], { endSummary: "2 queued" });
  const scroller = container.querySelector(".overflow-y-auto") as HTMLDivElement;
  Object.defineProperties(scroller, { scrollHeight: { value: 2000, configurable: true }, clientHeight: { value: 500, configurable: true } });
  scroller.scrollTop = 200;
  fireEvent.scroll(scroller);
  expect(await screen.findByRole("button", { name: "Scroll to end, 2 queued" })).toHaveTextContent("Scroll to end· 2 queued");
});

function FindIn({ rows, query, index = 0 }: { rows: Row[]; query: string; index?: number }) {
  const [count, setCount] = useState(0);
  return (
    <TooltipProvider delay={0}>
      <output aria-label="matches">{count}</output>
      <Timeline rows={rows} pending={[]} find={{ query, index, onCount: setCount }} />
    </TooltipProvider>
  );
}

test("find counts matches in folded turns too, and opens the fold the match shown is in", () => {
  const turn: Row[] = [
    { kind: "user", id: "u", entry: 1, text: "fix it", images: [], files: [], at: 1_000 },
    { kind: "text", id: "a1", entry: 2, text: "Looking at the **flaky** test", streaming: false, at: 2_000 },
    { kind: "work", id: "w", entry: 3, live: false, entries: [{ kind: "tool", id: "t", entry: 3, call }] },
    { kind: "text", id: "a2", entry: 4, text: "Fixed the flaky test.", streaming: false, at: 9_000 },
  ];
  const { rerender } = render(<FindIn rows={turn} query="" />);
  const fold = screen.getByRole("button", { name: "Worked for 8.0s" });
  expect(fold).toHaveAttribute("aria-expanded", "false");
  expect(screen.queryByText(/Looking at the/)).not.toBeInTheDocument();

  // The match in the last answer leaves the fold be; the one folded away opens it.
  rerender(<FindIn rows={turn} query="FLAKY" index={1} />);
  expect(screen.getByRole("status", { name: "matches" })).toHaveTextContent("2");
  expect(fold).toHaveAttribute("aria-expanded", "false");
  rerender(<FindIn rows={turn} query="FLAKY" index={0} />);
  expect(fold).toHaveAttribute("aria-expanded", "true");
  expect(screen.getByText(/Looking at the/)).toBeVisible();
  // Commands aren't searched, as in T3 Code.
  rerender(<FindIn rows={turn} query="pnpm" />);
  expect(screen.getByRole("status", { name: "matches" })).toHaveTextContent("0");
});

test("find opens a folded message to show a match in it", () => {
  const long = Array.from({ length: 12 }, (_, i) => `line ${i + 1}`).join("\n");
  const rows: Row[] = [{ kind: "user", id: "u1", entry: 1, text: long, images: [], files: [] }];
  const { rerender } = render(<FindIn rows={rows} query="" />);
  expect(screen.getByRole("button", { name: "Show full message" })).toBeInTheDocument();
  rerender(<FindIn rows={rows} query="line 12" />);
  expect(screen.getByRole("button", { name: "Show less" })).toBeInTheDocument();
});

test("your message shows the context it carries as chips, each opening to what it holds, and its mentions as files", async () => {
  useUi.setState({ inspector: { tab: "files", machine: "m1" } });
  const text = "Why?\n\nsrc/auth.ts lines 3-4:\n```ts\nconst a = 1;\nconst b = 2;\n```\nThese two\n\n> Assistant quote:\n> Use a map.\n\nSee [auth.ts](src/auth.ts) too";
  renderTimeline([{ kind: "user", id: "u", entry: 1, text, images: [], files: [], at: 1 }]);
  expect(screen.queryByText(/```/)).not.toBeInTheDocument();
  expect(screen.getByText(/These two/)).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Lines, auth.ts L3-4. Show details" }));
  expect(await screen.findByText("src/auth.ts")).toBeInTheDocument();
  expect(screen.getByText("Lines 3 to 4")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Assistant quote, Use a map.. Show details" })).toBeInTheDocument();

  fireEvent.click(screen.getByRole("button", { name: "Open src/auth.ts" }));
  expect(useUi.getState().inspector.tab).toBe("file:m1:src/auth.ts");
  // Copying it copies what was sent.
  const writeText = vi.fn(async () => {});
  vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
  fireEvent.click(screen.getByRole("button", { name: "Copy" }));
  expect(writeText).toHaveBeenCalledWith(text);
});

test("a message that steered the running work is labelled, saying how", async () => {
  renderTimeline([
    { kind: "user", id: "u1", entry: 1, text: "build", images: [], files: [] },
    { kind: "text", id: "a", entry: 2, text: "on it", streaming: false },
    { kind: "user", id: "u2", entry: 3, text: "and test", images: [], files: [], steer: "promoted" },
  ]);
  expect(screen.getAllByText("Steer")).toHaveLength(1);
  await userEvent.hover(screen.getByText("Steer"));
  expect(await screen.findByText("Originally queued, then promoted to steer the active turn")).toBeInTheDocument();
});

test("back-to-back steers sit together as a burst, labelled once, with tight corners between", () => {
  const { container } = renderTimeline([
    { kind: "user", id: "u1", entry: 1, text: "and lint", images: [], files: [], steer: "steer", groupedWithNext: true },
    { kind: "user", id: "u2", entry: 2, text: "and test", images: [], files: [], steer: "steer", groupedWithPrevious: true, continuesSteer: true },
  ]);
  expect(screen.getAllByText("Steer")).toHaveLength(1);
  const bubbles = [...container.querySelectorAll(".bg-message")];
  expect(bubbles[0]).toHaveClass("rounded-br-md");
  expect(bubbles[1]).toHaveClass("rounded-tr-md");
  expect(screen.getAllByRole("button", { name: "Copy" })).toHaveLength(2);
});

test("your message's prompt link copies, when it has one", async () => {
  const writeText = vi.fn(async () => {});
  vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
  renderTimeline([{ kind: "user", id: "u", entry: 1, text: "Fix it", images: [], files: [] }], {
    promptLink: (text) => `https://a.dev/new?prompt=${encodeURIComponent(text)}`,
  });
  fireEvent.click(screen.getByRole("button", { name: "Copy prompt link" }));
  await waitFor(() => expect(writeText).toHaveBeenCalledWith("https://a.dev/new?prompt=Fix%20it"));
});

test("your message is markdown: its lists, line breaks and emphasis show as such", () => {
  renderTimeline([{ kind: "user", id: "u", entry: 1, text: "first line\nsecond line\n\n- **one**\n- two", images: [], files: [], at: 1 }]);
  expect(within(screen.getByText("one").closest("ul")!).getAllByRole("listitem").map((li) => li.textContent)).toEqual(["one", "two"]);
  expect(screen.getByText("one").tagName).toBe("STRONG");
  expect(screen.getByText(/first line/).querySelector("br")).not.toBeNull();
});

test("links in answers: a thread here opens in place, a file opens at its line, its menu copies the path", async () => {
  useUi.setState({ inspector: { tab: "files", machine: "m1" } });
  renderTimeline([
    { kind: "text", id: "a", entry: 2, text: "See [Fix auth](/projects/p1/threads/t2), [src/a.ts:12](src/a.ts:12) and [docs](https://x.dev).", streaming: false, at: 2 },
  ]);
  expect(screen.getByRole("button", { name: "Thread Fix auth" })).toBeInTheDocument();
  expect(screen.getByRole("link", { name: "docs" })).toHaveAttribute("target", "_blank");
  const file = screen.getByRole("button", { name: "Open src/a.ts:12" });
  expect(file).toHaveTextContent("a.ts:12");
  fireEvent.click(file);
  expect(useUi.getState().inspector.tab).toBe("file:m1:src/a.ts");
  expect(useUi.getState().fileLine?.line).toBe(12);
  const writeText = vi.fn(async () => {});
  vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
  fireEvent.contextMenu(file);
  fireEvent.click(await screen.findByRole("menuitem", { name: "Copy path" }));
  expect(writeText).toHaveBeenCalledWith("src/a.ts");
});

test("text selected in an answer is cited into the thread's draft as a quote; not your own messages'", async () => {
  useUi.setState({ thread: "t1", drafts: { t1: "About this:" } });
  renderTimeline([
    { kind: "user", id: "u", entry: 1, text: "my words", images: [], files: [], at: 1 },
    { kind: "text", id: "a", entry: 2, text: "First line.\n\nSecond line.", streaming: false, at: 2 },
  ]);
  const select = (node: Node) => {
    const range = document.createRange();
    range.selectNodeContents(node);
    window.getSelection()!.removeAllRanges();
    window.getSelection()!.addRange(range);
    fireEvent.mouseUp(node, { button: 0, clientX: 40, clientY: 50 });
  };
  const cite = () => screen.queryByRole("button", { name: "Cite selection in composer" });

  select(screen.getByText("my words"));
  await act(() => new Promise((r) => setTimeout(r, 10)));
  expect(cite()).not.toBeInTheDocument();

  select(screen.getByText("Second line."));
  fireEvent.click(await screen.findByRole("button", { name: "Cite selection in composer" }));
  expect(useUi.getState().drafts.t1).toBe("About this:\n\n> Assistant quote (entry 2):\n> Second line.\n");
  expect(window.getSelection()!.isCollapsed).toBe(true);
  expect(cite()).not.toBeInTheDocument();

  // Escape dismisses it.
  select(screen.getByText("First line."));
  await screen.findByRole("button", { name: "Cite selection in composer" });
  fireEvent.keyDown(document, { key: "Escape" });
  expect(cite()).not.toBeInTheDocument();

  // With a comment: the quote, then what you said about it.
  select(screen.getByText("First line."));
  fireEvent.click(await screen.findByRole("button", { name: "Cite with a comment" }));
  const comment = screen.getByRole("textbox", { name: "Comment on selected text" });
  fireEvent.change(comment, { target: { value: "Why this order?" } });
  fireEvent.keyDown(comment, { key: "Enter" });
  expect(useUi.getState().drafts.t1).toBe("About this:\n\n> Assistant quote (entry 2):\n> Second line.\n\n> Assistant quote (entry 2):\n> First line.\n\nWhy this order?\n");
  expect(screen.queryByRole("textbox", { name: "Comment on selected text" })).not.toBeInTheDocument();
});

test("a quote in your message goes to the answer it's from", async () => {
  const scrollIntoView = vi.fn();
  Element.prototype.scrollIntoView = scrollIntoView;
  renderTimeline([
    { kind: "text", id: "a", entry: 2, text: "Use a map.", streaming: false, at: 2 },
    { kind: "user", id: "u", entry: 3, text: "> Assistant quote (entry 2):\n> Use a map.\n\nWhy?", images: [], files: [], at: 3 },
    { kind: "user", id: "v", entry: 4, text: "> Assistant quote (entry 9):\n> Gone.\n", images: [], files: [], at: 4 },
  ]);
  fireEvent.click(screen.getByRole("button", { name: "Assistant quote, Use a map.. Show details" }));
  fireEvent.click(await screen.findByRole("button", { name: "Go to source" }));
  expect(scrollIntoView).toHaveBeenCalledWith({ block: "center", behavior: "smooth" });
  expect(scrollIntoView.mock.contexts[0]).toHaveAttribute("data-assistant-text", "2");
  expect((scrollIntoView.mock.contexts[0] as Element).classList).toContain("citation-source-flash");
  fireEvent.click(screen.getByRole("button", { name: "Assistant quote, Gone.. Show details" }));
  expect(await screen.findByRole("button", { name: "Source not loaded" })).toBeDisabled();
});

test("a running command shows its latest line of output and how long it's run, so slow isn't mistaken for stuck", () => {
  const running: ToolCall = {
    callId: "c9",
    name: "bash",
    args: { machine: "go-dev", command: "nix profile add nixpkgs#go && go version" },
    at: Date.now() - 65_000,
    live: { status: "running", output: "unpacking 'github:NixOS/nixpkgs' into the Git cache...\r\ncopying path '/nix/store/abc-go-1.26' from 'https://cache.nixos.org'...\n" },
  };
  renderTimeline([{ kind: "work", id: "w", entry: 2, live: true, entries: [{ kind: "tool", id: "t", entry: 2, call: running }] }]);
  expect(screen.getByTestId("running-output")).toHaveTextContent("copying path '/nix/store/abc-go-1.26' from 'https://cache.nixos.org'...");
  expect(screen.getByTestId("running-for")).toHaveTextContent(/^Running · 1m 5s$/);
});

test("a call that just started shows no timer yet, and none once it's done", () => {
  const call: ToolCall = { callId: "c", name: "bash", args: { command: "ls" }, at: Date.now(), live: { status: "running", output: "a\n" } };
  const { unmount } = renderTimeline([{ kind: "work", id: "w", entry: 2, live: true, entries: [{ kind: "tool", id: "t", entry: 2, call }] }]);
  expect(screen.queryByTestId("running-for")).not.toBeInTheDocument();
  unmount();
  const done = { ...call, at: Date.now() - 60_000, result: { entry: 3, isError: false, text: "a" } };
  renderTimeline([{ kind: "work", id: "w", entry: 2, live: true, entries: [{ kind: "tool", id: "t", entry: 2, call: done }] }]);
  expect(screen.queryByTestId("running-for")).not.toBeInTheDocument();
});
