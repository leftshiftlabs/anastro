import { expect, test } from "vitest";
import type { ThreadEntry } from "@/api/types";
import { browserOpens } from "./agent-browser";
import { addressUrl, macCommand, modifiers, toPage, toSurface } from "./browser-view";

test("the address bar takes URLs, hosts, the machine's ports and searches", () => {
  expect(addressUrl("localhost:5173")).toBe("http://localhost:5173/");
  expect(addressUrl("127.0.0.1:8000/admin")).toBe("http://127.0.0.1:8000/admin");
  expect(addressUrl(":3000/x")).toBe("http://localhost:3000/x");
  expect(addressUrl("example.com/docs")).toBe("https://example.com/docs");
  expect(addressUrl("example.com:8443/docs")).toBe("https://example.com:8443/docs");
  expect(addressUrl("http://localhost:4000")).toBe("http://localhost:4000/");
  expect(addressUrl("how to center a div")).toBe("https://duckduckgo.com/?q=how%20to%20center%20a%20div");
  expect(addressUrl("  ")).toBeUndefined();
  for (const url of ["javascript:alert(1)", "java\tscript:alert(1)", "file:///etc/passwd", "data:text/html,pwned", "blob:https://example.com/id", "about:blank"])
    expect(addressUrl(url), url).toBeUndefined();
});

test("points map between the panel and a page letterboxed in it", () => {
  const box = { width: 600, height: 400 };
  // A page twice as wide as it's tall fills the width, centered.
  const page = { width: 1200, height: 600 };
  expect(toPage(300, 200, box, page)).toEqual({ x: 600, y: 300 });
  expect(toPage(0, 50, box, page)).toEqual({ x: 0, y: 0 });
  expect(toSurface(600, 300, box, page)).toEqual({ x: 300, y: 200 });
});

test("modifiers and a Mac's editing shortcuts", () => {
  expect(modifiers({ altKey: true, ctrlKey: false, metaKey: true, shiftKey: true })).toBe(13);
  expect(macCommand({ key: "a", metaKey: true, ctrlKey: false, shiftKey: false })).toBe("selectAll");
  expect(macCommand({ key: "Z", metaKey: true, ctrlKey: false, shiftKey: true })).toBe("redo");
  expect(macCommand({ key: "a", metaKey: false, ctrlKey: true, shiftKey: false })).toBeUndefined();
});

test("the agent's browser_open calls, with the machine they name", () => {
  const call = (id: number, name: string, args: object) =>
    ({ entry: { id, kind: "pi.assistant", model: [{ content: [{ type: "toolCall", id: `c${id}`, name, arguments: args }] }] } }) as unknown as ThreadEntry;
  const entries = [call(1, "bash", { machine: "web", command: "npm run dev" }), call(2, "browser_open", { machine: "web", port: 5173 })];
  expect(browserOpens(entries)).toEqual([{ entry: 2, id: "c2", machine: "web" }]);
});
