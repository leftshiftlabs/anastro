// The composer's `@` and `/` menus, after T3 Code's (MIT; see THIRD_PARTY_NOTICES.md):
// composer-logic's detectComposerTrigger and replaceTextRange, its slash
// command search, and its path and thread mention matching.
import type { FsDirEntry, Thread } from "@/api/types";

/** `@` mentions a file or a thread; `/` runs a command. */
export type TriggerKind = "mention" | "command";

/** What's typed at the caret that opens a menu: the `@` or `/` word up to it, `[start, end)`. */
export type Trigger = { kind: TriggerKind; query: string; start: number; end: number };

const isSpace = (c: string | undefined) => c === " " || c === "\n" || c === "\t" || c === "\r";

/**
 * The menu the word before the caret opens, if any (T3 Code's
 * detectComposerTrigger): `@` and what follows it, or `/` and a command's
 * name. A second `/` in the word makes it a path, not a command.
 */
export function detectTrigger(text: string, cursor: number): Trigger | null {
  const end = Math.max(0, Math.min(text.length, cursor));
  let start = end;
  while (start > 0 && !isSpace(text[start - 1])) start--;
  const word = text.slice(start, end);
  if (word.startsWith("/")) {
    let wordEnd = end;
    while (wordEnd < text.length && !isSpace(text[wordEnd])) wordEnd++;
    if (text.slice(start + 1, wordEnd).includes("/")) return null;
    return { kind: "command", query: word.slice(1), start, end };
  }
  if (word.startsWith("@")) return { kind: "mention", query: word.slice(1), start, end };
  return null;
}

/**
 * `text` with `[start, end)` replaced, and the caret after the replacement. One
 * ending in a space takes the space already after the range, so there's never
 * two (T3 Code's extendReplacementRangeForTrailingSpace).
 */
export function replaceRange(text: string, start: number, end: number, replacement: string): { text: string; cursor: number } {
  const until = (replacement === "" || replacement.endsWith(" ")) && text[end] === " " ? end + 1 : end;
  return { text: text.slice(0, start) + replacement + text.slice(until), cursor: start + replacement.length };
}

/** How well `value` matches `query`, lower better: whole, prefix, at a word, inside, then its letters in order. None when it doesn't. */
export function matchScore(value: string, query: string): number | null {
  const v = value.toLowerCase();
  const q = query.toLowerCase();
  if (!q || v === q) return 0;
  if (v.startsWith(q)) return 1;
  const at = v.indexOf(q);
  if (at > 0) return /[\s\-_/.]/.test(v[at - 1]) ? 2 : 3;
  let i = 0;
  for (const c of v) if (c === q[i]) i++;
  return i === q.length ? 4 : null;
}

/** `items` that match, best first, in their order between equals. */
function rank<T>(items: readonly T[], score: (item: T) => number | null): T[] {
  return items
    .map((item, i) => ({ item, i, s: score(item) }))
    .filter((r): r is { item: T; i: number; s: number } => r.s !== null)
    .sort((a, b) => a.s - b.s || a.i - b.i)
    .map((r) => r.item);
}

/**
 * The composer's `/` commands: T3 Code's `/model`, `/side` (and `/btw`) and
 * `/clear`, and ours for its effort picker, compacting and a new thread.
 */
export type CommandId = "model" | "effort" | "side" | "btw" | "clear" | "compact" | "new";

export type Command = { id: CommandId; description: string; disabled?: boolean };

/** What only starts a message, as T3 Code's provider commands and `/clear`. */
const START_ONLY: ReadonlySet<CommandId> = new Set(["side", "btw", "clear", "compact", "new"]);

/** `/clear` as the whole message (T3 Code's isClearComposerCommand). */
export const isClearCommand = (text: string) => /^\/clear\s*$/i.test(text.trim());

/** `/side [question]`, or `/btw [question]`, as the whole message (T3 Code's parseSideChatCommand). */
export function parseSideCommand(text: string): { question: string } | null {
  const m = /^\/(?:side|btw)(?:\s+([\s\S]*))?$/i.exec(text.trim());
  return m ? { question: m[1]?.trim() ?? "" } : null;
}

