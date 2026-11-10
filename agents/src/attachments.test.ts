import { expect, test } from "vitest";
import { content, edited, fenced, messageText } from "./attachments";

const b64 = (s: string) => Buffer.from(s).toString("base64");

test("a message without attachments stays a string", () => {
  expect(content("hi", undefined)).toBe("hi");
  expect(content("hi", [])).toBe("hi");
});

test("text files are fenced under their names, before the images", () => {
  expect(
    content("", [
      { name: "a.png", media_type: "image/png", data: "AAAA" },
      { name: "notes.txt", media_type: "text/plain", data: b64("hello") },
    ]),
  ).toEqual([
    { type: "text", text: "" },
    { type: "text", text: "notes.txt\n```\nhello\n```" },
    { type: "image", data: "AAAA", mimeType: "image/png" },
  ]);
});

test("a fence outruns the backticks in the file", () => {
  expect(fenced("x.md", "````\ncode\n````\n")).toBe("x.md\n`````\n````\ncode\n````\n`````");
});

test("an edit keeps the attachments it names, adds new ones, and files stay before images", () => {
  const sent = [
    { name: "a.png", media_type: "image/png", data: "AAAA" },
    { name: "notes.txt", media_type: "text/plain", data: b64("hello") },
    { name: "b.gif", media_type: "image/gif", data: "BBBB" },
  ];
  const names = sent.map(({ name, media_type }) => ({ name, media_type }));
  const input = content("first", sent);
  expect(edited(input, names, { message: "second" }).content).toEqual(content("second", sent));

  const e = edited(input, names, { keep: [1, 2], add: [{ name: "c.md", media_type: "text/markdown", data: b64("more") }] });
  expect(e.names.map((n) => n.name)).toEqual(["notes.txt", "b.gif", "c.md"]);
  expect(e.content).toEqual([
    { type: "text", text: "first" },
    { type: "text", text: "notes.txt\n```\nhello\n```" },
    { type: "text", text: "c.md\n```\nmore\n```" },
    { type: "image", data: "BBBB", mimeType: "image/gif" },
  ]);

  // Dropping them all leaves a plain message; attaching to one gives it parts.
  expect(edited(input, names, { keep: [] })).toEqual({ content: "first", names: [] });
  expect(edited("plain", [], { add: [sent[0]!] }).content).toEqual(content("plain", [sent[0]!]));
});

test("the message's own text is the first part", () => {
  expect(messageText("hi")).toBe("hi");
  expect(messageText(content("look", [{ name: "a.txt", media_type: "text/plain", data: b64("x") }]))).toBe("look");
  expect(messageText([{ type: "image", data: "AAAA", mimeType: "image/png" }])).toBe("");
});
