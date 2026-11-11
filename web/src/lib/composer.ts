// The composer's text editing, as T3 Code's: recalling earlier prompts, long prompts and pastes, lists.

/** Where ↑ left you in the prompts you sent: which one, and its text, to tell whether you've edited it since. */
export type HistoryPosition = { index: number; recalled: string };

/** Your prompts, oldest first, as ↑ recalls them: trimmed, without empty ones or a repeat of the one before. */
export function historyEntries(messages: readonly string[]): string[] {
  const out: string[] = [];
  for (const m of messages) {
    const prompt = m.trim();
    if (prompt && out[out.length - 1] !== prompt) out.push(prompt);
  }
  return out;
}

/**
 * One step through the prompts you sent (T3 Code's stepComposerPromptHistory):
 * ↑ from an empty composer or a recalled prompt goes back one, ↓ forward one
 * and past the newest to an empty composer. None when there's nowhere to go,
 * or the composer has your own text in it.
 */
export function stepHistory(input: {
  direction: "backward" | "forward";
  entries: readonly string[];
  position: HistoryPosition | null;
  current: string;
}): { position: HistoryPosition | null; prompt: string } | null {
  const { entries, position, current } = input;
  const active =
    position && position.recalled === current
      ? entries[position.index] === position.recalled
        ? position.index
        : entries.lastIndexOf(position.recalled)
      : -1;
  if (input.direction === "backward") {
    if (active < 0 && current.length > 0) return null;
    const index = active < 0 ? entries.length - 1 : active - 1;
    if (index < 0) return null;
    return { position: { index, recalled: entries[index] }, prompt: entries[index] };
  }
  if (active < 0) return null;
  const index = active + 1;
  if (index >= entries.length) return { position: null, prompt: "" };
  return { position: { index, recalled: entries[index] }, prompt: entries[index] };
}

/** The caret is on the first line (`start`) or the last (`end`), with nothing selected. */
export function caretOnEdge(value: string, start: number, end: number, edge: "start" | "end"): boolean {
  if (start !== end) return false;
  return edge === "start" ? !value.slice(0, start).includes("\n") : !value.slice(end).includes("\n");
}

/**
 * The longest prompt the composer sends, T3 Code's (PROVIDER_SEND_TURN_MAX_INPUT_CHARS):
 * the API takes any length up to its 32 MiB body, but a model's context
 * doesn't, and a long text goes better as a file.
 */
export const MAX_PROMPT_CHARS = 120_000;

/** Why a prompt is too long to send, if it is (T3 Code's prompt length validation). */
export function promptLengthError(prompt: string): string | null {
  const over = prompt.trim().length - MAX_PROMPT_CHARS;
  if (over <= 0) return null;
  return `Prompt is ${over.toLocaleString("en-US")} character${over === 1 ? "" : "s"} over the ${MAX_PROMPT_CHARS.toLocaleString("en-US")}-character limit. Shorten or split it before sending.`;
}

/** A paste this large goes in as a file, not into the text (T3 Code's PASTED_TEXT_ATTACHMENT_THRESHOLD_BYTES). */
export const PASTE_AS_FILE_BYTES = 32 * 1024;

/** A paste that goes in as a file: 32 KiB or more of text, counted in UTF-8. */
export function pasteAsFile(text: string): boolean {
  return text.length >= PASTE_AS_FILE_BYTES || new TextEncoder().encode(text).byteLength >= PASTE_AS_FILE_BYTES;
}

/** `pasted-text.txt`, or `pasted-text-2.txt` and on when the draft has it. */
export function pastedTextName(names: readonly string[]): string {
  const have = new Set(names.map((n) => n.toLowerCase()));
  if (!have.has("pasted-text.txt")) return "pasted-text.txt";
  for (let n = 2; ; n++) if (!have.has(`pasted-text-${n}.txt`)) return `pasted-text-${n}.txt`;
}

/** ⌘⇧V (Ctrl+Shift+V elsewhere): paste as text, however long. */
export function isPasteAsText(e: Pick<KeyboardEvent, "key" | "metaKey" | "ctrlKey" | "altKey" | "shiftKey">, mac: boolean): boolean {
  return e.key.toLowerCase() === "v" && e.shiftKey && !e.altKey && (mac ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey);
}

/** What sends (T3 Code's sendShortcut): Enter; ⌘Enter once the prompt has several lines; or always ⌘Enter. */
export type SendKey = "enter" | "mod-enter-multiline" | "mod-enter";

/** Whether this prompt needs ⌘ (Ctrl elsewhere) with Enter to send, Enter alone breaking the line (T3 Code's composerRequiresModifier). */
export function requiresModifier(sendKey: SendKey, prompt: string): boolean {
  return sendKey === "mod-enter" || (sendKey === "mod-enter-multiline" && /[\r\n]/.test(prompt));
}

/**
 * What Enter does in the composer (T3 Code's resolveComposerSendAction):
 * `send`, the thread's follow-up while it works; `alternate`, ⌘Enter's other
 * follow-up; `interrupt`, ⌥Enter's; `background`, a new thread started
 * without leaving its draft (⌘Enter there, or ⌘⌥Enter); `send-and-new`,
 * ⌘⌥Enter in a thread, then a new thread's draft. None: a new line, or not Enter.
 */
