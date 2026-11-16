import { expect, test } from "vitest";
import type { Item, ToolCall } from "./entries";
import { activitySummary, bursts, editDraft, groupActivities, liveThoughtLine, type Row, rows, summary, summaryKind, switchLabel, turnFolds, visibleRows, type WorkEntry } from "./turns";

const bash = (id: string, command: string, done = true): ToolCall => ({
  callId: id,
  name: "bash",
  args: { machine: "m", command },
  result: done ? { entry: 0, isError: false, text: "" } : undefined,
});

test("published pages and images stay outside finished work folds and tool visibility settings", () => {
  const publish: ToolCall = { callId: "html", name: "html_render", args: {}, result: { entry: 3, isError: false, text: "Published", details: { html_render: { html: "<select><option>Board</option></select>", title: "Board", height: 400 } } } };
  const image: ToolCall = { callId: "image", name: "image_show", args: { path: "board.png" }, result: { entry: 4, isError: false, text: "Image", images: ["data:image/png;base64,AA"] } };
  const out = rows([
    { kind: "user", id: 1, text: "Show it" },
    { kind: "assistant", id: 2, text: "", thinking: "", tools: [publish, image] },
    { kind: "assistant", id: 5, text: "Done", thinking: "", tools: [] },
  ], false);
  expect(out.map((r) => r.kind)).toEqual(["user", "work", "html", "work", "images", "text"]);
  const hidden = [...turnFolds(out, false).values()][0].hidden;
  for (const row of out.filter((r) => r.kind === "html" || r.kind === "images")) expect(hidden.has(row.id)).toBe(false);
  for (const visibility of ["hideSuccessful", "hideAll", "zen"] as const) expect(visibleRows(out, visibility, false).filter((r) => r.kind === "html" || r.kind === "images")).toHaveLength(2);
  for (const bad of [{ ...publish, name: "other" }, { ...publish, result: { ...publish.result!, isError: true } }, { ...publish, result: { ...publish.result!, details: { html_render: { html: "<p>Hi</p>", title: "Hi", height: NaN } } } }]) expect(rows([{ kind: "assistant", id: 2, text: "", thinking: "", tools: [bad] }], false).some((r) => r.kind === "html")).toBe(false);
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
  const thought: WorkEntry = { kind: "thinking", id: "t", entry: 0, text: "", live: false };
  expect(summary([tool("bash"), tool("bash"), tool("bash")])).toBe("Ran 3 commands");
  expect(summary([thought, tool("machine_create"), tool("bash")])).toBe("Created 1 machine and ran 1 command");
  // The two that matter most, in order, then the rest.
  expect(summary([tool("machine_list"), tool("bash"), tool("fs_checkpoint"), tool("web_fetch")])).toBe(
    "Ran 1 command, made 1 checkpoint, and performed 2 other actions",
  );
  expect(summary([tool("machine_list"), tool("machine_list")])).toBe("Listed machines 2 times");
  for (const [name, verb] of [["machine_destroy", "Destroyed"], ["machine_detach", "Detached"], ["machine_attach", "Attached"], ["machine_move", "Moved"], ["machine_spin_down", "Spun down"]]) {
    expect(summary([tool(name), tool(name)])).toBe(`${verb} 2 machines`);
    expect(summaryKind([tool(name)])).toBe(name);
  }
  expect(summary([thought])).toBe("Thought");
  expect(summary([thought, thought])).toBe("Thought (×2)");
  expect([[thought], [tool("bash"), tool("bash")], [tool("bash"), tool("fs_diff")], [tool("web_fetch")]].map(summaryKind)).toEqual([
    "reasoning",
    "bash",
    "mixed",
    "other",
  ]);
});

test("consecutive machine changes group by person and stay outside a finished turn's fold", () => {
  const activity = (id: string, action: "destroyed" | "detached" = "destroyed", by = "alex"): Extract<Row, { kind: "activity" }> => ({
    kind: "activity", id, entry: 2,
    activity: { action, by: { id: by, kind: "user", name: by }, machine: { id, name: id } },
  });
  const message: Row = { kind: "user", id: "u", entry: 1, text: "go", images: [], files: [] };
  const answer: Row = { kind: "text", id: "t", entry: 3, text: "Done.", streaming: false };
  const input = [message, activity("a"), activity("b"), answer, activity("c"), activity("d", "detached"), activity("e", "destroyed", "sam")];
  const grouped = groupActivities(input);
  expect(grouped.map((r) => r.kind)).toEqual(["user", "activities", "text", "activities", "activity"]);
  const first = grouped[1] as Extract<Row, { kind: "activities" }>;
  const mixed = grouped[3] as Extract<Row, { kind: "activities" }>;
  expect(activitySummary(first.entries)).toBe("alex destroyed 2 machines");
  expect(activitySummary(mixed.entries)).toBe("alex made 2 machine changes");
  expect(turnFolds(grouped, false).size).toBe(0);
  expect(groupActivities(grouped)).toEqual(grouped);
  groupActivities([...grouped, activity("f", "destroyed", "sam"), activity("g", "destroyed", "sam")]);
  expect(grouped.at(-1)?.kind).toBe("activity");
  expect(input).toHaveLength(7);
});

