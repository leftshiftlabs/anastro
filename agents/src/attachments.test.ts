import { expect, test } from "vitest";
import { content, fenced, messageText } from "./attachments";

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

test("the message's own text is the first part", () => {
  expect(messageText("hi")).toBe("hi");
  expect(messageText(content("look", [{ name: "a.txt", media_type: "text/plain", data: b64("x") }]))).toBe("look");
  expect(messageText([{ type: "image", data: "AAAA", mimeType: "image/png" }])).toBe("");
});
