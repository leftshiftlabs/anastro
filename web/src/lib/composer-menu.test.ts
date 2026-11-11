import { expect, test } from "vitest";
import type { Thread } from "@/api/types";
import {
  type Command,
  detectTrigger,
  machineMention,
  machineOfLink,
  matchMachines,
  matchThreads,
  isClearCommand,
  parseSideCommand,
  rankFiles,
  replaceRange,
  searchCommands,
  threadMention,
  threadOfLink,
  threadOfUrl,
  threadUrl,
} from "./composer-menu";

test("the word before the caret opens a menu when it starts with @ or /", () => {
  expect(detectTrigger("see @src/a", 10)).toEqual({ kind: "mention", query: "src/a", start: 4, end: 10 });
  expect(detectTrigger("@", 1)).toEqual({ kind: "mention", query: "", start: 0, end: 1 });
  expect(detectTrigger("/pl", 3)).toEqual({ kind: "command", query: "pl", start: 0, end: 3 });
  expect(detectTrigger("a\n/mo", 5)).toEqual({ kind: "command", query: "mo", start: 2, end: 5 });
  // Up to the caret only.
  expect(detectTrigger("@abc", 2)).toEqual({ kind: "mention", query: "a", start: 0, end: 2 });
  expect(detectTrigger("mail a@b.c", 10)).toBeNull();
  expect(detectTrigger("@a b", 4)).toBeNull();
  // A path isn't a command, even with the caret before its second slash.
  expect(detectTrigger("/usr/bin", 8)).toBeNull();
  expect(detectTrigger("/usr/bin", 3)).toBeNull();
});

test("a replacement ending in a space takes the one after it", () => {
  expect(replaceRange("see @a and", 4, 6, "[a](a) ")).toEqual({ text: "see [a](a) and", cursor: 11 });
  expect(replaceRange("see @a", 4, 6, "[a](a) ")).toEqual({ text: "see [a](a) ", cursor: 11 });
  // Taking a word out takes its space.
  expect(replaceRange("/model rest", 0, 6, "")).toEqual({ text: "rest", cursor: 0 });
});

test("commands match by name, then by what they do; some only at the start", () => {
  const commands: Command[] = [
    { id: "model", description: "Switch response model for this thread" },
    { id: "compact", description: "Summarize the conversation" },
    { id: "new", description: "Start a new thread" },
  ];
  const ids = (q: string, atStart = true) => searchCommands(commands, q, atStart).map((c) => c.id);
  expect(ids("")).toEqual(["model", "compact", "new"]);
  expect(ids("", false)).toEqual(["model"]);
  expect(ids("p")).toEqual(["compact", "model"]);
  expect(ids("mdl")).toEqual(["model"]);
  expect(ids("zzz")).toEqual([]);
});

test("/clear and /side are whole messages; /btw is /side", () => {
  expect(isClearCommand(" /clear ")).toBe(true);
  expect(isClearCommand("/CLEAR")).toBe(true);
  expect(isClearCommand("/clear now")).toBe(false);
  expect(isClearCommand("please /clear")).toBe(false);
  expect(parseSideCommand("/side what does this do?\nbriefly")).toEqual({ question: "what does this do?\nbriefly" });
  expect(parseSideCommand("/btw  why?")).toEqual({ question: "why?" });
  expect(parseSideCommand("/side")).toEqual({ question: "" });
  expect(parseSideCommand("/sidebar")).toBeNull();
  expect(parseSideCommand("ask /side")).toBeNull();
  const commands: Command[] = [
    { id: "side", description: "Ask a side question in a new side chat" },
    { id: "clear", description: "Start a fresh session" },
  ];
  expect(searchCommands(commands, "", false)).toEqual([]);
});

test("files rank by their name, then their path", () => {
  const entries = [
    { name: "docs/notes/api.md", kind: "file" as const, size: 1 },
    { name: "src/api", kind: "dir" as const, size: 0 },
    { name: "src/api/client.ts", kind: "file" as const, size: 1 },
    { name: "src/rapid.ts", kind: "file" as const, size: 1 },
    { name: "README.md", kind: "file" as const, size: 1 },
  ];
  expect(rankFiles(entries, "api").map((e) => e.name)).toEqual(["src/api", "docs/notes/api.md", "src/rapid.ts", "src/api/client.ts"]);
  expect(rankFiles(entries, "").map((e) => e.name)).toEqual(entries.map((e) => e.name));
});

const t = (id: string, title: string, over: Partial<Thread> = {}) => ({ id, title, archived_at: null, status: "idle", ...over }) as Thread;

test("threads match by title, without this one or archived ones, and only for a query", () => {
  const threads = [t("t1", "Fix auth"), t("t2", "Auth flake"), t("t3", "Old auth", { archived_at: "2026-01-01T00:00:00Z" }), t("t4", "Deploy")];
  expect(matchThreads(threads, "auth", "t1").map((x) => x.id)).toEqual(["t2"]);
  expect(matchThreads(threads, "auth").map((x) => x.id)).toEqual(["t2", "t1"]);
  expect(matchThreads(threads, "")).toEqual([]);
});

test("a thread mention is a markdown link to its page", () => {
  const url = threadUrl("https://a.dev", "p1", "t2");
  expect(threadMention("Fix [auth]\n now", url)).toBe("[Fix \\[auth\\] now](https://a.dev/projects/p1/threads/t2)");
  expect(threadOfUrl(url)).toEqual({ project: "p1", thread: "t2" });
  expect(threadOfUrl("https://a.dev/projects/p1")).toBeNull();
});

test("a pasted link to a thread here is that thread", () => {
  expect(threadOfLink(" https://a.dev/projects/p1/threads/t2?panel=files#x\n", "https://a.dev")).toEqual({ project: "p1", thread: "t2" });
  expect(threadOfLink("https://b.dev/projects/p1/threads/t2", "https://a.dev")).toBeNull();
  expect(threadOfLink("see https://a.dev/projects/p1/threads/t2", "https://a.dev")).toBeNull();
});

test("machines match by name, only for a query; their mention reads back as the name", () => {
  const machines = [{ name: "auth-repro" }, { name: "bench" }, { name: "repro-2" }];
  expect(matchMachines(machines, "")).toEqual([]);
  expect(matchMachines(machines, "repro").map((m) => m.name)).toEqual(["repro-2", "auth-repro"]);
  expect(machineMention("box [2]")).toBe("[box \\[2\\]](machine:box%20%5B2%5D)");
  expect(machineOfLink("machine:box%20%5B2%5D")).toBe("box [2]");
  expect(machineOfLink("https://x.dev")).toBeNull();
});