const turn = (id: number, extra: Partial<Extract<Item, { kind: "assistant" }>> = {}): Item[] => [
  { kind: "user", id, text: "go", at: 10_000 },
  { kind: "assistant", id: id + 1, text: "", thinking: "plan", tools: [{ ...bash(`c${id}`, "make"), result: { entry: id + 2, isError: false, text: "", at: 14_000 } }] },
  { kind: "assistant", id: id + 3, text: "Done.", thinking: "", tools: [], done: 22_400, ...extra },
];

test("a finished turn folds all but its answer into how long it worked", () => {
  const out = rows([...turn(1), ...turn(10)], false);
  const folds = turnFolds(out, false);
  expect([...folds.keys()]).toEqual(["work-think-2", "work-think-11"]);
  const fold = folds.get("work-think-2")!;
  expect(fold).toMatchObject({ turn: "user-1", label: "Worked for 12s", at: 10_000 });
  expect([...fold.hidden]).toEqual(["work-think-2"]);
  // The last turn stays open while it's still going.
  expect([...turnFolds(out, true).keys()]).toEqual(["work-think-2"]);
});

test("a turn you stopped says so, and one with only an answer doesn't fold", () => {
  const stopped = rows(turn(1, { stopped: true }), false);
  expect(turnFolds(stopped, false).get("work-think-2")?.label).toBe("You stopped after 12s");
  const plain = rows([{ kind: "user", id: 1, text: "hi" }, { kind: "assistant", id: 2, text: "hello", thinking: "", tools: [] }], false);
  expect(turnFolds(plain, false).size).toBe(0);
  // Failed answers twenty minutes apart, without thinking or calls: no work to fold.
  const failing = rows(
    [
      { kind: "user", id: 1, text: "test", at: 10_000 },
      { kind: "assistant", id: 2, text: "", thinking: "", tools: [], done: 11_000, error: "the gateway refused" },
      { kind: "assistant", id: 3, text: "", thinking: "", tools: [], done: 1_307_000, error: "the gateway refused" },
    ],
    false,
  );
  expect(failing.map((r) => r.kind)).toEqual(["user", "text", "text"]);
  expect(turnFolds(failing, false).size).toBe(0);
  // Without times there's nothing to count.
  const untimed = rows(turn(1).map((i) => (i.kind === "user" ? { ...i, at: undefined } : i)), false);
  expect(turnFolds(untimed, false).get("work-think-2")?.label).toBe("Worked");
});

test("a live thought reads as its heading, else its first sentence", () => {
  expect(liveThoughtLine("**Checking the auth flow**\n\nThe token *expires* early.")).toBe("Checking the auth flow");
  expect(liveThoughtLine("The token *expires* in `auth.ts`. Then retry.")).toBe("The token expires in auth.ts.");
  expect(liveThoughtLine("- see [the docs](http://x)")).toBe("see the docs");
});

test("a message to edit again gets its files and images back as attachments", () => {
  const draft = editDraft({
    kind: "user",
    id: "u",
    entry: 3,
    text: "look at these",
    images: ["data:image/jpeg;base64,/9j/", "not a data url"],
    files: [{ name: "notes.md", text: "héllo\n" }],
  });
  expect(draft).toEqual({
    text: "look at these",
    files: [
      { name: "notes.md", media_type: "text/plain", data: "aMOpbGxvCg==" },
      { name: "image-1.jpeg", media_type: "image/jpeg", data: "/9j/" },
    ],
  });
});

test("a model or effort switch shows before the message that asked for it, naming only what changed", () => {
  const answer = (id: number, model: string, effort?: string): Item => ({ kind: "assistant", id, text: "ok", thinking: "", tools: [], model, ...(effort ? { effort } : {}) });
  const out = rows(
    [
      { kind: "user", id: 1, text: "a" },
      answer(2, "gpt-5", "high"),
      { kind: "user", id: 3, text: "b" },
      answer(4, "gpt-5", "high"),
      { kind: "user", id: 5, text: "c" },
      answer(6, "claude-opus", "high"),
      { kind: "user", id: 7, text: "d" },
      answer(8, "claude-opus", "low"),
    ],
    false,
  );
  expect(out.map((r) => r.kind)).toEqual(["user", "text", "user", "text", "switch", "user", "text", "switch", "user", "text"]);
  const switches = out.filter((r) => r.kind === "switch");
  expect(switches.map((r) => switchLabel(r.from, r.to))).toEqual(["gpt-5 → claude-opus", "high → low"]);
  expect(switchLabel({ model: "a", effort: "high" }, { model: "b" })).toBe("a high → b no effort");
});

