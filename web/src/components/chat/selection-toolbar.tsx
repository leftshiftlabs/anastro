// T3 Code's AssistantSelectionToolbar (MIT; see THIRD_PARTY_NOTICES.md):
// components/chat/AssistantSelectionToolbar.tsx, AssistantCitationCommentEditor.tsx
// and lib/selectionActions.ts, quoting into the draft as text instead of as a citation.
import { MessageSquarePlusIcon, QuoteIcon } from "lucide-react";
import { type RefObject, useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { addToDraft, MAX_COMMENT_CHARS, MAX_QUOTE_CHARS, quoteContext } from "@/lib/chat-context";
import { useUi } from "@/lib/store";
import { Button } from "../ui/button";

/** Marks an answer whose text can be quoted; its value, the answer's entry. */
export const QUOTABLE = "data-assistant-text";

/** The text selected within one answer under `viewport`, and that answer's entry, if that's what's selected. */
export function quotableSelection(viewport: HTMLElement, selection: Selection | null): { text: string; entry?: number } | null {
  if (!selection || selection.isCollapsed || selection.rangeCount === 0) return null;
  const text = selection.toString();
  if (!text.trim()) return null;
  const node = selection.getRangeAt(0).commonAncestorContainer;
  const el = node instanceof Element ? node : node.parentElement;
  const source = el?.closest(`[${QUOTABLE}]`);
  if (!source || !viewport.contains(source)) return null;
  const entry = Number(source.getAttribute(QUOTABLE));
  return { text, ...(source.getAttribute(QUOTABLE) && Number.isFinite(entry) ? { entry } : {}) };
}

/** Put the caret back in the composer, after what was added. */
function focusComposer() {
  const input = document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]');
  input?.focus();
  input?.setSelectionRange(input.value.length, input.value.length);
}

/**
 * Letting go of a selection in an answer offers to quote it in the
 * composer, or to quote it with a comment of yours, at the pointer;
 * scrolling, a click elsewhere or Escape dismisses it.
 */
