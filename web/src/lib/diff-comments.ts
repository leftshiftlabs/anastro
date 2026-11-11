// T3 Code's review comments on a diff's lines (MIT; see THIRD_PARTY_NOTICES.md):
// reviewCommentContext.ts, for the lines a comment is on.
import type { FileDiffMetadata, SelectedLineRange, SelectionSide } from "@pierre/diffs";

type DiffLine = {
  change: "context" | "add" | "delete";
  oldLineNumber: number | null;
  newLineNumber: number | null;
  content: string;
};

const stripNewline = (value: string) => (value.endsWith("\n") ? value.slice(0, -1) : value);

/** The diff's rows as it shows them, with the unchanged lines between hunks when it has the whole file. */
function diffLines(fileDiff: FileDiffMetadata, expanded: boolean, slice?: { startIndex: number; endIndex: number }): DiffLine[] {
  const rows: DiffLine[] = [];
  let rowIndex = 0;
  let oldContextStart = 1;
  let newContextStart = 1;
  const pushRow = (row: DiffLine) => {
    if (!slice || (rowIndex >= slice.startIndex && rowIndex <= slice.endIndex)) rows.push(row);
    rowIndex += 1;
  };
  const pushContextGap = (oldStart: number, newStart: number, lineCount: number) => {
    const count = Math.max(0, lineCount);
    const firstOffset = slice ? Math.max(0, slice.startIndex - rowIndex) : 0;
    const lastOffset = slice ? Math.min(count - 1, slice.endIndex - rowIndex) : count - 1;
    for (let offset = firstOffset; offset <= lastOffset; offset += 1) {
      rows.push({
        change: "context",
        oldLineNumber: oldStart + offset,
        newLineNumber: newStart + offset,
        content: stripNewline(fileDiff.additionLines[newStart + offset - 1] ?? ""),
      });
    }
    rowIndex += count;
  };

  for (const hunk of fileDiff.hunks) {
    if (expanded) {
      const oldHunkStart = hunk.deletionStart + (hunk.deletionCount === 0 ? 1 : 0);
      const newHunkStart = hunk.additionStart + (hunk.additionCount === 0 ? 1 : 0);
      pushContextGap(oldContextStart, newContextStart, Math.min(oldHunkStart - oldContextStart, newHunkStart - newContextStart));
    }
    let oldLineNumber = hunk.deletionStart;
    let newLineNumber = hunk.additionStart;
    let deletionLineIndex = hunk.deletionLineIndex;
    let additionLineIndex = hunk.additionLineIndex;
    for (const segment of hunk.hunkContent) {
      if (segment.type === "context") {
        for (let i = 0; i < segment.lines; i += 1) {
          pushRow({
            change: "context",
            oldLineNumber,
            newLineNumber,
            content: stripNewline(fileDiff.additionLines[additionLineIndex] ?? fileDiff.deletionLines[deletionLineIndex] ?? ""),
          });
          oldLineNumber += 1;
          newLineNumber += 1;
          deletionLineIndex += 1;
          additionLineIndex += 1;
        }
        continue;
      }
      for (let i = 0; i < segment.deletions; i += 1) {
        pushRow({ change: "delete", oldLineNumber, newLineNumber: null, content: stripNewline(fileDiff.deletionLines[deletionLineIndex] ?? "") });
        oldLineNumber += 1;
        deletionLineIndex += 1;
      }
      for (let i = 0; i < segment.additions; i += 1) {
        pushRow({ change: "add", oldLineNumber: null, newLineNumber, content: stripNewline(fileDiff.additionLines[additionLineIndex] ?? "") });
        newLineNumber += 1;
        additionLineIndex += 1;
      }
    }
    oldContextStart = hunk.deletionStart + hunk.deletionCount;
    newContextStart = hunk.additionStart + hunk.additionCount;
    if (hunk.deletionCount === 0) oldContextStart += 1;
    if (hunk.additionCount === 0) newContextStart += 1;
  }

  if (expanded) {
    pushContextGap(
      oldContextStart,
      newContextStart,
      Math.min(fileDiff.deletionLines.length - oldContextStart + 1, fileDiff.additionLines.length - newContextStart + 1),
    );
  }
  return rows;
}

