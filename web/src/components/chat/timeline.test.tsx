import { fireEvent, render, screen } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import type { Row } from "@/lib/turns";
import { TooltipProvider } from "../ui/tooltip";
import { Timeline } from "./timeline";

function renderTimeline(rows: Row[], props: Partial<Parameters<typeof Timeline>[0]> = {}) {
  return render(
    <TooltipProvider>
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
