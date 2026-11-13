// T3 Code's context chips (MIT; see THIRD_PARTY_NOTICES.md): components/ContextChip.tsx,
// contextChipParts.tsx and chat/MessagesTimeline.tsx's user message context, over the
// context a message carries as text (lib/chat-context.ts).
import { ArrowUpRightIcon, MessageCircleIcon, QuoteIcon, SquareTerminalIcon, XIcon } from "lucide-react";
import { type ReactNode, useState } from "react";
import { type ContextSegment, fence, type MentionSegment, parseContext, removeFromDraft, removeMention, splitMentions } from "@/lib/chat-context";
import { useUi } from "@/lib/store";
import { Button } from "../ui/button";
import { Popover, PopoverClose, PopoverPopup, PopoverTitle, PopoverTrigger } from "../ui/popover";
import { Markdown } from "./markdown";
import { chip, MachineMentionChip, MentionChip, ThreadChip } from "./markdown-links";

type Block = Exclude<ContextSegment, { kind: "text" }>;

const basename = (path: string) => path.slice(path.lastIndexOf("/") + 1);

/** What a block's chip says: the file and its lines, the terminal and its lines, or the start of a quote. */
export function contextLabel(b: Block): string {
  if (b.kind === "quote") {
    const line = b.text.replace(/\s+/g, " ").trim();
    return line.length > 48 ? `${line.slice(0, 47)}…` : line || "Quote";
  }
  const lines = b.start === b.end ? `L${b.start}` : `L${b.start}-${b.end}`;
  return `${b.language ? basename(b.source) : b.source} ${lines}`;
}

function blockKind(b: Block) {
  return b.kind === "quote" ? "citation" : b.language ? "review-comment" : "terminal";
}

function BlockIcon({ block }: { block: Block }) {
  if (block.kind === "quote") return <QuoteIcon aria-hidden="true" />;
  return block.language ? <MessageCircleIcon aria-hidden="true" /> : <SquareTerminalIcon aria-hidden="true" />;
}

/** A context block as a chip that opens to show what it holds (T3 Code's UserMessageContextPopover). */
function BlockChip({ block, after }: { block: Block; after?: ReactNode }) {
  const label = contextLabel(block);
  const what = block.kind === "quote" ? "Assistant quote" : block.language ? "Lines" : "Terminal lines";
  return (
    <span className={chip({ kind: blockKind(block) })}>
      <Popover>
        <PopoverTrigger
          render={<button type="button" className="inline-flex min-w-0 max-md:min-h-11 cursor-pointer items-center gap-[0.33em]" aria-label={`${what}, ${label}. Show details`} />}
        >
          <BlockIcon block={block} />
          <span className="block min-w-0 truncate leading-tight">{label}</span>
        </PopoverTrigger>
        <PopoverPopup side="top" width="lg" padding="compact">
          <PopoverTitle className="sr-only">{`${what}, ${label}`}</PopoverTitle>
          {block.kind === "quote" ? (
            <div className="flex flex-col items-start gap-3">
              <div className="max-h-72 overflow-y-auto border-l-2 ps-3 text-sm whitespace-pre-wrap text-muted-foreground">{block.text}</div>
              {block.entry !== undefined && <GoToSource entry={block.entry} />}
            </div>
          ) : (
            <div className="max-h-96 min-w-0 overflow-y-auto">
              <div className="text-xs font-medium text-foreground">{block.source}</div>
              <div className="text-2xs text-muted-foreground">{block.start === block.end ? `Line ${block.start}` : `Lines ${block.start} to ${block.end}`}</div>
              <Markdown text={fence(block.code, block.language || "text")} />
            </div>
          )}
        </PopoverPopup>
      </Popover>
      {after}
    </span>
  );
}

/** The answer a quote is from, on the page. */
const sourceOf = (entry: number) => document.querySelector<HTMLElement>(`[data-assistant-text="${entry}"]`);

/**
 * Scroll to the answer a quote is from and mark it a moment (T3 Code's
 * citation "Go to source"); not while it isn't on the page, an older one
 * not loaded or rolled back.
 */
function GoToSource({ entry }: { entry: number }) {
  const [found] = useState(() => !!sourceOf(entry));
  return (
    <PopoverClose
      render={<Button variant="outline" size="sm" disabled={!found} />}
      onClick={() => {
        const source = sourceOf(entry);
        if (!source) return;
        source.scrollIntoView({ block: "center", behavior: "smooth" });
        source.classList.add("citation-source-flash");
        setTimeout(() => source.classList.remove("citation-source-flash"), 1600);
      }}
    >
      <ArrowUpRightIcon aria-hidden="true" />
      {found ? "Go to source" : "Source not loaded"}
    </PopoverClose>
  );
}

type Mention = Exclude<MentionSegment, { kind: "text" }>;

function MentionSegmentChip({ mention: m, after }: { mention: Mention; after?: ReactNode }) {
  if (m.kind === "machine") return <MachineMentionChip label={m.label} machine={m.machine} after={after} />;
  return m.kind === "thread" ? (
    <ThreadChip label={m.label} project={m.project} thread={m.thread} after={after} />
  ) : (
    <MentionChip label={m.label} path={m.path} after={after} />
  );
}

function RemoveButton({ label, onClick }: { label: string; onClick(): void }) {
  return (
    <button
      type="button"
      aria-label={`Remove ${label}`}
      onClick={onClick}
      className="ml-[0.17em] inline-flex size-[1.17em] max-md:min-h-11 max-md:min-w-11 shrink-0 cursor-pointer items-center justify-center rounded-sm hover:bg-(--context-chip-accent)/17"
    >
      <XIcon className="size-[0.85em]!" />
    </button>
  );
}

/**
 * Your message as markdown, its line breaks kept and its mentions as chips
 * (T3 Code's UserMessageBody), with its context blocks as chips between.
 */
export function MessageText({ text }: { text: string }) {
  return parseContext(text).map((s, i) =>
    s.kind === "text" ? (
      s.text.trim() && <Markdown key={i} text={s.text} lineBreaks />
    ) : (
      <div key={i} className="my-1.5">
        <BlockChip block={s} />
      </div>
    ),
  );
}

/** The context and mentions in a draft, as chips above the composer's text, each to look at or take out. */
export function DraftContextChips({ draftKey }: { draftKey: string }) {
  const draft = useUi((s) => s.drafts[draftKey] ?? "");
  const chips = parseContext(draft).flatMap((s): (Block | Mention)[] =>
    s.kind === "text" ? splitMentions(s.text).filter((m): m is Mention => m.kind !== "text") : [s],
  );
  if (chips.length === 0) return null;
  return (
    <div className="flex flex-wrap gap-1.5 px-3 pt-3 text-sm" aria-label="Context in this message">
      {chips.map((c, i) =>
        c.kind === "mention" || c.kind === "thread" || c.kind === "machine" ? (
          <MentionSegmentChip key={`${i}:${c.raw}`} mention={c} after={<RemoveButton label={c.label} onClick={() => removeMention(draftKey, c.raw)} />} />
        ) : (
          <BlockChip key={`${i}:${c.raw.length}`} block={c} after={<RemoveButton label={contextLabel(c)} onClick={() => removeFromDraft(draftKey, c.raw)} />} />
        ),
      )}
    </div>
  );
}
