import type { Message } from "@earendil-works/pi-ai";
import { expect, test } from "vitest";
import { handoffText } from "./handoff";

test("portable history keeps requests, answers and tool results without provider-private content", () => {
  const messages = [
    { role: "system", content: "private system prompt" },
    { role: "user", content: "Fix the auth bug" },
    { role: "assistant", content: [
      { type: "thinking", thinking: "private reasoning", thinkingSignature: "encrypted" },
      { type: "text", text: "The parser drops the header" },
      { type: "toolCall", id: "provider-call-id", name: "bash", arguments: { command: "pnpm test" } },
    ] },
    { role: "toolResult", toolName: "bash", toolCallId: "provider-call-id", content: [{ type: "text", text: "2 tests failed" }] },
    { role: "user", content: [{ type: "image", data: "base64-private", mimeType: "image/png" }] },
  ] as Message[];
  const text = handoffText(messages);
  expect(text).toContain("Fix the auth bug");
  expect(text).toContain("The parser drops the header");
  expect(text).toContain("pnpm test");
  expect(text).toContain("2 tests failed");
  expect(text).toContain("Image omitted");
  for (const privateText of ["private system prompt", "private reasoning", "encrypted", "provider-call-id", "base64-private"])
    expect(text).not.toContain(privateText);
});

test("a bounded handoff keeps the original request and newest progress", () => {
  const messages = [
    { role: "user", content: "Original task: fix login" },
    ...Array.from({ length: 100 }, (_, i) => ({ role: "user", content: `log ${i}: ${"x".repeat(2000)}` })),
    { role: "user", content: "Latest decision: use session cookies" },
  ] as Message[];
  const text = handoffText(messages, 8000);
  expect(text.length).toBeLessThanOrEqual(4000);
  expect(text).toContain("Original task: fix login");
  expect(text).toContain("Latest decision: use session cookies");
  expect(text).toContain("earlier messages omitted");
});
