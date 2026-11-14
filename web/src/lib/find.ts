// Find in a thread, as T3 Code's thread find (MIT; see THIRD_PARTY_NOTICES.md):
// threadSearch.ts's case folding, threadFind.ts's counting and
// threadFindHighlights.ts's ranges over the rendered messages. T3 Code
// searches on its server; here the whole log is on the page already.
import { registerSensitiveStateCleanup } from "./account-generation";

/** Lowercase that keeps every character's length, so offsets still line up with the text. */
function fold(text: string): string {
  const lowered = text.toLowerCase().replace(/ς/g, "σ");
  if (lowered.length === text.length) return lowered;
  let out = "";
  for (const c of text) {
    const l = c.toLowerCase().replace(/ς/g, "σ");
    out += l.length === c.length ? l : c;
  }
  return out;
}

/** Where `query` occurs in `text`, ignoring case, without overlaps. */
export function findOccurrences(text: string, query: string): number[] {
  if (!text || !query) return [];
  const haystack = fold(text);
  const needle = fold(query);
  const out: number[] = [];
  for (let at = haystack.indexOf(needle); at !== -1; at = haystack.indexOf(needle, at + needle.length)) out.push(at);
  return out;
}

function clamp(index: number, total: number): number {
  if (total <= 0 || !Number.isFinite(index) || index < 0) return 0;
  return Math.min(Math.trunc(index), total - 1);
}

/** The match `delta` from `index`, wrapping around. */
export function stepFindIndex(index: number, total: number, delta: number): number {
  if (total <= 0) return 0;
  return (((clamp(index, total) + delta) % total) + total) % total;
}

/** "2/5", or "0/0" for none. */
export function formatFindCount(index: number, total: number): string {
  return total <= 0 ? "0/0" : `${clamp(index, total) + 1}/${total}`;
}

/** The parts of the timeline find looks in: your messages and the agent's answers. */
export const FIND_TEXT = "data-find-text";
/** Inside them, what it skips: a code block's header, the actions. */
export const FIND_IGNORE = "data-find-ignore";
/** Something that hides part of its text until it opens: a folded message. */
export const FIND_FOLD = "data-find-fold";

// Inline wrappers (a highlighter's token spans) mustn't split a phrase; blocks do.
const BLOCKS = new Set([
  "address", "article", "aside", "blockquote", "br", "dd", "details", "div", "dl", "dt", "figcaption", "figure", "footer",
  "h1", "h2", "h3", "h4", "h5", "h6", "header", "hr", "li", "main", "nav", "ol", "p", "pre", "section", "summary",
  "table", "tbody", "td", "th", "thead", "tr", "ul",
]);

/** Every match of `query` in `container`'s searchable text, in document order. */
export function findRanges(container: HTMLElement, query: string): Range[] {
  if (!query) return [];
  const ranges: Range[] = [];
  for (const scope of container.querySelectorAll(`[${FIND_TEXT}]`)) {
    if (scope.parentElement?.closest(`[${FIND_TEXT}]`)) continue;
    let text = "";
    let nodes: { node: Node; start: number; end: number }[] = [];
    const flush = () => {
      let first = 0;
      let last = 0;
      for (const at of findOccurrences(text, query)) {
        while (first < nodes.length && nodes[first].end <= at) first++;
        if (last < first) last = first;
        while (last < nodes.length && nodes[last].end < at + query.length) last++;
        const start = nodes[first];
        const end = nodes[last];
        if (!start || !end) continue;
        const range = container.ownerDocument.createRange();
        range.setStart(start.node, at - start.start);
        range.setEnd(end.node, at + query.length - end.start);
        ranges.push(range);
      }
      text = "";
      nodes = [];
    };
    const visit = (node: Node, inPre: boolean) => {
      const el = node.nodeType === Node.ELEMENT_NODE ? (node as Element) : null;
      if (el?.matches("svg")) return;
      if (el?.matches(`[${FIND_IGNORE}], [role="toolbar"], button`)) {
        flush();
        return;
      }
      const tag = el?.tagName.toLowerCase() ?? "";
      const block = BLOCKS.has(tag);
      if (block) flush();
      if (node.nodeType === Node.TEXT_NODE) {
        const value = node.nodeValue ?? "";
        const start = text.length;
        text += inPre ? value : value.replace(/\r?\n/g, " ");
        nodes.push({ node, start, end: text.length });
      }
      for (const child of node.childNodes) visit(child, inPre || tag === "pre");
      if (block) flush();
    };
    visit(scope, false);
    flush();
  }
  return ranges;
}

