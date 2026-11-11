import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, within } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { machineDiffQuery } from "@/api/queries";
import type { ToolCall } from "@/lib/entries";
import { TooltipProvider } from "../ui/tooltip";
import { jsonText, ToolDetails } from "./tool-details";

const show = (call: ToolCall, extra: Partial<Parameters<typeof ToolDetails>[0]> = {}, qc = new QueryClient()) =>
  render(
    <QueryClientProvider client={qc}>
      <TooltipProvider delay={0}>
        <ToolDetails call={call} running={false} {...extra} />
      </TooltipProvider>
    </QueryClientProvider>,
  );

test("JSON is pretty-printed: one value, or several", () => {
  expect(jsonText('{"a":1}')).toBe('{\n  "a": 1\n}');
  expect(jsonText('{"a":1}\n{"b":2}')).toBe('{\n  "a": 1\n}\n\n{\n  "b": 2\n}');
  expect(jsonText("1 failed")).toBeNull();
  expect(jsonText("{ not json")).toBeNull();
});

test("a call shows its arguments a line each, JSON output pretty, and its links", () => {
  show({
    callId: "c",
    name: "mcp__search__query",
    args: { q: "flaky auth", filters: { lang: "ts" } },
    result: { entry: 2, isError: false, text: "See https://x.dev/a. and https://x.dev/b" },
  });
  expect(screen.getByText("q")).toBeInTheDocument();
  expect(screen.getByText("flaky auth")).toBeInTheDocument();
  expect(screen.getByText(/"lang": "ts"/)).toBeInTheDocument();
  expect(screen.getByRole("link", { name: "https://x.dev/a" })).toHaveAttribute("href", "https://x.dev/a");
  expect(screen.getByRole("link", { name: "https://x.dev/b" })).toHaveAttribute("target", "_blank");

  show({ callId: "d", name: "machine_list", args: {}, result: { entry: 3, isError: false, text: '[{"name":"box"}]' } });
  expect(screen.getByText(/"name": "box"/)).toBeInTheDocument();
});

test("a command shows after a prompt, without its machine; images it returned open full size", async () => {
  show({
    callId: "c",
    name: "bash",
    args: { machine: "box", command: "make shot", commit: false },
    result: { entry: 2, isError: false, text: "done", images: ["data:image/png;base64,AA"] },
  });
  expect(screen.getByText("make shot")).toBeInTheDocument();
  expect(screen.queryByText("box")).not.toBeInTheDocument();
  expect(screen.getByText("commit")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Preview Output image 1" }));
  expect(within(await screen.findByRole("dialog")).getByText(/Output image 1/)).toBeInTheDocument();
});

test("a committing command lists the files it changed, each opening the diff there", async () => {
  const qc = new QueryClient();
  qc.setQueryData(machineDiffQuery("m1", "s0", "s1").queryKey, {
    from: "s0",
    to: "s1",
    changes: [{ path: "src/auth.ts", kind: "file", change: "modified", content: true }],
    diff: ["--- a/src/auth.ts", "+++ b/src/auth.ts", "@@ -1 +1,2 @@", "-a", "+b", "+c"].join("\n"),
  });
  const onOpenChange = vi.fn();
  const change = { machine: "m1", name: "box", from: "s0", to: "s1" };
  show({ callId: "c", name: "bash", args: { machine: "box", command: "fix" }, result: { entry: 2, isError: false, text: "ok" } }, { change, onOpenChange }, qc);
  expect(await screen.findByText("1 changed file")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "src/auth.ts" }));
  expect(onOpenChange).toHaveBeenCalledWith(change, "src/auth.ts");
  fireEvent.click(screen.getByRole("button", { name: "Open diff" }));
  expect(onOpenChange).toHaveBeenLastCalledWith(change, "src/auth.ts");
});
