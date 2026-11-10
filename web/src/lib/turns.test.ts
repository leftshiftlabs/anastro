import { expect, test } from "vitest";
import type { Item, ToolCall } from "./entries";
import { rows, summary, type WorkEntry } from "./turns";

const bash = (id: string, command: string, done = true): ToolCall => ({
  callId: id,
  name: "bash",
  args: { machine: "m", command },
  result: done ? { entry: 0, isError: false, text: "" } : undefined,
});

test("work between answers is one group, thinking and calls together", () => {
  const items: Item[] = [
    { kind: "user", id: 1, text: "fix it" },
    { kind: "assistant", id: 2, text: "", thinking: "look first", tools: [bash("a", "ls")] },
    { kind: "assistant", id: 4, text: "", thinking: "", tools: [bash("b", "cat x"), bash("c", "make")] },
    { kind: "assistant", id: 6, text: "Fixed.", thinking: "", tools: [] },
  ];
  const out = rows(items, false);
  expect(out.map((r) => r.kind)).toEqual(["user", "work", "text"]);
  const work = out[1] as Extract<(typeof out)[number], { kind: "work" }>;
  expect(work.entries.map((e) => e.kind)).toEqual(["thinking", "tool", "tool", "tool"]);
  expect(work.live).toBe(false);
});

test("a finished answer with nothing in it still gets a row; one still streaming doesn't", () => {
  const empty: Item = { kind: "assistant", id: 2, text: "", thinking: "hmm", tools: [] };
  expect(rows([empty], false).map((r) => r.kind)).toEqual(["work", "text"]);
  expect(rows([{ ...empty, streaming: true }], true).map((r) => r.kind)).toEqual(["work"]);
});

test("the last group is live while the thread works", () => {
  const out = rows([{ kind: "assistant", id: 2, text: "", thinking: "", tools: [bash("a", "ls", false)] }], true);
  expect(out[0]).toMatchObject({ kind: "work", live: true });
});

test("a folded group says what it did", () => {
  const tool = (name: string): WorkEntry => ({ kind: "tool", id: name, entry: 0, call: { callId: name, name, args: {} } });
  expect(summary([tool("bash"), tool("bash"), tool("bash")])).toBe("Ran 3 commands");
  expect(summary([tool("machine_create"), tool("bash")])).toBe("Created a machine, ran a command");
  expect(summary([{ kind: "thinking", id: "t", entry: 0, text: "", live: false }])).toBe("Thought");
});
