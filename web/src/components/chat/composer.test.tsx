import { fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { useUi } from "@/lib/store";
import { Composer } from "./composer";

beforeEach(() => {
  useUi.setState({ drafts: {} });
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

test("↑ leaves a draft of yours alone", () => {
  useUi.getState().setDraft("t1", "my draft");
  const { input } = composer({ history: ["first"] });
  input.setSelectionRange(0, 0);
  fireEvent.keyDown(input, { key: "ArrowUp" });
  expect(input.value).toBe("my draft");
});
