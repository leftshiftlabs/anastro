import { fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, test, vi } from "vitest";
import { fullStamp, stamp } from "@/lib/format";
import type { Row } from "@/lib/turns";
import { TooltipProvider } from "../ui/tooltip";
import { Timeline } from "./timeline";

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
  fireEvent.click(screen.getByRole("button", { name: /Ran a command/ }));
  expect(screen.getAllByText(stamp(t(3)))).toHaveLength(2);
  expect(screen.getByText(stamp(t(4)))).toBeInTheDocument();
  // A streaming answer has no time yet.
  expect(screen.queryByText(stamp(t(5)))).not.toBeInTheDocument();

  await userEvent.hover(screen.getByText(stamp(t(1))));
  expect(await screen.findByText(fullStamp(t(1)))).toBeInTheDocument();
});

test("a long message folds until you ask for all of it", () => {
  const long = Array.from({ length: 12 }, (_, i) => `line ${i + 1}`).join("\n");
  renderTimeline([
    { kind: "user", id: "u1", entry: 1, text: long, images: [], files: [] },
    { kind: "user", id: "u2", entry: 2, text: "short", images: [], files: [] },
  ]);
  const body = screen.getByText(/line 12/);
  expect(body).toHaveClass("max-h-44", "overflow-hidden");
  const toggle = screen.getByRole("button", { name: "Show full message" });
  expect(screen.getAllByRole("button", { name: /Show full message|Show less/ })).toHaveLength(1);
  fireEvent.click(toggle);
  expect(body).not.toHaveClass("max-h-44");
  expect(toggle).toHaveTextContent("Show less");
  expect(toggle).toHaveAttribute("aria-expanded", "true");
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
