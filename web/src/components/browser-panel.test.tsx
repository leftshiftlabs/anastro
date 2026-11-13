import { fireEvent, render, screen } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { machine } from "@/test/fake-api";
import { BrowserPanel } from "./browser-panel";

const remote = vi.hoisted(() => ({ touch: vi.fn(), mouse: vi.fn(), key: vi.fn(), insertText: vi.fn() }));
vi.mock("@/lib/browser-view", async (original) => ({
  ...await original<typeof import("@/lib/browser-view")>(),
  BrowserView: class {
    page = { width: 300, height: 500 };
    touch = remote.touch;
    mouse = remote.mouse;
    key = remote.key;
    insertText = remote.insertText;
    constructor(_: string, on: { state(s: unknown): void }) {
      on.state({ status: "open", url: "https://example.com", loading: false, canGoBack: false, canGoForward: false });
    }
    resize() {}
    dispose() {}
  },
}));

function browser() {
  vi.clearAllMocks();
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {}, removeEventListener() {} }));
  vi.stubGlobal("PointerEvent", class extends MouseEvent {
    pointerId: number;
    pointerType: string;
    constructor(type: string, init: PointerEventInit) {
      super(type, init);
      this.pointerId = init.pointerId ?? 0;
      this.pointerType = init.pointerType ?? "mouse";
    }
  });
  const view = render(<BrowserPanel machine={machine()} />);
  const canvas = view.container.querySelector("canvas")!;
  canvas.getBoundingClientRect = () => ({ x: 10, y: 20, left: 10, top: 20, width: 300, height: 500, right: 310, bottom: 520, toJSON() {} });
  canvas.setPointerCapture = vi.fn();
  return { canvas, input: screen.getByRole("textbox", { name: "Type into the page" }) as HTMLTextAreaElement };
}

test("touch drags scroll the remote page without mouse clicks or opening the keyboard", () => {
  const { canvas, input } = browser();
  expect(fireEvent.pointerDown(canvas, { pointerId: 1, pointerType: "touch", clientX: 110, clientY: 270 })).toBe(false);
  fireEvent.pointerMove(canvas, { pointerId: 1, pointerType: "touch", clientX: 110, clientY: 170 });
  fireEvent.pointerUp(canvas, { pointerId: 1, pointerType: "touch" });
  expect(remote.touch.mock.calls).toEqual([
    ["touchStart", [{ id: 1, x: 100, y: 250 }]],
    ["touchMove", [{ id: 1, x: 100, y: 150 }]],
    ["touchEnd", []],
  ]);
  expect(remote.mouse).not.toHaveBeenCalled();
  expect(input).not.toHaveFocus();
});

test("a cancelled remote-page gesture releases all touches", () => {
  const { canvas } = browser();
  fireEvent.pointerDown(canvas, { pointerId: 1, pointerType: "touch", clientX: 110, clientY: 270 });
  fireEvent.lostPointerCapture(canvas, { pointerId: 1, pointerType: "touch" });
  fireEvent.pointerUp(canvas, { pointerId: 1, pointerType: "touch" });
  expect(remote.touch).toHaveBeenLastCalledWith("touchCancel", []);
  expect(remote.touch).toHaveBeenCalledTimes(2);
});

test("the page keyboard forwards software-keyboard text, deletion and Return", () => {
  const { input } = browser();
  fireEvent.click(screen.getByRole("button", { name: "Toggle page keyboard" }));
  expect(input).toHaveFocus();
  fireEvent.keyDown(input, { key: "Unidentified", keyCode: 229 });
  expect(remote.key).not.toHaveBeenCalled();
  fireEvent.input(input, { target: { value: "hello 👋" }, inputType: "insertText" });
  expect(remote.insertText).toHaveBeenCalledExactlyOnceWith("hello 👋");
  expect(input.value).toBe("");
  fireEvent(input, new InputEvent("beforeinput", { bubbles: true, cancelable: true, inputType: "deleteContentBackward" }));
  expect(remote.key).toHaveBeenCalledWith("keyDown", expect.objectContaining({ key: "Backspace" }));
  fireEvent(input, new InputEvent("beforeinput", { bubbles: true, cancelable: true, inputType: "insertLineBreak" }));
  expect(remote.key).toHaveBeenCalledWith("keyDown", expect.objectContaining({ key: "Enter" }));
  fireEvent.click(screen.getByRole("button", { name: "Toggle page keyboard" }));
  expect(input).not.toHaveFocus();
});