export function AssistantSelectionToolbar({ viewport }: { viewport: RefObject<HTMLElement | null> }) {
  const thread = useUi((s) => s.thread);
  const [shown, setShown] = useState<{ text: string; entry?: number; x: number; y: number } | null>(null);
  const [comment, setComment] = useState<string | null>(null);
  const toolbar = useRef<HTMLDivElement>(null);
  const commenting = useRef(false);
  commenting.current = comment !== null;

  // Kept on screen.
  useLayoutEffect(() => {
    const el = toolbar.current;
    if (!el || !shown) return;
    const rect = el.getBoundingClientRect();
    el.style.left = `${Math.max(8, Math.min(shown.x, window.innerWidth - rect.width - 8))}px`;
    el.style.top = `${Math.max(8, Math.min(shown.y, window.innerHeight - rect.height - 8))}px`;
  }, [shown, comment !== null]);

  useEffect(() => {
    const el = viewport.current;
    if (!el) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const hide = () => {
      clearTimeout(timer);
      setShown(null);
      setComment(null);
    };
    const up = (e: MouseEvent) => {
      if (e.button !== 0) return;
      clearTimeout(timer);
      const at = { x: e.clientX, y: e.clientY + 12 };
      // A double or triple click selects a word or a line after a moment.
      timer = setTimeout(
        () => {
          const picked = quotableSelection(el, window.getSelection());
          setShown(picked ? { ...picked, ...at } : null);
          setComment(null);
        },
        e.detail >= 2 ? 500 : 0,
      );
    };
    const down = (e: PointerEvent) => {
      if (!toolbar.current?.contains(e.target as Node)) hide();
    };
    // Writing a comment moves the selection into its field; that doesn't dismiss it.
    const changed = () => {
      if (!commenting.current && (window.getSelection()?.isCollapsed ?? true)) setShown(null);
    };
    const scrolled = () => !commenting.current && hide();
    const key = (e: KeyboardEvent) => e.key === "Escape" && hide();
    el.addEventListener("mouseup", up);
    el.addEventListener("scroll", scrolled);
    document.addEventListener("pointerdown", down, true);
    document.addEventListener("selectionchange", changed);
    document.addEventListener("keydown", key);
    window.addEventListener("resize", hide);
    return () => {
      clearTimeout(timer);
      el.removeEventListener("mouseup", up);
      el.removeEventListener("scroll", scrolled);
      document.removeEventListener("pointerdown", down, true);
      document.removeEventListener("selectionchange", changed);
      document.removeEventListener("keydown", key);
      window.removeEventListener("resize", hide);
    };
  }, [viewport]);

  if (!shown || !thread) return null;
  const tooLong = shown.text.length > MAX_QUOTE_CHARS;
  const quote = (withComment?: string) => {
    addToDraft(thread, quoteContext(shown.text, shown.entry, withComment));
    window.getSelection()?.removeAllRanges();
    setShown(null);
    setComment(null);
    focusComposer();
  };
  const commentTooLong = (comment?.length ?? 0) > MAX_COMMENT_CHARS;
  return createPortal(
    <div ref={toolbar} className="fixed z-50 max-w-[calc(100vw-1rem)]" style={{ left: shown.x, top: shown.y }}>
      {comment === null ? (
        <div className="flex items-center gap-1" onPointerDown={(e) => e.preventDefault()}>
          <Button
            type="button"
            size="xs"
            variant="glass"
            disabled={tooLong}
            aria-label={tooLong ? "Selection is too long to cite" : "Cite selection in composer"}
            onClick={() => quote()}
          >
            <QuoteIcon aria-hidden="true" className="size-3.5" />
            {tooLong ? "Shorten selection" : "Cite"}
          </Button>
          {!tooLong && (
            <Button type="button" size="xs" variant="glass" aria-label="Cite with a comment" onClick={() => setComment("")}>
              <MessageSquarePlusIcon aria-hidden="true" className="size-3.5" />
              Comment
            </Button>
          )}
        </div>
      ) : (
        <div
          className="dropdown-glass w-80 max-w-full rounded-lg p-2 shadow-lg"
          onKeyDown={(e) => {
            e.stopPropagation();
            if (e.key === "Escape") {
              e.preventDefault();
              setComment(null);
            }
          }}
        >
          <blockquote className="mb-1.5 line-clamp-3 border-l-2 ps-2 text-xs text-muted-foreground">{shown.text}</blockquote>
          <textarea
            autoFocus
            aria-label="Comment on selected text"
            aria-description="Enter to add the quote and your comment to the message; Shift+Enter for a new line."
            aria-invalid={commentTooLong || undefined}
            placeholder="Add a comment..."
            rows={2}
            className="block max-h-40 min-h-16 w-full resize-none bg-transparent px-1 py-1.5 text-sm max-md:text-base outline-none placeholder:text-muted-foreground"
            value={comment}
            onChange={(e) => setComment(e.currentTarget.value)}
            onKeyDown={(e) => {
              if (e.key !== "Enter" || e.shiftKey || e.nativeEvent.isComposing || e.keyCode === 229) return;
              e.preventDefault();
              if (!commentTooLong) quote(comment);
            }}
          />
          {commentTooLong && (
            <p role="status" className="pt-1 text-xs text-destructive-foreground">
              Comments can contain up to {MAX_COMMENT_CHARS.toLocaleString()} characters.
            </p>
          )}
          <div className="mt-2 flex items-center justify-end gap-2">
            <Button variant="outline" size="xs" onPointerDown={(e) => e.preventDefault()} onClick={() => setComment(null)}>
              Cancel
            </Button>
            <Button size="xs" disabled={commentTooLong} onPointerDown={(e) => e.preventDefault()} onClick={() => quote(comment)}>
              {commentTooLong ? "Shorten comment" : "Add to message"}
            </Button>
          </div>
        </div>
      )}
    </div>,
    document.body,
  );
}
