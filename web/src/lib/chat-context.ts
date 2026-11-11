import { machineOfLink, threadOfUrl } from "./composer-menu";
import { useUi } from "./store";

/** `text` fenced, the fence longer than any run of backticks in it so the block holds it whole (T3 Code's formatReviewCommentFence). */
export function fence(text: string, language = ""): string {
  const longest = Math.max(0, ...Array.from(text.matchAll(/`+/g), (m) => m[0].length));
  const marks = "`".repeat(Math.max(3, longest + 1));
  return `${marks}${language}\n${text}\n${marks}`;
}

/** A file's fence language, from its extension or a dotfile's name; `text` without either (T3 Code's inferReviewCommentFenceLanguage). */
export function fenceLanguage(path: string): string {
  const name = path.slice(path.lastIndexOf("/") + 1).toLowerCase();
  const dot = name.lastIndexOf(".");
  if (dot > 0 && dot < name.length - 1) return name.slice(dot + 1);
  if (name.startsWith(".") && name.length > 1) return name.slice(1);
  return "text";
}

/** Lines from a terminal, a file or a diff as they go into a message: where they're from, then their text fenced. */
export function codeContext(source: string, start: number, end: number, text: string, language = ""): string {
  const lines = start === end ? `line ${start}` : `lines ${start}-${end}`;
  return `${source} ${lines}:\n${fence(text, language)}\n`;
}

/** The most of an answer a quote takes (T3 Code's ASSISTANT_CITATION_MAX_TEXT_LENGTH). */
export const MAX_QUOTE_CHARS = 8_000;

/** The longest comment on a quote (T3 Code's ASSISTANT_CITATION_MAX_COMMENT_LENGTH). */
export const MAX_COMMENT_CHARS = 8_000;

/**
 * Text from an answer as it goes into a message, quoted (T3 Code's assistant
 * citation, as text): the entry it's from, for "Go to source", and your
 * comment on it after it.
 */
export function quoteContext(text: string, entry?: number, comment?: string): string {
  const lines = text.trim().split("\n").map((l) => (l.trim() ? `> ${l}` : ">"));
  const quote = `> Assistant quote${entry !== undefined ? ` (entry ${entry})` : ""}:\n${lines.join("\n")}\n`;
  return comment?.trim() ? `${quote}\n${comment.trim()}\n` : quote;
}

/** What a dragged file carries for the chat to drop in as a mention (T3 Code's COMPOSER_MENTION_DRAG_TYPE). */
export const MENTION_TYPE = "application/x-anastro-mention";

/** A file or folder as a markdown link to its path, named for its last part (T3 Code's serializeComposerFileLink). */
export function fileMention(path: string): string {
  const clean = path.replace(/\/+$/, "");
  const name = clean.slice(clean.lastIndexOf("/") + 1).replace(/[\\[\]]/g, "\\$&");
  return `[${name}](${clean.replace(/[\s()<>%]/g, (c) => `%${c.charCodeAt(0).toString(16).toUpperCase().padStart(2, "0")}`)})`;
}

/** Add mentions to the end of a draft, in its line, a space after them for what you type next. */
export function addMention(key: string, mention: string) {
  const ui = useUi.getState();
  const draft = ui.drafts[key] ?? "";
  ui.setDraft(key, `${draft}${draft === "" || /\s$/.test(draft) ? "" : " "}${mention} `);
}

/** Take a mention back out of a draft, and a space beside it. */
export function removeMention(key: string, mention: string) {
  const ui = useUi.getState();
  const draft = ui.drafts[key] ?? "";
  const at = draft.indexOf(mention);
  if (at < 0) return;
  const end = at + mention.length;
  const [start, until] = draft[end] === " " ? [at, end + 1] : draft[at - 1] === " " ? [at - 1, end] : [at, end];
  ui.setDraft(key, draft.slice(0, start) + draft.slice(until));
}

/** Add a block to the end of a draft, its own paragraph. */
export function addToDraft(key: string, block: string) {
  const ui = useUi.getState();
  const draft = ui.drafts[key] ?? "";
  const gap = draft === "" ? "" : draft.endsWith("\n\n") ? "" : draft.endsWith("\n") ? "\n" : "\n\n";
  ui.setDraft(key, `${draft}${gap}${block}`);
}

/** Take a block back out of a draft, and the blank lines it leaves. */
export function removeFromDraft(key: string, block: string) {
  const ui = useUi.getState();
  const draft = ui.drafts[key] ?? "";
  const at = draft.indexOf(block);
  if (at < 0) return;
  const before = draft.slice(0, at).replace(/\n+$/, "");
  const after = draft.slice(at + block.length).replace(/^\n+/, "");
  ui.setDraft(key, before && after ? `${before}\n\n${after}` : before + after);
}

/** A message's text, and the context in it, in order. */
export type ContextSegment =
  | { kind: "text"; text: string }
  | { kind: "code"; raw: string; source: string; start: number; end: number; language: string; code: string }
  | { kind: "quote"; raw: string; text: string; entry?: number };

const CONTEXT_BLOCK = /^(.+) (?:line (\d+)|lines (\d+)-(\d+)):\n(`{3,})([^`\s]*)\n([\s\S]*?)\n\5$|^> Assistant quote(?: \(entry (\d+)\))?:((?:\n>(?: [^\n]*)?)*)$/gm;

/** The context blocks in a message, as `codeContext` and `quoteContext` write them, between its text. */
export function parseContext(text: string): ContextSegment[] {
  const out: ContextSegment[] = [];
  let at = 0;
  for (const m of text.matchAll(CONTEXT_BLOCK)) {
    if (m.index > at) out.push({ kind: "text", text: text.slice(at, m.index) });
    if (m[1] !== undefined) {
      const start = Number(m[2] ?? m[3]);
      out.push({ kind: "code", raw: m[0], source: m[1], start, end: Number(m[2] ?? m[4]), language: m[6], code: m[7] });
    } else {
      const lines = m[9].split("\n").slice(1).map((l) => l.replace(/^> ?/, ""));
      out.push({ kind: "quote", raw: m[0], text: lines.join("\n"), ...(m[8] ? { entry: Number(m[8]) } : {}) });
    }
    at = m.index + m[0].length;
  }
  if (at < text.length) out.push({ kind: "text", text: text.slice(at) });
  return out;
}

/**
 * The file a link points at, and the line it cites, if it's to a path rather
 * than a URL (T3 Code's markdown file links): `src/a.ts`, `src/a.ts:12`,
 * `src/a.ts:12:3` or `src/a.ts#L12`, encoded as `fileMention` writes it.
 */
export function fileLinkTarget(href: string): { path: string; line?: number } | null {
  if (!href || /^(?:[a-z][a-z\d+.-]*:|#|\/\/|\?)/i.test(href)) return null;
  let raw = href;
  try {
    raw = decodeURIComponent(href);
  } catch {
    // Kept as written.
  }
  const m = /^(.*?)(?:#L(\d+)(?:C\d+)?(?:-L?\d+(?:C\d+)?)?|:(\d+)(?::\d+)?(?:-\d+)?)$/.exec(raw);
  const path = (m ? m[1] : raw).replace(/\/+$/, "") || "/";
  const line = m ? Number(m[2] ?? m[3]) : undefined;
  return line ? { path, line } : { path };
}

export type MentionSegment =
  | { kind: "text"; text: string }
  | { kind: "mention"; raw: string; label: string; path: string }
  | { kind: "thread"; raw: string; label: string; project: string; thread: string }
  | { kind: "machine"; raw: string; label: string; machine: string };

const MENTION = /\[((?:\\.|[^\\\]\n])+)\]\(([^()\s]+)\)/g;

/**
 * The mentions in text, between it: of files as `fileMention` writes them,
 * links to a relative path, and of threads as `threadMention` does.
 */
export function splitMentions(text: string): MentionSegment[] {
  const out: MentionSegment[] = [];
  let at = 0;
  for (const m of text.matchAll(MENTION)) {
    const thread = threadOfUrl(m[2]);
    const machine = machineOfLink(m[2]);
    if (machine) {
      if (m.index > at) out.push({ kind: "text", text: text.slice(at, m.index) });
      at = m.index + m[0].length;
      out.push({ kind: "machine", raw: m[0], label: m[1].replace(/\\(.)/g, "$1"), machine });
      continue;
    }
    if (!thread && /^(?:[a-z][a-z\d+.-]*:|#|\/\/)/i.test(m[2])) continue;
    if (m.index > at) out.push({ kind: "text", text: text.slice(at, m.index) });
    at = m.index + m[0].length;
    if (thread) {
      out.push({ kind: "thread", raw: m[0], label: m[1].replace(/\\(.)/g, "$1"), ...thread });
      continue;
    }
    let path = m[2];
    try {
      path = decodeURIComponent(path);
    } catch {
      // Kept as written.
    }
    out.push({ kind: "mention", raw: m[0], label: m[1].replace(/\\(.)/g, "$1"), path });
  }
  if (at < text.length) out.push({ kind: "text", text: text.slice(at) });
  return out;
}