test("a context handoff names the model it came from and the one that took it, instead of a switch", () => {
  const answer = (id: number, model: string, extra: Partial<Extract<Item, { kind: "assistant" }>> = {}): Item => ({ kind: "assistant", id, text: "ok", thinking: "", tools: [], model, ...extra });
  const handoff: Item = { kind: "note", id: 3, text: "Context handoff", session: true, handoff: {} };
  const before = [{ kind: "user", id: 1, text: "a" } as Item, answer(2, "gpt-5.5"), handoff];
  const pending = rows([...before, { kind: "user", id: 4, text: "b" }], true).find((r) => r.kind === "note");
  expect(pending).toMatchObject({ handoff: { from: "gpt-5.5" } });
  expect(pending?.kind === "note" && pending.handoff?.to).toBeUndefined();

  const out = rows([...before, { kind: "user", id: 4, text: "b" }, answer(5, "claude-opus-5-5", { error: "The model call failed." })], false);
  expect(out.map((r) => r.kind)).toEqual(["user", "text", "note", "user", "text"]);
  expect(out[2]).toMatchObject({ handoff: { from: "gpt-5.5", to: "claude-opus-5-5", failed: true } });
});

test("a streaming answer, which has no effort until it's logged, isn't a switch", () => {
  const answer = (id: number, model: string, effort?: string, streaming?: true): Item =>
    ({ kind: "assistant", id, text: "ok", thinking: "", tools: [], model, ...(effort ? { effort } : {}), ...(streaming ? { streaming } : {}) });
  const kinds = (last: Item) => rows([{ kind: "user", id: 1, text: "a" }, answer(2, "gpt-5", "off"), { kind: "user", id: 3, text: "b" }, last], true);
  expect(kinds(answer(4, "gpt-5", undefined, true)).some((r) => r.kind === "switch")).toBe(false);
  const switched = kinds(answer(4, "claude-opus", undefined, true)).filter((r) => r.kind === "switch");
  expect(switched.map((r) => switchLabel(r.from, r.to))).toEqual(["gpt-5 off → claude-opus no effort"]);
});

test("tool call visibility: hide successful keeps failures, hide all keeps thoughts, zen keeps each turn's last answer", () => {
  const ok = bash("ok", "ls");
  const bad: ToolCall = { ...bash("bad", "make"), result: { entry: 0, isError: true, text: "boom" } };
  const all = rows(
    [
      { kind: "user", id: 1, text: "fix it" },
      { kind: "assistant", id: 2, text: "Looking.", thinking: "hmm", tools: [ok, bad] },
      { kind: "assistant", id: 4, text: "Fixed.", thinking: "", tools: [] },
      { kind: "user", id: 5, text: "and now?" },
      { kind: "assistant", id: 6, text: "Partly", thinking: "", tools: [], streaming: true },
    ],
    true,
  );
  const tools = (r: Row[]) => r.flatMap((x) => (x.kind === "work" ? x.entries.map((e) => (e.kind === "tool" ? e.call.callId : e.kind)) : []));
  expect(tools(visibleRows(all, "showAll", true))).toEqual(["thinking", "ok", "bad"]);
  expect(tools(visibleRows(all, "hideSuccessful", true))).toEqual(["thinking", "bad"]);
  expect(tools(visibleRows(all, "hideAll", true))).toEqual(["thinking"]);
  const zen = visibleRows(all, "zen", true);
  expect(zen.map((r) => (r.kind === "text" ? r.text : r.kind))).toEqual(["user", "Fixed.", "user", "Partly"]);
});

test("back-to-back messages of yours are a burst, and a steer after a steer leaves the label to the first", () => {
  const user = (id: string, steer?: "steer"): Row => ({ kind: "user", id, entry: 0, text: id, images: [], files: [], ...(steer ? { steer } : {}) });
  const out = bursts([user("a"), { kind: "text", id: "t", entry: 0, text: "ok", streaming: false }, user("b", "steer"), user("c", "steer"), user("d")]);
  const flags = out.map((r) => (r.kind === "user" ? [!!r.groupedWithPrevious, !!r.groupedWithNext, !!r.continuesSteer] : null));
  expect(flags).toEqual([[false, false, false], null, [false, true, false], [true, true, true], [true, false, false]]);
});
