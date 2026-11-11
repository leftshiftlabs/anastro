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

/** Text from an answer as it goes into a message, quoted (T3 Code's assistant quote, as text). */
export function quoteContext(text: string): string {
  const lines = text.trim().split("\n").map((l) => (l.trim() ? `> ${l}` : ">"));
  return `> Assistant quote:\n${lines.join("\n")}\n`;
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
