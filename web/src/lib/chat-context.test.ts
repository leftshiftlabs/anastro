import { expect, test } from "vitest";
import {
  addMention,
  addToDraft,
  codeContext,
  fence,
  fenceLanguage,
  fileLinkTarget,
  fileMention,
  parseContext,
  quoteContext,
  removeFromDraft,
  removeMention,
  splitMentions,
} from "./chat-context";
import { useUi } from "./store";

test("a fence is longer than any run of backticks in what it holds", () => {
  expect(fence("x", "ts")).toBe("```ts\nx\n```");
  expect(fence("a ```b``` c")).toBe("````\na ```b``` c\n````");
  expect(codeContext("src/a.ts", 3, 5, "x", "ts")).toBe("src/a.ts lines 3-5:\n```ts\nx\n```\n");
});

test("a file's lines are fenced in the language its name says", () => {
  expect(["src/a.ts", "Makefile", ".gitignore", "dir.v2/README.MD"].map(fenceLanguage)).toEqual(["ts", "text", "gitignore", "md"]);
});

test("a quote keeps its paragraphs inside the blockquote", () => {
  expect(quoteContext("\nOne.\n\nTwo.\n")).toBe("> Assistant quote:\n> One.\n>\n> Two.\n");
});

test("a quote names the answer it's from, and your comment follows it", () => {
  const text = quoteContext("Use a map.", 42, "  Why?  ");
  expect(text).toBe("> Assistant quote (entry 42):\n> Use a map.\n\nWhy?\n");
  expect(parseContext(text)).toEqual([
    { kind: "quote", raw: "> Assistant quote (entry 42):\n> Use a map.", text: "Use a map.", entry: 42 },
    { kind: "text", text: "\n\nWhy?\n" },
  ]);
});

test("a mention links to the path, named for its last part, and goes in the draft's line", () => {
  expect(fileMention("src/[id]/page (1).tsx")).toBe("[page (1).tsx](src/[id]/page%20%281%29.tsx)");
  expect(fileMention("a/[x].ts")).toBe("[\\[x\\].ts](a/[x].ts)");
  expect(fileMention("src/")).toBe("[src](src)");
  addMention("t1", "[a](a)");
  addMention("t1", "[b](b)");
  expect(useUi.getState().drafts.t1).toBe("[a](a) [b](b) ");
  useUi.getState().setDraft("t1", "See");
  addMention("t1", "[a](a)");
  expect(useUi.getState().drafts.t1).toBe("See [a](a) ");
});

test("context goes into a draft as its own paragraph, and comes out leaving no gap", () => {
  addToDraft("t1", "A\n");
  expect(useUi.getState().drafts.t1).toBe("A\n");
  addToDraft("t1", "B\n");
  expect(useUi.getState().drafts.t1).toBe("A\n\nB\n");
  useUi.getState().setDraft("t1", "Look at these");
  addToDraft("t1", "B\n");
  addToDraft("t1", "C\n");
  expect(useUi.getState().drafts.t1).toBe("Look at these\n\nB\n\nC\n");

  removeFromDraft("t1", "B\n");
  expect(useUi.getState().drafts.t1).toBe("Look at these\n\nC\n");
  removeFromDraft("t1", "C\n");
  expect(useUi.getState().drafts.t1).toBe("Look at these");
  removeFromDraft("t1", "gone");
  expect(useUi.getState().drafts.t1).toBe("Look at these");
});

test("a message's context blocks are found between its text, as they were written", () => {
  const terminal = codeContext("Terminal 1", 3, 4, "$ make\nerror");
  const diff = codeContext("src/a.ts", 10, 10, "@@ -10,1 +10,1 @@\n-a\n+b", "diff");
  const quote = quoteContext("One.\n\nTwo with ``` ticks.");
  const tricky = codeContext("x.md", 1, 1, "```js\nhi\n```", "md");
  const text = `Fix this\n\n${terminal}\n${diff}Rename it\n\n${quote}\n${tricky}`;
  expect(parseContext(text)).toEqual([
    { kind: "text", text: "Fix this\n\n" },
    { kind: "code", raw: terminal.trimEnd(), source: "Terminal 1", start: 3, end: 4, language: "", code: "$ make\nerror" },
    { kind: "text", text: "\n\n" },
    { kind: "code", raw: diff.trimEnd(), source: "src/a.ts", start: 10, end: 10, language: "diff", code: "@@ -10,1 +10,1 @@\n-a\n+b" },
    { kind: "text", text: "\nRename it\n\n" },
    { kind: "quote", raw: quote.trimEnd(), text: "One.\n\nTwo with ``` ticks." },
    { kind: "text", text: "\n\n" },
    { kind: "code", raw: tricky.trimEnd(), source: "x.md", start: 1, end: 1, language: "md", code: "```js\nhi\n```" },
    { kind: "text", text: "\n" },
  ]);
  expect(parseContext("just text\n```\ncode\n```")).toEqual([{ kind: "text", text: "just text\n```\ncode\n```" }]);
});

test("mentions are links to relative paths; other links stay text", () => {
  expect(splitMentions("See [my notes.md](my%20notes.md) and [docs](https://x.dev), [\\[x\\].ts](a/[x].ts)")).toEqual([
    { kind: "text", text: "See " },
    { kind: "mention", raw: "[my notes.md](my%20notes.md)", label: "my notes.md", path: "my notes.md" },
    { kind: "text", text: " and [docs](https://x.dev), " },
    { kind: "mention", raw: "[\\[x\\].ts](a/[x].ts)", label: "[x].ts", path: "a/[x].ts" },
  ]);
});

test("a link to a thread's page is a mention of the thread", () => {
  expect(splitMentions("Like [Fix \\[auth\\]](https://a.dev/projects/p1/threads/t2) did")).toEqual([
    { kind: "text", text: "Like " },
    { kind: "thread", raw: "[Fix \\[auth\\]](https://a.dev/projects/p1/threads/t2)", label: "Fix [auth]", project: "p1", thread: "t2" },
    { kind: "text", text: " did" },
  ]);
});

test("a link to machine: is a mention of the machine, by its name", () => {
  expect(splitMentions("On [box 2](machine:box%202) now")).toEqual([
    { kind: "text", text: "On " },
    { kind: "machine", raw: "[box 2](machine:box%202)", label: "box 2", machine: "box 2" },
    { kind: "text", text: " now" },
  ]);
});

test("a mention comes out of a draft with a space beside it", () => {
  useUi.setState({ drafts: { t: "See [a.ts](a.ts) and [b.ts](b.ts)" } });
  removeMention("t", "[a.ts](a.ts)");
  expect(useUi.getState().drafts.t).toBe("See and [b.ts](b.ts)");
  removeMention("t", "[b.ts](b.ts)");
  expect(useUi.getState().drafts.t).toBe("See and");
});

test("a link to a path is a file, with the line it cites", () => {
  expect(fileLinkTarget("src/a.ts")).toEqual({ path: "src/a.ts" });
  expect(fileLinkTarget("src/a.ts:12")).toEqual({ path: "src/a.ts", line: 12 });
  expect(fileLinkTarget("/work/src/a.ts:12:3")).toEqual({ path: "/work/src/a.ts", line: 12 });
  expect(fileLinkTarget("src/a.ts#L7-L9")).toEqual({ path: "src/a.ts", line: 7 });
  expect(fileLinkTarget("my%20notes.md")).toEqual({ path: "my notes.md" });
  for (const href of ["https://x.dev/a.ts", "#heading", "//cdn/x.js", "mailto:a@b.c"]) expect(fileLinkTarget(href)).toBeNull();
});