function rect(target: Range | Element): DOMRect | null {
  return typeof target.getBoundingClientRect === "function" ? target.getBoundingClientRect() : null;
}

/**
 * What keeps a match out of sight, innermost first: rows `hidden` in a
 * folded turn, and folds whose visible part it's below (all of them, where
 * there's no layout to tell).
 */
export function foldsHiding(range: Range, container: HTMLElement): Element[] {
  const out: Element[] = [];
  const selector = `[hidden], [${FIND_FOLD}]`;
  for (let f = range.startContainer.parentElement?.closest(selector); f && container.contains(f); f = f.parentElement?.closest(selector)) {
    if (f.hasAttribute("hidden")) {
      out.push(f);
      continue;
    }
    const r = rect(range);
    const box = rect(f);
    if (!r || !box || (r.height === 0 && box.height === 0) || r.bottom > box.bottom) out.push(f);
  }
  return out;
}

/** Scroll `scroller` so `range` is in view, a margin in from its edges (T3 Code's find navigation). Whether it moved. */
export function scrollToRange(range: Range, scroller: HTMLElement, margin = 96): boolean {
  const r = rect(range);
  const view = scroller.getBoundingClientRect();
  if (!r || r.height === 0) return false;
  const m = Math.min(margin, Math.max(0, (view.height - r.height) / 2));
  const delta = r.top < view.top + m ? r.top - view.top - m : r.bottom > view.bottom - m ? r.bottom - view.bottom + m : 0;
  if (Math.abs(delta) < 1) return false;
  scroller.scrollTop += delta;
  return true;
}

const HIGHLIGHT = "thread-find";
const ACTIVE = "thread-find-active";

/** Paint the matches with the CSS Custom Highlight API, where the browser has it. */
export function paintFind(ranges: Range[], active: Range | null) {
  if (typeof CSS === "undefined" || !CSS.highlights || typeof Highlight === "undefined") return;
  if (ranges.length === 0) {
    clearFind();
    return;
  }
  CSS.highlights.set(HIGHLIGHT, new Highlight(...ranges.filter((r) => r !== active)));
  CSS.highlights.set(ACTIVE, active ? new Highlight(active) : new Highlight());
}

export function clearFind() {
  if (typeof CSS === "undefined" || !CSS.highlights) return;
  CSS.highlights.delete(HIGHLIGHT);
  CSS.highlights.delete(ACTIVE);
}


// Opening find from elsewhere (the command palette, a sidebar search's
// match), as T3 Code's threadFindActionBus: each open thread's, by its ID.
type Opener = (query?: string) => void;
const openers = new Map<Opener, string | undefined>();
/** Find asked of a thread that isn't open yet: it opens when the thread does. */
let pending: { thread: string; query: string } | undefined;

registerSensitiveStateCleanup(() => {
  pending = undefined;
  clearFind();
});

/** Open find in the thread on screen, or in `thread` (with `query`) once it is. */
export function requestFind(query?: string, thread?: string) {
  const open = [...openers].filter(([, t]) => thread === undefined || t === thread);
  pending = open.length === 0 && thread !== undefined ? { thread, query: query ?? "" } : undefined;
  for (const [fn] of open) fn(query);
}

export function onFindRequest(open: Opener, thread?: string): () => void {
  openers.set(open, thread);
  if (pending && pending.thread === thread) {
    const { query } = pending;
    pending = undefined;
    open(query);
  }
  return () => void openers.delete(open);
}
