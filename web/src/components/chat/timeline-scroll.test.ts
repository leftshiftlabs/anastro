import { expect, test, vi } from "vitest";
import type { Row } from "@/lib/turns";
import { createTimelineScroll, type ScrollStatus } from "./timeline-scroll";

function fixture(positionKey?: string, count = 12) {
  vi.useFakeTimers();
  let resized = () => {};
  vi.stubGlobal("ResizeObserver", class {
    constructor(callback: () => void) { resized = callback; }
    observe() {}
    disconnect() {}
  });
  const view = document.createElement("div");
  const content = document.createElement("div");
  const spacer = document.createElement("div");
  view.append(content, spacer);
  document.body.append(view);
  let top = 0;
  let status: ScrollStatus;
  const rows: Row[] = [];
  const heights: number[] = [];
  const rect = (y: number, height: number) => ({ top: y, bottom: y + height, height, left: 0, right: 700, width: 700, x: 0, y, toJSON: () => ({}) });
  Object.defineProperties(view, {
    clientHeight: { get: () => 500 },
    scrollHeight: { get: () => Math.max(500, 56 + heights.reduce((sum, h) => sum + h, 0) + parseFloat(spacer.style.height || "0")) },
    scrollTop: { get: () => top, set: (value: number) => { top = Math.max(0, Math.min(value, view.scrollHeight - 500)); } },
  });
  view.getBoundingClientRect = () => rect(100, 500);
  content.getBoundingClientRect = () => rect(100 - top, 56 + heights.reduce((sum, h) => sum + h, 0));
  view.scrollBy = (options?: ScrollToOptions | number, y?: number) => {
    view.scrollTop += typeof options === "number" ? y ?? 0 : options?.top ?? 0;
    view.dispatchEvent(new Event("scroll"));
  };
  const append = (row: Row, height = 100) => {
    const index = rows.length;
    rows.push(row);
    heights.push(height);
    const el = document.createElement("div");
    el.dataset.rowId = row.id;
    el.getBoundingClientRect = () => rect(124 + heights.slice(0, index).reduce((sum, h) => sum + h, 0) - top, heights[index]!);
    content.append(el);
  };
  for (let i = 0; i < count; i++) append(i % 2 === 0
    ? { kind: "user", id: `u${i}`, entry: i, text: `message ${i}`, images: [], files: [] }
    : { kind: "text", id: `a${i}`, entry: i, text: `answer ${i}`, streaming: false });
  const controller = createTimelineScroll(view, content, spacer, (next) => { status = next; }, positionKey);
  controller.layout(rows);
  return {
    controller, view, content, spacer, rows, heights, append,
    status: () => status!,
    resize: () => resized(),
    tick: (ms = 1000) => vi.advanceTimersByTime(ms),
    scroll: (offset: number) => {
      view.scrollTop = offset;
      view.dispatchEvent(new Event("scroll"));
      vi.advanceTimersByTime(20);
    },
    [Symbol.dispose]: () => {
      controller.dispose();
      view.remove();
      vi.useRealTimers();
    },
  };
}

test("streaming follow eases toward the live end, handles later resizes, and stops scheduling when settled", () => {
  using f = fixture();
  const start = f.view.scrollTop;
  f.heights[11]! += 400;
  f.resize();
  expect(f.view.scrollTop).toBe(start);
  f.tick(32);
  expect(f.view.scrollTop).toBeGreaterThan(start);
  expect(f.view.scrollTop).toBeLessThan(start + 400);
  f.heights[11]! += 200;
  f.resize();
  f.tick();
  expect(f.view.scrollTop).toBe(start + 600);
  expect(f.status().following).toBe(true);
  expect(vi.getTimerCount()).toBe(0);
});

test("upward input cancels following before the first scroll, including inside the end band", () => {
  using f = fixture();
  const bottom = f.view.scrollTop;
  f.view.dispatchEvent(new WheelEvent("wheel", { deltaY: -8 }));
  f.scroll(bottom - 8);
  expect(f.status().following).toBe(false);
  f.heights[11]! += 200;
  f.resize();
  f.tick();
  expect(f.view.scrollTop).toBe(bottom - 8);
  f.controller.followEnd();
  f.tick(32);
  f.heights[11]! += 100;
  f.resize();
  f.tick();
  expect(f.view.scrollTop).toBe(f.view.scrollHeight - 500);
  expect(f.status().following).toBe(true);
});

test("a precise wheel movement survives a React layout before the browser's scroll event", () => {
  using f = fixture();
  const bottom = f.view.scrollTop;
  f.view.scrollBy = (options?: ScrollToOptions | number, y?: number) => {
    f.view.scrollTop += typeof options === "number" ? y ?? 0 : options?.top ?? 0;
  };
  f.controller.wheel(new WheelEvent("wheel", { deltaY: -8, cancelable: true }));
  f.controller.layout([...f.rows]);
  expect(f.view.scrollTop).toBe(bottom - 8);
  f.heights[11]! += 200;
  f.resize();
  f.tick();
  expect(f.view.scrollTop).toBe(bottom - 8);
});

