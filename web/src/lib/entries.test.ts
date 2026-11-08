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
