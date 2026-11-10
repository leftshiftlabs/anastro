import { fireEvent, render, screen } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { Markdown, runnableCommand } from "./markdown";

// The highlighter is beside the point here.
vi.mock("./highlighted-code", () => ({ default: ({ code }: { code: string }) => <pre>{code}</pre> }));

test("a finished one-line shell block can run, as T3 Code allows", () => {
  expect(runnableCommand("bash", "pnpm test\n")).toBe("pnpm test");
  expect(runnableCommand("sh", "  ls -la  \n")).toBe("ls -la");
  expect(runnableCommand("ts", "pnpm test\n")).toBeNull();
  expect(runnableCommand(undefined, "pnpm test\n")).toBeNull();
  // Unfinished, several lines, continued, or hiding something.
  expect(runnableCommand("bash", "pnpm test")).toBeNull();
  expect(runnableCommand("bash", "cd web\npnpm test\n")).toBeNull();
  expect(runnableCommand("bash", "pnpm \\\n")).toBeNull();
  expect(runnableCommand("bash", "rm‮ -rf\n")).toBeNull();
});

test("shell blocks in an answer offer to run in the terminal, once finished", async () => {
  const onRun = vi.fn();
  const text = "Try:\n\n```bash\npnpm test\n```\n\n```ts\nconst a = 1;\n```";
  const { rerender } = render(<Markdown text={text} onRun={onRun} />);
  await screen.findByText("const a = 1;", { selector: "pre:not([aria-hidden])" });
  const run = screen.getAllByRole("button", { name: "Run in terminal" });
  expect(run).toHaveLength(1);
  fireEvent.click(run[0]);
  expect(onRun).toHaveBeenCalledWith("pnpm test");
  // Not while it streams, nor without anywhere to run.
  rerender(<Markdown text={text} onRun={onRun} streaming />);
  expect(screen.getAllByRole("button", { name: "Copy code" })).toHaveLength(2);
  expect(screen.queryByRole("button", { name: "Run in terminal" })).not.toBeInTheDocument();
  rerender(<Markdown text={text} />);
  expect(screen.queryByRole("button", { name: "Run in terminal" })).not.toBeInTheDocument();
});
