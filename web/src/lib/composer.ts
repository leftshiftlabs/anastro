// The composer's text editing, as T3 Code's: recalling earlier prompts.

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
