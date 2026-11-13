import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { useUi } from "@/lib/store";
import { TooltipProvider } from "../ui/tooltip";
import { Markdown } from "./markdown";

vi.mock("./highlighted-code", () => ({ default: ({ code, wrap }: { code: string; wrap?: boolean }) => <pre data-wrapped={wrap ? "" : undefined}>{code}</pre> }));
const mermaid = vi.hoisted(() => ({ initialize: vi.fn(), render: vi.fn(async () => ({ svg: '<svg data-diagram="yes"></svg>' })) }));
vi.mock("mermaid", () => ({ default: mermaid }));

const show = (text: string, streaming = false) =>
  render(
    <TooltipProvider delay={0}>
      <Markdown text={text} streaming={streaming} />
    </TooltipProvider>,
  );

test("a code block wraps its lines when you ask, or from the start when Settings say", async () => {
  show("```ts\nconst a = 1;\n```");
  const code = await screen.findByText("const a = 1;", { selector: "pre:not([aria-hidden])" });
  expect(code).not.toHaveAttribute("data-wrapped");
  fireEvent.click(screen.getByRole("button", { name: "Wrap lines" }));
  expect(screen.getByText("const a = 1;", { selector: "pre:not([aria-hidden])" })).toHaveAttribute("data-wrapped");
  expect(screen.getByRole("button", { name: "Disable line wrap" })).toHaveAttribute("aria-pressed", "true");

  useUi.setState({ wordWrap: true });
  show("```ts\nconst b = 2;\n```");
  expect(await screen.findByText("const b = 2;", { selector: "pre:not([aria-hidden])" })).toHaveAttribute("data-wrapped");
});

test("a table copies as Markdown or CSV", async () => {
  const writeText = vi.fn(async () => {});
  vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
  show('| name | note |\n| --- | --- |\n| a | x, "y" |\n| b | z |');
  fireEvent.click(screen.getByRole("button", { name: "Copy table" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Copy as Markdown" }));
  expect(writeText).toHaveBeenLastCalledWith('| name | note |\n| --- | --- |\n| a | x, "y" |\n| b | z |');
  fireEvent.click(screen.getByRole("button", { name: /Copy table|Copied/ }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Copy as CSV" }));
  expect(writeText).toHaveBeenLastCalledWith('name,note\na,"x, ""y"""\nb,z');
});

test("a details block shows its summary, its markdown body once opened", () => {
  show("Before\n\n<details>\n<summary>Logs</summary>\n\n- **one**\n- two\n\n</details>\n\nAfter");
  const summary = screen.getByRole("button", { name: "Logs" });
  expect(summary).toHaveAttribute("aria-expanded", "false");
  fireEvent.click(summary);
  expect(screen.getByText("one").tagName).toBe("STRONG");
  expect(screen.getByText("After")).toBeInTheDocument();
});

test("math typesets only when it's turned on", async () => {
  show("Euler: $e^{i\\pi} + 1 = 0$");
  expect(screen.getByText(/\$e\^\{i\\pi\} \+ 1 = 0\$/)).toBeInTheDocument();
  act(() => useUi.getState().setMath(true));
  const formula = await screen.findByRole("group", { name: "Inline equation" });
  await waitFor(() => expect(formula.querySelector(".katex")).not.toBeNull());
});

test("math ignores a processor inherited from Object.prototype", async () => {
  Object.defineProperty(Object.prototype, "processor", { configurable: true, value: () => true });
  try {
    const { typeset } = await import("./math-typeset");
    expect(typeset(String.raw`\href{javascript:alert(1)}{click}`, false)).not.toContain("<a href=");
  } finally {
    Reflect.deleteProperty(Object.prototype, "processor");
  }
});

test("a Mermaid block is drawn once the answer is whole, its code a click away", async () => {
  const text = "```mermaid\ngraph TD; A-->B\n```";
  const { rerender } = show(text, true);
  expect(screen.queryByRole("img", { name: "Diagram" })).not.toBeInTheDocument();
  rerender(
    <TooltipProvider delay={0}>
      <Markdown text={text} />
    </TooltipProvider>,
  );
  const diagram = await screen.findByRole("img", { name: "Diagram" });
  expect(diagram.querySelector("[data-diagram]")).not.toBeNull();
  expect(mermaid.render).toHaveBeenCalledWith(expect.any(String), "graph TD; A-->B");
  fireEvent.click(screen.getByRole("button", { name: "Show code" }));
  expect(screen.getByText("graph TD; A-->B", { selector: "pre:not([aria-hidden])" })).toBeInTheDocument();
});

test("an image in an answer opens full size", async () => {
  show("![chart](https://x.dev/chart.png)");
  fireEvent.click(screen.getByRole("button", { name: "Preview chart" }));
  expect(within(await screen.findByRole("dialog")).getAllByRole("img", { name: "chart" }).length).toBeGreaterThan(0);
});