export function enterAction(
  e: Pick<KeyboardEvent, "key" | "shiftKey" | "altKey" | "metaKey" | "ctrlKey" | "isComposing">,
  o: { sendKey: SendKey; prompt: string; running?: boolean; draft?: boolean; editing?: boolean },
): "send" | "alternate" | "interrupt" | "background" | "send-and-new" | null {
  if (e.key !== "Enter" || e.shiftKey || e.isComposing) return null;
  const mod = e.metaKey || e.ctrlKey;
  const needsMod = requiresModifier(o.sendKey, o.prompt);
  if (o.editing) return needsMod && !mod ? null : "send";
  if (mod && e.altKey) return o.draft ? "background" : "send-and-new";
  if (e.altKey && o.running) return "interrupt";
  if (mod && o.running) return "alternate";
  if (mod && o.draft && !needsMod) return "background";
  if (needsMod && !mod) return null;
  return "send";
}

export type PageKey = "PageUp" | "PageDown";

/**
 * PageUp or PageDown in the composer that scrolls the timeline (T3 Code's
 * getTimelinePageScrollKey): without modifiers, and once the composer itself
 * can't scroll that way.
 */
export function timelinePageKey(
  e: Pick<KeyboardEvent, "key" | "altKey" | "ctrlKey" | "metaKey" | "shiftKey" | "isComposing">,
  box: { scrollTop: number; scrollHeight: number; clientHeight: number },
): PageKey | null {
  if (e.key !== "PageUp" && e.key !== "PageDown") return null;
  if (e.altKey || e.ctrlKey || e.metaKey || e.shiftKey || e.isComposing) return null;
  const max = Math.max(0, box.scrollHeight - box.clientHeight);
  const top = Math.min(max, Math.max(0, box.scrollTop));
  const boxCanScroll = e.key === "PageUp" ? top > 1 : top < max - 1;
  return boxCanScroll ? null : e.key;
}

/** An edit to the composer's text: `replacement` for `[start, end)`. */
export type TextEdit = { start: number; end: number; replacement: string };

type ListMarker =
  | { kind: "ordered"; indent: string; number: string; delimiter: string }
  | { kind: "task"; indent: string }
  | { kind: "bullet"; indent: string; bullet: string };

function listMarker(line: string): { marker: ListMarker; end: number } | null {
  const indent = /^[ \t]*/.exec(line)?.[0] ?? "";
  const rest = line.slice(indent.length);
  const ordered = /^(\d+)([.)])(?:[ \t]+|\s*$)/.exec(rest);
  if (ordered) return { marker: { kind: "ordered", indent, number: ordered[1], delimiter: ordered[2] }, end: indent.length + ordered[0].length };
  const task = /^-\s\[[ xX]\](?:[ \t]+|\s*$)/.exec(rest);
  if (task) return { marker: { kind: "task", indent }, end: indent.length + task[0].length };
  const bullet = /^([-*+])(?:[ \t]+|\s*$)/.exec(rest);
  if (bullet) return { marker: { kind: "bullet", indent, bullet: bullet[1] }, end: indent.length + bullet[0].length };
  return null;
}

function nextMarker(m: ListMarker): string {
  if (m.kind === "task") return `${m.indent}- [ ] `;
  if (m.kind === "bullet") return `${m.indent}${m.bullet} `;
  const n = Number.parseInt(m.number, 10);
  const next = Number.isSafeInteger(n) ? String(n + 1).padStart(m.number.length, "0") : m.number;
  return `${m.indent}${next}${m.delimiter} `;
}

function lineAt(value: string, cursor: number) {
  const start = value.lastIndexOf("\n", cursor - 1) + 1;
  const end = value.indexOf("\n", cursor);
  return { start, end: end < 0 ? value.length : end };
}

/**
 * A new line in a list item starts the next item (T3 Code's
 * listContinuationForEnter): `- `, `- [ ] `, or the next number. In an empty
 * item it ends the list instead, taking the marker away.
 */
export function listContinuation(value: string, cursor: number): TextEdit | null {
  const line = lineAt(value, cursor);
  const parsed = listMarker(value.slice(line.start, line.end));
  if (!parsed) return null;
  const markerEnd = line.start + parsed.end;
  if (cursor < markerEnd) return null;
  if (value.slice(markerEnd, line.end).trim() === "") return { start: line.start, end: Math.max(cursor, markerEnd), replacement: "" };
  return { start: cursor, end: cursor, replacement: `\n${nextMarker(parsed.marker)}` };
}

/** Tab in a list item indents it two spaces (T3 Code's listIndentForTab). */
export function listIndent(value: string, start: number, end: number): TextEdit | null {
  if (start !== end) return null;
  const line = lineAt(value, start);
  if (!listMarker(value.slice(line.start, line.end))) return null;
  return { start: line.start, end: line.start, replacement: "  " };
}