test("returning to the end resumes following after reading history", () => {
  using f = fixture();
  f.view.dispatchEvent(new WheelEvent("wheel", { deltaY: -300 }));
  f.scroll(200);
  f.scroll(f.view.scrollHeight - 520);
  expect(f.status().following).toBe(true);
  f.heights[11]! += 100;
  f.resize();
  f.tick();
  expect(f.view.scrollTop).toBe(f.view.scrollHeight - 500);
});

test("loading earlier rows and resizing content above preserves the row being read", () => {
  using f = fixture();
  f.scroll(250);
  const node = f.content.querySelector<HTMLElement>('[data-row-id="u2"]')!;
  const before = node.getBoundingClientRect().top;
  f.heights[0]! += 300;
  f.resize();
  expect(node.getBoundingClientRect().top).toBe(before);
  expect(f.view.scrollTop).toBe(550);
  const earlier: Row = { kind: "user", id: "earlier", entry: -1, text: "earlier", images: [], files: [] };
  // Existing row offsets grow exactly as when a history page is prepended.
  f.heights[0]! += 500;
  f.controller.layout([earlier, ...f.rows]);
  expect(node.getBoundingClientRect().top).toBe(before);
});

test("a remembered history position settles again when late content changes height", () => {
  {
    using first = fixture("restore-resize");
    first.scroll(350);
  }
  using back = fixture("restore-resize");
  expect(back.view.scrollTop).toBe(350);
  back.heights[0]! += 250;
  back.resize();
  expect(back.view.scrollTop).toBe(600);
  expect(back.status().following).toBe(false);
});

test("a new turn and its streaming answer stay at the bottom without blank space below", () => {
  using f = fixture();
  f.controller.sent();
  f.append({ kind: "user", id: "new", entry: 20, text: "next", images: [], files: [], pending: true }, 80);
  f.controller.layout([...f.rows]);
  f.tick();
  const prompt = f.content.querySelector<HTMLElement>('[data-row-id="new"]')!;
  expect(f.view.scrollHeight).toBe(56 + 1200 + 80);
  expect(f.content.getBoundingClientRect().bottom).toBe(f.view.getBoundingClientRect().bottom);
  expect(prompt.getBoundingClientRect().top).toBeGreaterThan(f.view.getBoundingClientRect().top);
  f.append({ kind: "text", id: "reply", entry: 21, text: "short", streaming: true }, 100);
  f.controller.layout([...f.rows]);
  f.tick();
  expect(f.view.scrollHeight).toBe(56 + 1200 + 80 + 100);
  expect(f.content.getBoundingClientRect().bottom).toBe(f.view.getBoundingClientRect().bottom);
  expect(f.view.scrollTop).toBe(f.view.scrollHeight - 500);
  f.heights[f.heights.length - 1] = 800;
  f.resize();
  f.tick();
  expect(f.view.scrollTop).toBe(f.view.scrollHeight - 500);
});

test("sending from history returns to the bottom of the new message", () => {
  using f = fixture();
  f.scroll(200);
  f.controller.sent();
  f.append({ kind: "user", id: "new", entry: 20, text: "next", images: [], files: [] }, 80);
  f.controller.layout([...f.rows]);
  f.tick();
  expect(f.view.scrollHeight).toBe(56 + 1200 + 80);
  expect(f.view.scrollTop).toBe(f.view.scrollHeight - 500);
  expect(f.status().following).toBe(true);
});

test("the first message keeps its top anchor and consumes the space as its answer grows", () => {
  using empty = fixture(undefined, 0);
  empty.controller.sent();
  empty.append({ kind: "user", id: "first", entry: 1, text: "hello", images: [], files: [] }, 80);
  empty.controller.layout([...empty.rows]);
  empty.tick();
  expect(parseFloat(empty.spacer.style.height)).toBeGreaterThan(0);
  expect(empty.view.scrollHeight).toBe(500);
  expect(empty.view.scrollTop).toBe(0);
  expect(empty.content.querySelector('[data-row-id="first"]')!.getBoundingClientRect().top).toBe(124);
  empty.append({ kind: "text", id: "reply", entry: 2, text: "hello", streaming: true }, 100);
  empty.controller.layout([...empty.rows]);
  empty.tick();
  expect(empty.view.scrollHeight).toBe(500);
  expect(empty.view.scrollTop).toBe(0);
  empty.heights[1] = 800;
  empty.resize();
  empty.tick();
  expect(empty.spacer.style.height).toBe("0px");
  expect(empty.view.scrollTop).toBe(empty.view.scrollHeight - 500);
});