/**
 * The commands for `/query`, best first (T3 Code's searchSlashCommandItems):
 * by name, letters in order counting, then by what they do. Away from the
 * message's start, only those that work there.
 */
export function searchCommands(commands: readonly Command[], query: string, atStart: boolean): Command[] {
  const q = query.trim().replace(/^\/+/, "");
  return rank(
    commands.filter((c) => atStart || !START_ONLY.has(c.id)),
    (c) => {
      const byName = matchScore(c.id, q);
      if (byName !== null) return byName;
      const byWhat = matchScore(c.description, q);
      return byWhat !== null && byWhat < 4 ? 20 + byWhat : null;
    },
  );
}

/** The most files the menu lists (T3 Code's COMPOSER_PATH_SEARCH_LIMIT). */
export const MENTION_FILE_LIMIT = 80;

/**
 * Files and folders for `@query`, by their path: a match in the name before
 * one in the path, and only by letters in order within the name.
 */
export function rankFiles(entries: readonly FsDirEntry[], query: string): FsDirEntry[] {
  const q = query.trim();
  return rank(entries, (e) => {
    const name = e.name.slice(e.name.lastIndexOf("/") + 1);
    const byName = matchScore(name, q);
    if (byName !== null) return byName;
    return e.name.toLowerCase().includes(q.toLowerCase()) ? 10 : null;
  }).slice(0, MENTION_FILE_LIMIT);
}

/** The most threads the menu lists (T3 Code's COMPOSER_THREAD_RESULT_LIMIT). */
export const MENTION_THREAD_LIMIT = 5;

/**
 * The project's threads for `@query`, by their title, without the one you're
 * in or archived ones. Bare `@` lists files only, as T3 Code's.
 */
export function matchThreads(threads: readonly Thread[], query: string, exclude?: string): Thread[] {
  const q = query.trim();
  if (!q) return [];
  return rank(
    threads.filter((t) => t.id !== exclude && !t.archived_at && t.status !== "archived"),
    (t) => matchScore(t.title, q),
  ).slice(0, MENTION_THREAD_LIMIT);
}

/**
 * The thread's machines for `@query`, by name (T3 Code's matchComposerEnvironmentItems):
 * like threads, only for a query, so bare `@` stays a file picker.
 */
export function matchMachines<M extends { name: string }>(machines: readonly M[], query: string): M[] {
  const q = query.trim();
  if (!q) return [];
  return rank(machines, (m) => matchScore(m.name, q));
}

/** A machine as a link the agent reads, `machine:` and its name, as its tools take it. */
export const machineMention = (name: string) => `[${name.replace(/[\\[\]]/g, "\\$&")}](machine:${encodeURIComponent(name)})`;

/** The machine a `machine:` link names. */
export function machineOfLink(href: string): string | null {
  const m = /^machine:(.+)$/.exec(href);
  if (!m) return null;
  try {
    return decodeURIComponent(m[1]);
  } catch {
    return m[1];
  }
}

/** Where a thread opens in the UI. */
export const threadUrl = (origin: string, project: string, thread: string) => `${origin}/projects/${project}/threads/${thread}`;

/** A thread as a markdown link to it, named for its title, as the agent reads it. */
export function threadMention(title: string, url: string): string {
  const label = title.replace(/\s+/g, " ").trim().replace(/[\\[\]]/g, "\\$&") || "Thread";
  return `[${label}](${url})`;
}

/** The thread a link is to, if it's to a thread's page. */
export function threadOfUrl(url: string): { project: string; thread: string } | null {
  const m = /^https?:\/\/[^/\s]+\/projects\/([^/\s?#]+)\/threads\/([^/\s?#]+)$/.exec(url);
  return m ? { project: m[1], thread: m[2] } : null;
}

/** The thread a pasted link opens here, if that's all the paste is: a thread's Copy link, say. */
export function threadOfLink(text: string, origin: string): { project: string; thread: string } | null {
  let url: URL;
  try {
    url = new URL(text.trim());
  } catch {
    return null;
  }
  return url.origin === origin ? threadOfUrl(url.origin + url.pathname) : null;
}
