// T3 Code's comments on a diff's or a file's lines (MIT; see THIRD_PARTY_NOTICES.md):
// components/diffs/DiffCommentAnnotation.tsx, AnnotatableCodeView.tsx, commentSubmitShortcut.ts
// and files/fileCommentAnnotations.ts, each comment going into the thread's draft.
import type { AnnotationSide, SelectedLineRange } from "@pierre/diffs";
import { MessageCircle, Trash2 } from "lucide-react";
import { useLayoutEffect, useRef, useState } from "react";
import { addToDraft, removeFromDraft } from "@/lib/chat-context";
import { useUi } from "@/lib/store";
import { Button } from "./ui/button";
import { Textarea } from "./ui/textarea";

export type LineComment = {
  id: string;
  kind: "draft" | "comment";
  /** The item of the code view it's on. */
  item: string;
  side: AnnotationSide;
  /** The line it shows under. */
  line: number;
  startLine?: number;
  startSide?: AnnotationSide;
  rangeLabel: string;
  /** The lines, as they go into the message. */
  context: string;
  text: string;
};

export type LineCommentGroup = { entries: LineComment[] };

type Annotation = { side: AnnotationSide; lineNumber: number; metadata: LineCommentGroup };

let sequence = 0;

/** The side a selection ends on (T3 Code's annotationSide). */
export const selectionSide = (range: SelectedLineRange): AnnotationSide =>
  (range.endSide ?? range.side) === "deletions" ? "deletions" : "additions";

const block = (c: LineComment) => `${c.context}${c.text.trim()}\n`;

/**
 * The comments on a code view's lines: one being written, and those sent to
 * the draft, shown until they leave it. Without a draft, none.
 */
export function useLineComments(draftKey: string | undefined, onClose?: () => void, publish?: { label: string; send(comment: LineComment): Promise<unknown> }) {
  const [publishing, setPublishing] = useState(false);
  const [publishError, setPublishError] = useState<string>();
  const [open, setOpen] = useState<LineComment | null>(null);
  const [text, setText] = useState("");
  const [sent, setSent] = useState<LineComment[]>([]);
  const latest = useRef({open,text});
  latest.current = {open,text};
  const draft = useUi((s) => (draftKey ? (s.drafts[draftKey] ?? "") : ""));
  const shown = sent.filter((c) => draft.includes(block(c)));
  const all = open ? [...shown, open] : shown;

  const close = () => {
    setPublishError(undefined);
    setOpen(null);
    setText("");
    onClose?.();
  };
  const begin = (c: Omit<LineComment, "id" | "kind" | "text">) => {
    sequence += 1;
    setText("");
    setOpen({ ...c, id: `line-comment-${sequence}`, kind: "draft", text: "" });
  };
  const submit = (value: string) => {
    if (!open || !draftKey || !value.trim()) return;
    const c: LineComment = { ...open, kind: "comment", text: value.trim() };
    addToDraft(draftKey, block(c));
    setSent([...shown, c]);
    close();
  };
  const remove = (id: string) => {
    if (open?.id === id) return close();
    const c = shown.find((s) => s.id === id);
    if (c && draftKey) removeFromDraft(draftKey, block(c));
    onClose?.();
  };

  /** An item's comments, one annotation per line they show under. */
  const annotations = (item: string): Annotation[] => {
    const out: Annotation[] = [];
    for (const c of all) {
      if (c.item !== item) continue;
      const at = out.find((a) => a.side === c.side && a.lineNumber === c.line);
      if (at) at.metadata.entries.push(c);
      else out.push({ side: c.side, lineNumber: c.line, metadata: { entries: [c] } });
    }
    return out;
  };
  /** What an item's annotations are, for its version. */
  const signature = (item: string) =>
    all
      .filter((c) => c.item === item)
      .map((c) => `${c.id}:${c.kind}:${c.text}`)
      .join(":");

  const render = (group: LineCommentGroup) => {
    const writing = group.entries.some((e) => e.kind === "draft");
    return (
      <div className={writing ? "py-1" : "divide-y divide-border/30 border-y border-border/30"}>
        {group.entries.map((e) => (
          <LineCommentAnnotation
            key={e.id}
            kind={e.kind}
            rangeLabel={e.rangeLabel}
            text={e.kind === "draft" ? text : e.text}
            onTextChange={setText}
            onCancel={() => remove(e.id)}
            onComment={submit}
            onDelete={() => remove(e.id)}
          />
        ))}
        {writing && publish && <div className="px-3 pb-2">
          <Button size="xs" disabled={publishing || !text.trim()} onClick={async () => {
            if (!open) return;
            setPublishing(true);
            setPublishError(undefined);
            try {
              const submitted = {...open,text:text.trim()};
              await publish.send(submitted);
              if (latest.current.open?.id === submitted.id && latest.current.text.trim() === submitted.text) close();
            }
            catch (error) { setPublishError(error instanceof Error ? error.message : String(error)); }
            finally { setPublishing(false); }
          }}>{publishing ? "Posting..." : publish.label}</Button>
          {publishError && <p role="alert" className="text-xs text-destructive">{publishError}</p>}
        </div>}
      </div>
    );
  };

  return { enabled: !!draftKey, writing: open !== null, begin, annotations, signature, render };
}

