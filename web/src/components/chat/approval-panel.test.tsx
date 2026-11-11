import { act, render, screen } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import type { Approval } from "@/api/types";
import { reportComposer, TYPING_IDLE_MS } from "@/lib/typing-guard";
import { ApprovalPanel } from "./approval-panel";

const approval: Approval = { id: "a1", tool: "bash", summary: "box$ git push", args: {}, status: "pending", requested_at: 0 };

test("an approval that arrives while you type waits until you pause", () => {
  vi.useFakeTimers();
  try {
    const { rerender } = render(<ApprovalPanel pending={[]} decide={() => {}} />);
    act(() => {
      reportComposer({ type: "focus" });
      reportComposer({ type: "type", now: Date.now() });
    });
    rerender(<ApprovalPanel pending={[approval]} decide={() => {}} />);
    expect(screen.queryByText("box$ git push")).not.toBeInTheDocument();
    act(() => vi.advanceTimersByTime(TYPING_IDLE_MS));
    expect(screen.getByText("box$ git push")).toBeInTheDocument();
  } finally {
    act(() => reportComposer({ type: "blur" }));
    vi.useRealTimers();
  }
});
