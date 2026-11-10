import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { useDrafts } from "@/lib/drafts";
import { useUi } from "@/lib/store";
import { Composer } from "./composer";

beforeEach(() => {
  useUi.setState({ drafts: {} });
  useDrafts.setState({ files: {} });
});

function composer(props: Partial<Parameters<typeof Composer>[0]> = {}) {
  const onSend = vi.fn(async () => {});
  render(<Composer draftKey="t1" onSend={onSend} {...props} />);
  return { onSend, input: screen.getByLabelText("Message") as HTMLTextAreaElement };
}

test("↑ and ↓ recall the prompts you sent", () => {
  const { input } = composer({ history: ["first", "second"] });
  fireEvent.keyDown(input, { key: "ArrowUp" });
  expect(input.value).toBe("second");
  fireEvent.keyDown(input, { key: "ArrowUp" });
  expect(input.value).toBe("first");
  fireEvent.keyDown(input, { key: "ArrowDown" });
  expect(input.value).toBe("second");
  fireEvent.keyDown(input, { key: "ArrowDown" });
  expect(input.value).toBe("");
});

test("Shift+Enter continues a list and Tab indents it; Enter still sends", async () => {
  useUi.getState().setDraft("t1", "- one");
  const { input, onSend } = composer();
  input.setSelectionRange(5, 5);
  fireEvent.keyDown(input, { key: "Enter", shiftKey: true });
  expect(input.value).toBe("- one\n- ");
  expect(input.selectionStart).toBe(8);
  fireEvent.keyDown(input, { key: "Tab" });
  expect(input.value).toBe("- one\n  - ");
  expect(input.selectionStart).toBe(10);
  fireEvent.keyDown(input, { key: "Enter" });
  expect(onSend).toHaveBeenCalledWith(expect.objectContaining({ text: "- one\n  -" }));
});

test("a draft keeps its files while you're on another thread", async () => {
  const { input } = composer();
  const file = new File(["hello"], "notes.txt", { type: "text/plain" });
  fireEvent.paste(input, { clipboardData: { files: [file], getData: () => "" } });
  expect(await screen.findByText("notes.txt")).toBeTruthy();
  cleanup();
  render(<Composer draftKey="t2" onSend={vi.fn()} />);
  expect(screen.queryByText("notes.txt")).toBeNull();
  cleanup();
  render(<Composer draftKey="t1" onSend={vi.fn()} />);
  expect(screen.getByText("notes.txt")).toBeTruthy();
  expect(useDrafts.getState().files.t1).toEqual([{ name: "notes.txt", media_type: "text/plain", data: btoa("hello") }]);
});

test("↑ leaves a draft of yours alone", () => {
  useUi.getState().setDraft("t1", "my draft");
  const { input } = composer({ history: ["first"] });
  input.setSelectionRange(0, 0);
  fireEvent.keyDown(input, { key: "ArrowUp" });
  expect(input.value).toBe("my draft");
});