/** ⌘↵ or Ctrl+↵ comments, once there's something to say (T3 Code's isCommentSubmitShortcut). */
export const isCommentSubmitShortcut = (e: { key: string; metaKey: boolean; ctrlKey: boolean }, value: string) =>
  (e.metaKey || e.ctrlKey) && e.key === "Enter" && value.trim().length > 0;

/** A comment under the lines it's on: being written, or sent to the draft (T3 Code's DiffCommentAnnotation). */
export function LineCommentAnnotation({
  kind,
  rangeLabel,
  text,
  onTextChange,
  onCancel,
  onComment,
  onDelete,
}: {
  kind: "draft" | "comment";
  rangeLabel: string;
  text: string;
  onTextChange(text: string): void;
  onCancel(): void;
  onComment(text: string): void;
  onDelete(): void;
}) {
  const input = useRef<HTMLTextAreaElement | null>(null);
  const trimmed = text.trim();

  useLayoutEffect(() => {
    if (kind !== "draft") return;
    const frame = window.requestAnimationFrame(() => input.current?.focus({ preventScroll: true }));
    return () => window.cancelAnimationFrame(frame);
  }, [kind]);

  if (kind === "comment")
    return (
      <div
        data-line-comment
        className="group/comment flex min-w-0 items-start gap-2.5 border-s-2 border-primary/55 bg-primary/[0.045] px-3 py-2.5 font-sans text-foreground"
        onPointerDown={(e) => e.stopPropagation()}
      >
        <MessageCircle className="mt-0.5 size-3.5 shrink-0 text-primary/70" aria-hidden="true" />
        <p className="min-w-0 flex-1 text-sm leading-5 whitespace-pre-wrap">{text}</p>
        <span className="-my-1 -mr-1 flex shrink-0 opacity-0 transition-opacity group-hover/comment:opacity-100 focus-within:opacity-100 max-sm:opacity-100">
          <Button variant="ghost-muted" size="icon-xs" aria-label="Delete comment" onClick={onDelete}>
            <Trash2 className="size-3" />
          </Button>
        </span>
      </div>
    );

  return (
    <div data-line-comment className="px-3 py-2 font-sans text-foreground" onPointerDown={(e) => e.stopPropagation()}>
      <Textarea
        ref={input}
        size="sm"
        value={text}
        placeholder="Add a comment…"
        aria-label={`Comment on lines ${rangeLabel}`}
        onChange={(e) => onTextChange(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Escape") {
            e.preventDefault();
            onCancel();
          }
          if (isCommentSubmitShortcut(e, trimmed)) {
            e.preventDefault();
            onComment(trimmed);
          }
        }}
      />
      <div className="mt-1.5 flex items-center gap-1">
        <span className="mr-auto text-3xs text-muted-foreground/70">⌘/Ctrl Enter to add to chat</span>
        <Button variant="ghost-muted" size="xs" onClick={onCancel}>
          Cancel
        </Button>
        <Button size="xs" disabled={!trimmed} onClick={() => onComment(trimmed)}>
          Comment
        </Button>
      </div>
    </div>
  );
}
