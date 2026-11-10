import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { PASTE_AS_FILE_BYTES } from "@/lib/composer";
import { useDrafts } from "@/lib/drafts";
import { useUi } from "@/lib/store";
import { ChatDropZone, Composer } from "./composer";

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

test("files dropped anywhere on the chat go in the draft", async () => {
  render(
    <ChatDropZone draftKey="t1">
      <p>timeline</p>
      <Composer draftKey="t1" onSend={vi.fn()} />
    </ChatDropZone>,
  );
  const file = new File(["png"], "shot.png", { type: "image/png" });
  const dataTransfer = { types: ["Files"], files: [file], dropEffect: "none" };
  fireEvent.dragEnter(screen.getByText("timeline"), { dataTransfer });
  expect(screen.getByRole("status").textContent).toBe("Drop files to attach");
  fireEvent.drop(screen.getByText("timeline"), { dataTransfer });
  expect(screen.queryByRole("status")).toBeNull();
  expect(await screen.findByAltText("shot.png")).toBeTruthy();
});

test("a long paste goes in as a file, unless pasted as text", async () => {
  const { input } = composer();
  const long = "x".repeat(PASTE_AS_FILE_BYTES);
  fireEvent.paste(input, { clipboardData: { files: [], getData: () => long } });
  expect(await screen.findByText("pasted-text.txt")).toBeTruthy();

  // Ctrl+Shift+V off a Mac: the paste that follows goes into the text.
  fireEvent.keyDown(input, { key: "V", shiftKey: true, ctrlKey: true });
  expect(fireEvent.paste(input, { clipboardData: { files: [], getData: () => long } })).toBe(true);
  expect(useDrafts.getState().files.t1).toHaveLength(1);
  // Only that one.
  expect(fireEvent.paste(input, { clipboardData: { files: [], getData: () => long } })).toBe(false);
  expect(await screen.findByText("pasted-text-2.txt")).toBeTruthy();
});

test("↑ leaves a draft of yours alone", () => {
  useUi.getState().setDraft("t1", "my draft");
  const { input } = composer({ history: ["first"] });
  input.setSelectionRange(0, 0);
  fireEvent.keyDown(input, { key: "ArrowUp" });
  expect(input.value).toBe("my draft");
});
