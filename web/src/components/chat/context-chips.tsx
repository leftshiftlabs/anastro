// T3 Code's context chips (MIT; see THIRD_PARTY_NOTICES.md): components/ContextChip.tsx,
// contextChipParts.tsx and chat/MessagesTimeline.tsx's user message context, over the
// context a message carries as text (lib/chat-context.ts).
import { cva } from "class-variance-authority";
import { MessageCircleIcon, QuoteIcon, SquareTerminalIcon, XIcon } from "lucide-react";
import type { ReactNode } from "react";
import { type ContextSegment, fence, parseContext, removeFromDraft, splitMentions } from "@/lib/chat-context";
import { useUi } from "@/lib/store";
import { FileEntryIcon } from "../pierre";
import { Popover, PopoverPopup, PopoverTitle, PopoverTrigger } from "../ui/popover";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";
import { Markdown } from "./markdown";

const chip = cva(
  "inline-flex h-[1.41em] max-w-full items-center gap-[0.33em] rounded-[0.5em] border px-[0.5em] align-middle font-medium text-[0.86em] leading-none whitespace-nowrap [&_svg]:block [&_svg]:size-[1.17em] [&_svg]:shrink-0 [button&]:cursor-pointer [button&]:transition-colors focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-foreground [--context-chip-border:color-mix(in_oklab,var(--context-chip-accent)_34%,var(--contrast-border))] [--context-chip-foreground:color-mix(in_oklab,var(--context-chip-accent)_22%,var(--contrast-foreground))] border-(--context-chip-border) bg-(--context-chip-accent)/11 text-(--context-chip-foreground) [button&]:hover:bg-(--context-chip-accent)/17",
  {
    variants: {
      kind: {
        mention: "[--context-chip-accent:oklch(0.62_0.11_215)]",
        terminal: "[--context-chip-accent:oklch(0.62_0.134_163)]",
        "review-comment": "[--context-chip-accent:oklch(0.62_0.16_292)]",
        citation: "[--context-chip-accent:oklch(0.62_0.16_259)]",
      },
    },
  },
);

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
          render={<button type="button" className="inline-flex min-w-0 cursor-pointer items-center gap-[0.33em]" aria-label={`${what}, ${label}. Show details`} />}
        >
          <BlockIcon block={block} />
          <span className="block min-w-0 truncate leading-tight">{label}</span>
        </PopoverTrigger>
        <PopoverPopup side="top" width="lg" padding="compact">
          <PopoverTitle className="sr-only">{`${what}, ${label}`}</PopoverTitle>
          {block.kind === "quote" ? (
            <div className="max-h-72 overflow-y-auto border-l-2 ps-3 text-sm whitespace-pre-wrap text-muted-foreground">{block.text}</div>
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

/** A file mentioned, as a chip naming it; it opens the file on the machine shown, if any. */
function MentionChip({ label, path }: { label: string; path: string }) {
  const machine = useUi((s) => s.inspector.machine);
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <button
            type="button"
            className={chip({ kind: "mention" })}
            aria-label={`File ${path}`}
            onClick={() => machine && useUi.getState().inspectFile(machine, path)}
          />
        }
      >
        <FileEntryIcon path={path} className="size-[1.17em]" />
        <span className="block min-w-0 truncate leading-tight">{label}</span>
      </TooltipTrigger>
      <TooltipPopup side="top">{path}</TooltipPopup>
    </Tooltip>
  );
}

function TextWithMentions({ text }: { text: string }) {
  return splitMentions(text).map((s, i) => (s.kind === "text" ? s.text : <MentionChip key={i} label={s.label} path={s.path} />));
}

/** Your message's text, its context and mentions as chips (T3 Code's user message body). */
export function MessageText({ text }: { text: string }) {
  return parseContext(text).map((s, i) => (s.kind === "text" ? <TextWithMentions key={i} text={s.text} /> : <BlockChip key={i} block={s} />));
}

/** The context in a draft, as chips above the composer's text, each to look at or take out. */
export function DraftContextChips({ draftKey }: { draftKey: string }) {
  const draft = useUi((s) => s.drafts[draftKey] ?? "");
  const blocks = parseContext(draft).filter((s): s is Block => s.kind !== "text");
  if (blocks.length === 0) return null;
  return (
    <div className="flex flex-wrap gap-1.5 px-3 pt-3 text-sm" aria-label="Context in this message">
      {blocks.map((b, i) => (
        <BlockChip
          key={`${i}:${b.raw.length}`}
          block={b}
          after={
            <button
              type="button"
              aria-label={`Remove ${contextLabel(b)}`}
              onClick={() => removeFromDraft(draftKey, b.raw)}
              className="ml-[0.17em] inline-flex size-[1.17em] shrink-0 cursor-pointer items-center justify-center rounded-sm hover:bg-(--context-chip-accent)/17"
            >
              <XIcon className="size-[0.85em]!" />
            </button>
          }
        />
      ))}
    </div>
  );
}
