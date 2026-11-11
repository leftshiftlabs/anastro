// T3 Code's context chips (MIT; see THIRD_PARTY_NOTICES.md): components/ContextChip.tsx,
// contextChipParts.tsx and chat/MessagesTimeline.tsx's user message context, over the
// context a message carries as text (lib/chat-context.ts).
import { useRouter } from "@tanstack/react-router";
import { cva } from "class-variance-authority";
import { MessageCircleIcon, MessagesSquareIcon, QuoteIcon, SquareTerminalIcon, XIcon } from "lucide-react";
import type { ReactNode } from "react";
import { type ContextSegment, fence, type MentionSegment, parseContext, removeFromDraft, removeMention, splitMentions } from "@/lib/chat-context";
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
        thread: "[--context-chip-accent:oklch(0.62_0.12_60)]",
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
function MentionChip({ label, path, after }: { label: string; path: string; after?: ReactNode }) {
  const machine = useUi((s) => s.inspector.machine);
  const open = () => machine && useUi.getState().inspectFile(machine, path);
  const body = (
    <>
      <FileEntryIcon path={path} className="size-[1.17em]" />
      <span className="block min-w-0 truncate leading-tight">{label}</span>
    </>
  );
  return (
    <Tooltip>
      {after ? (
        <span className={chip({ kind: "mention" })}>
          <TooltipTrigger
            render={<button type="button" className="inline-flex min-w-0 cursor-pointer items-center gap-[0.33em]" aria-label={`File ${path}`} onClick={open} />}
          >
            {body}
          </TooltipTrigger>
          {after}
        </span>
      ) : (
        <TooltipTrigger render={<button type="button" className={chip({ kind: "mention" })} aria-label={`File ${path}`} onClick={open} />}>
          {body}
        </TooltipTrigger>
      )}
      <TooltipPopup side="top">{path}</TooltipPopup>
    </Tooltip>
  );
}

/** A thread mentioned, as a chip naming it that opens it. */
function ThreadChip({ label, project, thread, after }: { label: string; project: string; thread: string; after?: ReactNode }) {
  const router = useRouter({ warn: false });
  return (
    <span className={chip({ kind: "thread" })}>
      <button
        type="button"
        className="inline-flex min-w-0 cursor-pointer items-center gap-[0.33em]"
        aria-label={`Thread ${label}`}
        onClick={() => void router?.navigate({ to: "/projects/$projectId/threads/$threadId", params: { projectId: project, threadId: thread } })}
      >
        <MessagesSquareIcon aria-hidden="true" />
        <span className="block min-w-0 truncate leading-tight">{label}</span>
      </button>
      {after}
    </span>
  );
}

type Mention = Exclude<MentionSegment, { kind: "text" }>;

function MentionSegmentChip({ mention: m, after }: { mention: Mention; after?: ReactNode }) {
  return m.kind === "thread" ? (
    <ThreadChip label={m.label} project={m.project} thread={m.thread} after={after} />
  ) : (
    <MentionChip label={m.label} path={m.path} after={after} />
  );
}

function TextWithMentions({ text }: { text: string }) {
  return splitMentions(text).map((s, i) => (s.kind === "text" ? s.text : <MentionSegmentChip key={i} mention={s} />));
}

function RemoveButton({ label, onClick }: { label: string; onClick(): void }) {
  return (
    <button
      type="button"
      aria-label={`Remove ${label}`}
      onClick={onClick}
      className="ml-[0.17em] inline-flex size-[1.17em] shrink-0 cursor-pointer items-center justify-center rounded-sm hover:bg-(--context-chip-accent)/17"
    >
      <XIcon className="size-[0.85em]!" />
    </button>
  );
}

/** Your message's text, its context and mentions as chips (T3 Code's user message body). */
export function MessageText({ text }: { text: string }) {
  return parseContext(text).map((s, i) => (s.kind === "text" ? <TextWithMentions key={i} text={s.text} /> : <BlockChip key={i} block={s} />));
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
        c.kind === "mention" || c.kind === "thread" ? (
          <MentionSegmentChip key={`${i}:${c.raw}`} mention={c} after={<RemoveButton label={c.label} onClick={() => removeMention(draftKey, c.raw)} />} />
        ) : (
          <BlockChip key={`${i}:${c.raw.length}`} block={c} after={<RemoveButton label={contextLabel(c)} onClick={() => removeFromDraft(draftKey, c.raw)} />} />
        ),
      )}
    </div>
  );
}