test("sending a second message removes the first message's remaining end space", () => {
  using f = fixture(undefined, 0);
  f.controller.sent();
  f.append({ kind: "user", id: "first", entry: 1, text: "hello", images: [], files: [] }, 80);
  f.controller.layout([...f.rows]);
  f.append({ kind: "text", id: "reply", entry: 2, text: "hello", streaming: false }, 100);
  f.controller.layout([...f.rows]);
  expect(parseFloat(f.spacer.style.height)).toBeGreaterThan(0);
  f.controller.sent();
  f.append({ kind: "user", id: "second", entry: 3, text: "next", images: [], files: [], pending: true }, 80);
  f.controller.layout([...f.rows]);
  f.tick();
  expect(f.spacer.style.height).toBe("0px");
  expect(f.view.scrollHeight).toBe(500);
  expect(f.view.scrollTop).toBe(0);
  expect(f.content.querySelector('[data-row-id="second"]')!.getBoundingClientRect().top).toBe(304);
});

test("a short conversation does not add scrollable blank space when a message is sent", () => {
  using f = fixture(undefined, 2);
  f.controller.sent();
  f.append({ kind: "user", id: "new", entry: 3, text: "next", images: [], files: [] }, 80);
  f.controller.layout([...f.rows]);
  f.tick();
  expect(f.view.scrollHeight).toBe(500);
  expect(f.view.scrollTop).toBe(0);
  expect(f.content.querySelector('[data-row-id="new"]')!.getBoundingClientRect().top).toBe(324);
});

test("minimap jumps release follow immediately and can be interrupted by input", () => {
  using f = fixture();
  f.controller.select("u2");
  f.tick(64);
  expect(f.status().following).toBe(false);
  f.view.dispatchEvent(new WheelEvent("wheel", { deltaY: -1 }));
  const stopped = f.view.scrollTop;
  f.tick();
  expect(f.view.scrollTop).toBe(stopped);
  f.controller.select("u2");
  f.tick();
  expect(f.content.querySelector('[data-row-id="u2"]')!.getBoundingClientRect().top).toBe(124);
});

test("wheel notches glide, accumulate, and yield to precise trackpad input", () => {
  using f = fixture();
  f.scroll(200);
  const wheel = (deltaY: number, wheelDeltaY: number) => {
    const event = new WheelEvent("wheel", { deltaY, cancelable: true });
    Object.defineProperty(event, "wheelDeltaY", { value: wheelDeltaY });
    return event;
  };
  f.controller.wheel(wheel(100, -120));
  f.controller.wheel(wheel(100, -120));
  expect(f.view.scrollTop).toBe(200);
  f.tick(75);
  expect(f.view.scrollTop).toBeGreaterThan(200);
  expect(f.view.scrollTop).toBeLessThan(400);
  f.tick(100);
  expect(f.view.scrollTop).toBe(400);
  f.controller.wheel(wheel(100, -120));
  f.controller.wheel(wheel(-30, 90));
  expect(f.view.scrollTop).toBe(370);
  f.tick();
  expect(f.view.scrollTop).toBe(370);
});

test("nested scrollers consume their own wheel input without releasing timeline follow", () => {
  using f = fixture();
  const nested = document.createElement("div");
  nested.style.overflowY = "auto";
  nested.scrollTop = 100;
  f.content.append(nested);
  nested.dispatchEvent(new WheelEvent("wheel", { bubbles: true, deltaY: -50 }));
  expect(f.status().following).toBe(true);
  f.heights[11]! += 100;
  f.resize();
  f.tick();
  expect(f.view.scrollTop).toBe(f.view.scrollHeight - 500);
});

test("page keys work from the body and repeated paging stays within the available scroll range", () => {
  using f = fixture();
  document.body.dispatchEvent(new KeyboardEvent("keydown", { key: "PageUp", bubbles: true, cancelable: true }));
  f.tick();
  expect(f.view.scrollTop).toBe(292);
  f.controller.page("PageDown");
  f.controller.page("PageDown");
  f.controller.page("PageUp");
  f.tick();
  expect(f.view.scrollTop).toBe(292);
  document.body.dispatchEvent(new KeyboardEvent("keydown", { key: "End", bubbles: true, cancelable: true }));
  f.tick();
  expect(f.status().following).toBe(true);
  expect(f.view.scrollTop).toBe(756);
});

test("the exact bottom and visible markers are independent of the follow rearm band", () => {
  using f = fixture();
  f.scroll(f.view.scrollHeight - 520);
  expect(f.status().atEnd).toBe(false);
  f.scroll(f.view.scrollHeight - 500);
  expect(f.status().atEnd).toBe(true);
  expect(f.status().current).toBe(5);
  expect(f.status().visible).toContain("u10");
});

test("reduced motion follows and navigates immediately without animation frames", () => {
  vi.stubGlobal("matchMedia", () => ({ matches: true }));
  using f = fixture();
  f.heights[11]! += 100;
  f.resize();
  expect(f.view.scrollTop).toBe(f.view.scrollHeight - 500);
  f.controller.select("u2");
  expect(f.view.scrollTop).toBe(200);
  expect(vi.getTimerCount()).toBe(0);
});

test("disposing during queued scroll and animation work cancels every pending frame", () => {
  using f = fixture();
  f.view.dispatchEvent(new Event("scroll"));
  f.controller.select("u2");
  f.view.dispatchEvent(new Event("scroll"));
  f.controller.dispose();
  expect(vi.getTimerCount()).toBe(0);
});
