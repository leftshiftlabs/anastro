import { expect, test } from "vitest";
import { activityLabel, bashDetails, contextTokens, describe, items, type ActivityData, type RawEntry } from "./entries";
import { rows } from "./turns";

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

test.each(["approved", "denied"] as const)("%s decisions join the right request when five approvals overlap", (decision) => {
  const requests: RawEntry[] = Array.from({ length: 5 }, (_, i) => ({
    id: i + 1,
    kind: "anastro.approval",
    data: { id: `a${i}`, tool: "bash", summary: `os-check-${i + 1}$ cat /etc/os-release`, status: "pending" },
  }));
  const decisions: RawEntry[] = Array.from({ length: 5 }, (_, i) => ({
    id: i + 6,
    kind: "anastro.approval-decision",
    data: { id: `a${4 - i}`, decision, by: "user:frank" },
  }));
  const out = items([...decisions, ...requests].reverse());
  expect(out.filter((i) => i.kind === "decision").map((i) => i.approval)).toEqual(
    decisions.map((_, i) => ({ id: `a${4 - i}`, tool: "bash", summary: `os-check-${5 - i}$ cat /etc/os-release`, status: decision, decidedBy: "user:frank" })),
  );
  expect(out.filter((i) => i.kind === "approval").every((i) => i.approval.status === "pending")).toBe(true);
});

test("a decision still has its outcome and author before the request's older page loads", () => {
  expect(items([{ id: 10, kind: "anastro.approval-decision", data: { id: "a1", decision: "approved", by: "user:frank" } }])).toEqual([
    { kind: "decision", id: 10, approval: { id: "a1", tool: "", summary: "Request a1", status: "approved", decidedBy: "user:frank" } },
  ]);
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

test("a compaction shows the context before it and after, and the meter measures from the newest answer", () => {
  const answer = (id: number, input: number, output: number): RawEntry => ({
    id,
    kind: "pi.assistant",
    model: [{ role: "assistant", content: [{ type: "text", text: "ok" }], usage: { input, output, cacheRead: 0, cacheWrite: 0 } }],
  });
  const before = [answer(1, 180_000, 2_000), { id: 2, kind: "pi.compaction", data: { reason: "manual" } }];
  expect(contextTokens(before)).toBeNull();
  expect(items(before)[1]).toMatchObject({ kind: "note", text: "Context compacted · 182k → ? tokens", compaction: {} });
  const after = [...before, answer(3, 24_000, 500)];
  expect(items(after)[1]).toMatchObject({ text: "Context compacted · 182k → 24k tokens" });
  expect(contextTokens(after)).toBe(24_500);

  const running = items([answer(1, 10, 1)], { compactions: [{ trigger: "manual" }] });
  expect(running.at(-1)).toMatchObject({ kind: "note", text: "Compacting context…", compaction: { active: true } });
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

test("a streamed answer already in the log isn't shown twice, and keeps its row", () => {
  const user: RawEntry = { id: 1, kind: "pi.user", model: [{ role: "user", content: "hi", timestamp: 100 }] };
  const partial = { role: "assistant" as const, content: [{ type: "text" as const, text: "Hello" }], timestamp: 200 };
  const streaming = items([user], { run: {}, generation: { message: partial } });
  const logged = items([user, { id: 2, kind: "pi.assistant", model: [{ ...partial, stopReason: "stop" }] }], { run: {}, generation: { message: partial } });
  expect(logged.filter((i) => i.kind === "assistant")).toHaveLength(1);
  const id = (list: typeof streaming) => rows(list, true).find((r) => r.kind === "text")!.id;
  expect(id(logged)).toBe(id(streaming));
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

test("an answer says which model it came from and the effort asked of it", () => {
  const out = items([{ id: 1, kind: "pi.assistant", model: [{ role: "assistant", content: "hi", model: "gpt-5", thinkingLevel: "high" }] }]);
  expect(out[0]).toMatchObject({ model: "gpt-5", effort: "high" });
});

test("a message that steered the running work says so, through to its row", () => {
  const out = rows(
    items([
      { id: 1, kind: "pi.user", model: [{ role: "user", content: "build" }] },
      { id: 2, kind: "pi.user", model: [{ role: "user", content: "and lint" }], steer: "steer" },
      { id: 3, kind: "pi.user", model: [{ role: "user", content: "and test" }], steer: "promoted" },
    ]),
    false,
  );
  expect(out.map((r) => r.kind === "user" && r.steer)).toEqual([undefined, "steer", "promoted"]);
});

test("a person's action on a machine is its own row, not a message of yours", () => {
  const saved: ActivityData = {
    action: "saved",
    by: { kind: "user", id: "u1", name: "frank" },
    machine: { id: "m1", name: "box" },
    path: "src/a.ts",
    fs_before: "s1",
    fs_after: "s2",
  };
  const out = items([
    { id: 1, kind: "pi.user", model: [{ role: "user", content: "hi" }] },
    { id: 2, kind: "anastro.activity", data: { ...saved, at: 1000 } },
    { id: 3, kind: "anastro.activity-told", data: {}, model: [{ role: "user", content: "<activity>frank saved…</activity>" }] },
  ]);
  expect(out.map((i) => i.kind)).toEqual(["user", "activity"]);
  expect(out[1]).toMatchObject({ activity: saved, at: 1000 });
  expect(out).toHaveLength(2);
  expect(rows(out, false).map((r) => r.kind)).toEqual(["user", "activity"]);
  expect(activityLabel(saved)).toBe("frank saved src/a.ts in box");
  expect(activityLabel({ ...saved, action: "ran", command: "make fmt" })).toBe("frank ran make fmt in box");
  expect(activityLabel({ ...saved, action: "spun_down" })).toBe("frank spun down box");
});