/** Which row of the diff shows a line on a side (or failing that, the other), or -1. */
function diffLineIndex(fileDiff: FileDiffMetadata, lineNumber: number, side: SelectionSide | undefined, expanded: boolean): number {
  const findOnSide = (selected: "left" | "right") => {
    let rowIndex = 0;
    let oldContextStart = 1;
    let newContextStart = 1;
    const findContext = (oldStart: number, newStart: number, lineCount: number) => {
      const count = Math.max(0, lineCount);
      const offset = lineNumber - (selected === "left" ? oldStart : newStart);
      return offset >= 0 && offset < count ? rowIndex + offset : -1;
    };
    for (const hunk of fileDiff.hunks) {
      if (expanded) {
        const oldContextEnd = hunk.deletionStart + (hunk.deletionCount === 0 ? 1 : 0);
        const newContextEnd = hunk.additionStart + (hunk.additionCount === 0 ? 1 : 0);
        const contextLines = Math.min(oldContextEnd - oldContextStart, newContextEnd - newContextStart);
        const found = findContext(oldContextStart, newContextStart, contextLines);
        if (found >= 0) return found;
        rowIndex += Math.max(0, contextLines);
      }
      let oldLineNumber = hunk.deletionStart;
      let newLineNumber = hunk.additionStart;
      for (const segment of hunk.hunkContent) {
        if (segment.type === "context") {
          const found = findContext(oldLineNumber, newLineNumber, segment.lines);
          if (found >= 0) return found;
          rowIndex += segment.lines;
          oldLineNumber += segment.lines;
          newLineNumber += segment.lines;
          continue;
        }
        if (selected === "left" && lineNumber >= oldLineNumber && lineNumber < oldLineNumber + segment.deletions) return rowIndex + lineNumber - oldLineNumber;
        rowIndex += segment.deletions;
        oldLineNumber += segment.deletions;
        if (selected === "right" && lineNumber >= newLineNumber && lineNumber < newLineNumber + segment.additions) return rowIndex + lineNumber - newLineNumber;
        rowIndex += segment.additions;
        newLineNumber += segment.additions;
      }
      oldContextStart = hunk.deletionStart + hunk.deletionCount;
      newContextStart = hunk.additionStart + hunk.additionCount;
      if (hunk.deletionCount === 0) oldContextStart += 1;
      if (hunk.additionCount === 0) newContextStart += 1;
    }
    if (!expanded) return -1;
    return findContext(
      oldContextStart,
      newContextStart,
      Math.min(fileDiff.deletionLines.length - oldContextStart + 1, fileDiff.additionLines.length - newContextStart + 1),
    );
  };
  const selected = side === "deletions" ? "left" : "right";
  const preferred = findOnSide(selected);
  return preferred >= 0 ? preferred : findOnSide(selected === "left" ? "right" : "left");
}

const marker = (change: DiffLine["change"]) => (change === "add" ? "+" : change === "delete" ? "-" : " ");

function sideRange(lines: DiffLine[], key: "oldLineNumber" | "newLineNumber") {
  const numbered = lines.filter((l) => l[key] !== null);
  return { start: numbered[0]?.[key] ?? 0, count: numbered.length };
}

/** What lines a selection covers, as the diff shows them: `+12`, `-3 to -5`, `7 to 9` (T3 Code's range label). */
function rangeLabel(lines: DiffLine[]): string {
  const first = lines[0];
  const last = lines.at(-1)!;
  const firstNumber = first.newLineNumber ?? first.oldLineNumber!;
  const lastNumber = last.newLineNumber ?? last.oldLineNumber!;
  const mark = marker(first.change).trim();
  const prefix = mark && lines.every((l) => l.change === first.change) ? mark : "";
  return firstNumber === lastNumber ? `${prefix}${firstNumber}` : `${prefix}${firstNumber} to ${prefix}${lastNumber}`;
}

export type DiffSelection = {
  /** The lines it spans, each row by the number it has on its side. */
  start: number;
  end: number;
  rangeLabel: string;
  /** The rows as a hunk of their own. */
  diff: string;
};

/** The rows of a diff a selection covers, as a hunk (T3 Code's buildDiffReviewComment), or null if it's off the diff. */
export function diffSelection(fileDiff: FileDiffMetadata, range: SelectedLineRange): DiffSelection | null {
  const expanded = !fileDiff.isPartial;
  const a = diffLineIndex(fileDiff, range.start, range.side, expanded);
  const b = diffLineIndex(fileDiff, range.end, range.endSide ?? range.side, expanded);
  if (a < 0 || b < 0) return null;
  const lines = diffLines(fileDiff, expanded, { startIndex: Math.min(a, b), endIndex: Math.max(a, b) });
  if (lines.length === 0) return null;
  const oldRange = sideRange(lines, "oldLineNumber");
  const newRange = sideRange(lines, "newLineNumber");
  const first = lines[0].newLineNumber ?? lines[0].oldLineNumber!;
  const last = lines.at(-1)!.newLineNumber ?? lines.at(-1)!.oldLineNumber!;
  return {
    start: Math.min(first, last),
    end: Math.max(first, last),
    rangeLabel: rangeLabel(lines),
    diff: [`@@ -${oldRange.start},${oldRange.count} +${newRange.start},${newRange.count} @@`, ...lines.map((l) => `${marker(l.change)}${l.content}`)].join("\n"),
  };
}
