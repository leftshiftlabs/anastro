import { expect, test } from "vitest";
import { bashDetails, describe, items, type RawEntry } from "./entries";

const log: RawEntry[] = [
  { id: 3, kind: "pi.tool-result", model: [{ role: "toolResult", toolCallId: "c1", toolName: "bash", isError: false, content: [{ type: "text", text: "ok\n[exit 0]" }], details: { exit_code: 0, fs_before: "snapA", fs_after: "snapB" } }] },
  { id: 1, kind: "pi.user", model: [{ role: "user", content: "The auth test fails ~1 in 10" }] },
  {
    id: 2,
    kind: "pi.assistant",
    model: [
      {
        role: "assistant",
        content: [
          { type: "thinking", thinking: "reproduce first" },
          { type: "text", text: "Plan: reproduce" },
          { type: "toolCall", id: "c1", name: "bash", arguments: { machine: "auth-repro", command: "pnpm test" } },
          { type: "toolCall", id: "c2", name: "machine_create", arguments: { name: "bench" } },
        ],
      },
    ],
  },
  { id: 4, kind: "anastro.approval", data: { id: "a1", tool: "bash", summary: "auth-repro$ git push", status: "pending" } },
  { id: 5, kind: "pi.system", model: [{ role: "system", content: "" }] },
];

test("tool results join their calls, in log order", () => {
  const out = items(log);
  expect(out.map((i) => i.kind)).toEqual(["user", "assistant", "approval"]);
  const a = out[1];
  if (a.kind !== "assistant") throw new Error("not an assistant item");
  expect(a.text).toBe("Plan: reproduce");
  expect(a.thinking).toBe("reproduce first");
  expect(a.tools[0].result?.text).toContain("ok");
  expect(describe(a.tools[0])).toBe("auth-repro  pnpm test");
  expect(bashDetails(a.tools[0])?.fs_after).toBe("snapB");
  expect(a.tools[1].result).toBeUndefined();
  expect(describe(a.tools[1])).toBe("bench");
});

test("items carry when they happened: a call when its answer ended", () => {
  const out = items([
    { id: 1, kind: "pi.user", model: [{ role: "user", content: "hi", timestamp: 1000 }] },
    {
      id: 2,
      kind: "pi.assistant",
      model: [{ role: "assistant", content: [{ type: "toolCall", id: "c1", name: "bash", arguments: {} }], timestamp: 2000, durationMs: 500 }],
    },
  ]);
  expect(out[0]).toMatchObject({ kind: "user", at: 1000 });
  expect(out[1]).toMatchObject({ kind: "assistant", at: 2000, done: 2500 });
  if (out[1].kind !== "assistant") throw new Error("not an assistant item");
  expect(out[1].tools[0].at).toBe(2500);
});

test("your attachments come back as files with their text, and images", () => {
  const [u] = items([
    {
      id: 1,
      kind: "pi.user",
      model: [
        {
          role: "user",
          content: [
            { type: "text", text: "see these" },
            { type: "text", text: "notes.md\n````\nuse ```js\n````" },
            { type: "image", data: "AAAA", mimeType: "image/jpeg" },
          ],
        },
      ],
    },
  ]);
  expect(u).toMatchObject({
    kind: "user",
    text: "see these",
    files: [{ name: "notes.md", text: "use ```js\n" }],
    images: ["data:image/jpeg;base64,AAAA"],
  });
});

test("live state streams the answer and running tool output", () => {
  const out = items(log, {
    run: {},
    tools: [{ callId: "c2", name: "machine_create", status: "running", output: "creating…" }],
    generation: { message: { role: "assistant", content: [{ type: "text", text: "Half an ans" }] } },
  });
  const a = out[1];
  if (a.kind !== "assistant") throw new Error("not an assistant item");
  expect(a.tools[1].live).toEqual({ status: "running", output: "creating…" });
  const last = out.at(-1)!;
  expect(last).toMatchObject({ kind: "assistant", text: "Half an ans", streaming: true });
});

test("a question's answer stands for it, where it was answered", () => {
  const questions = [{ header: "Database", question: "Which one?", options: [{ label: "Postgres" }], multi_select: false }];
  const asked: RawEntry[] = [
    { id: 1, kind: "anastro.question", data: { id: "q1", status: "pending", questions } },
    { id: 2, kind: "pi.user", model: [{ role: "user", content: "and quickly" }] },
  ];
  expect(items(asked).map((i) => i.kind)).toEqual(["question", "user"]);
  const out = items([...asked, { id: 3, kind: "anastro.question-answer", data: { id: "q1", status: "answered", questions, answers: [["Postgres"]] } }]);
  expect(out.map((i) => i.kind)).toEqual(["user", "answer"]);
  expect(out[1]).toMatchObject({ question: { answers: [["Postgres"]] } });
});
