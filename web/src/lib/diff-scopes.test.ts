import { expect, test } from "vitest";
import type { MachineSnapshot, ThreadEntry } from "@/api/types";
import { diffScopes, machineCalls, selectScope, turnChanges } from "./diff-scopes";

let id = 0;
const entry = (kind: string, model: unknown[]): ThreadEntry => ({ conversation_id: 1, entry: { id: ++id, kind, model } as unknown as ThreadEntry["entry"] });
const user = (text: string) => entry("pi.user", [{ role: "user", content: text }]);
const bash = (call: string, machine: string, command: string) =>
  entry("pi.assistant", [{ role: "assistant", content: [{ type: "toolCall", id: call, name: "bash", arguments: { machine, command } }] }]);
const result = (call: string, details: unknown) =>
  entry("pi.tool-result", [{ role: "toolResult", toolCallId: call, toolName: "bash", content: [], details }]);

const machine = { id: "m1", name: "auth-repro" };
const log = [
  user("reproduce"),
  bash("c1", "auth-repro", "pnpm test"),
  result("c1", { exit_code: 1, fs_before: "s0", fs_after: "s1" }),
  bash("c2", "other", "ls"),
  result("c2", { exit_code: 0, fs_before: "x0", fs_after: "x1" }),
  user("fix it"),
  bash("c3", "m1", "sed -i s/a/b/ auth.ts"),
  result("c3", { exit_code: 0, fs_before: "s1", fs_after: "s2" }),
  bash("c4", "m1", "pnpm test\nmore"),
  result("c4", { exit_code: 0, fs_before: "s2", fs_after: "s3" }),
  bash("c5", "m1", "cat x"),
  result("c5", { exit_code: 0, fs_before: "s3", fs_after: null }),
].reverse();

const history: MachineSnapshot[] = [
  { fs_id: "s3", parent: "s2", head: true, state: "portable", committed_at: "2026-11-10T10:03:00Z" },
  { fs_id: "s2", parent: "s1", head: false, state: "portable" },
  { fs_id: "s1", parent: "s0", head: false, state: "portable" },
  { fs_id: "s0", parent: null, head: false, state: "portable" },
];

test("a machine's committing calls, by ID or name, with their turns", () => {
  expect(machineCalls(log, machine)).toEqual([
    { entry: 3, turn: 1, command: "pnpm test", fsBefore: "s0", fsAfter: "s1" },
    { entry: 8, turn: 2, command: "sed -i s/a/b/ auth.ts", fsBefore: "s1", fsAfter: "s2" },
    { entry: 10, turn: 2, command: "pnpm test\nmore", fsBefore: "s2", fsAfter: "s3" },
  ]);
});

test("turns span their calls; all changes run from before the first to the head", () => {
  const s = diffScopes(machineCalls(log, machine), history);
  expect(s.latest).toMatchObject({ key: "latest", label: "Latest turn", from: "s1", to: "s3" });
  expect(s.turns.map((t) => [t.label, t.from, t.to, t.detail])).toEqual([
    ["Turn 2", "s1", "s3", "2 calls"],
    ["Turn 1", "s0", "s1", "1 call"],
  ]);
  expect(s.calls.map((c) => c.label)).toEqual(["$ pnpm test…", "$ sed -i s/a/b/ auth.ts", "$ pnpm test"]);
  expect(s.all).toEqual({ key: "all", label: "All changes", from: "s0" });
  expect(s.snapshots.map((x) => [x.from, x.to, x.detail])).toEqual([
    ["s2", "s3", "head"],
    ["s1", "s2", undefined],
    ["s0", "s1", undefined],
  ]);
});

test("a turn finished when its last call's result came", () => {
  const timed = (call: string, before: string, after: string, timestamp: number) =>
    entry("pi.tool-result", [{ role: "toolResult", toolCallId: call, content: [], details: { fs_before: before, fs_after: after }, timestamp }]);
  const calls = machineCalls(
    [user("go"), bash("t1", "m1", "a"), timed("t1", "s0", "s1", 1000), bash("t2", "m1", "b"), timed("t2", "s1", "s2", 5000), user("again"), bash("t3", "m1", "c"), result("t3", { fs_before: "s2", fs_after: "s3" })],
    machine,
  );
  expect(calls.map((c) => c.at)).toEqual([1000, 5000, undefined]);
  expect(diffScopes(calls, []).turns.map((t) => [t.label, t.done])).toEqual([
    ["Turn 2", undefined],
    ["Turn 1", 5000],
  ]);
});

test("without a thread, the snapshots are the scopes", () => {
  const s = diffScopes([], history);
  expect(s.latest).toMatchObject({ label: "Latest snapshot", from: "s2", to: "s3" });
  expect(s.all).toMatchObject({ from: "s0" });
  expect(diffScopes([], [])).toEqual({ latest: undefined, all: undefined, turns: [], calls: [], snapshots: [] });
});

test("the selection names the first scope with its snapshots", () => {
  const s = diffScopes(machineCalls(log, machine), history);
  expect(selectScope(s, "m1", undefined)?.label).toBe("Latest turn");
  expect(selectScope(s, "m1", { machine: "m1", from: "s2", to: "s3" })?.label).toBe("$ pnpm test…");
  expect(selectScope(s, "m1", { machine: "m1", from: "s0", to: "s1" })?.label).toBe("Turn 1");
  expect(selectScope(s, "m1", { machine: "m1", from: "s0" })?.label).toBe("All changes");
  expect(selectScope(s, "m1", { machine: "m1", from: "q", to: "r" })).toEqual({ key: "selected", label: "Selected change", from: "q", to: "r" });
  expect(selectScope(s, "m1", { machine: "m2", from: "q" })?.key).toBe("latest");
});

test("each turn's change on each machine, by the message that started it", () => {
  const calls = machineCalls(log, machine);
  const unchanged = [{ entry: 8, turn: 2, command: "ls", fsBefore: "u0", fsAfter: "u0" }];
  const out = turnChanges([1, 6], [
    { ...machine, calls },
    { id: "m2", name: "other", calls: unchanged },
  ]);
  expect([...out]).toEqual([
    [1, [{ machine: "m1", name: "auth-repro", from: "s0", to: "s1" }]],
    [6, [{ machine: "m1", name: "auth-repro", from: "s1", to: "s3" }]],
  ]);
});
