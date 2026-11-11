// T3 Code's AssistantSelectionToolbar (MIT; see THIRD_PARTY_NOTICES.md):
// components/chat/AssistantSelectionToolbar.tsx and lib/selectionActions.ts,
// quoting into the draft as text instead of as a citation.
import { QuoteIcon } from "lucide-react";
import { type RefObject, useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { addToDraft, MAX_QUOTE_CHARS, quoteContext } from "@/lib/chat-context";
import { useUi } from "@/lib/store";
import { Button } from "../ui/button";

/** Marks an answer whose text can be quoted. */
export const QUOTABLE = "data-assistant-text";

/** The text selected within one answer under `viewport`, if that's what's selected. */
export function quotableSelection(viewport: HTMLElement, selection: Selection | null): string | null {
  if (!selection || selection.isCollapsed || selection.rangeCount === 0) return null;
  const text = selection.toString();
  if (!text.trim()) return null;
  const node = selection.getRangeAt(0).commonAncestorContainer;
  const el = node instanceof Element ? node : node.parentElement;
  const source = el?.closest(`[${QUOTABLE}]`);
  return source && viewport.contains(source) ? text : null;
}

/**
 * Letting go of a selection in an answer offers to quote it in the
 * composer, at the pointer; scrolling, a click elsewhere or Escape dismisses it.
 */
export function AssistantSelectionToolbar({ viewport }: { viewport: RefObject<HTMLElement | null> }) {
  const thread = useUi((s) => s.thread);
  const [shown, setShown] = useState<{ text: string; x: number; y: number } | null>(null);
  const toolbar = useRef<HTMLButtonElement>(null);

  // Kept on screen.
  useLayoutEffect(() => {
    const el = toolbar.current;
    if (!el || !shown) return;
    const rect = el.getBoundingClientRect();
    el.style.left = `${Math.max(8, Math.min(shown.x, window.innerWidth - rect.width - 8))}px`;
    el.style.top = `${Math.max(8, Math.min(shown.y, window.innerHeight - rect.height - 8))}px`;
  }, [shown]);

  useEffect(() => {
    const el = viewport.current;
    if (!el) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const hide = () => {
      clearTimeout(timer);
      setShown(null);
    };
    const up = (e: MouseEvent) => {
      if (e.button !== 0) return;
      clearTimeout(timer);
      const at = { x: e.clientX, y: e.clientY + 12 };
      // A double or triple click selects a word or a line after a moment.
      timer = setTimeout(
        () => {
          const text = quotableSelection(el, window.getSelection());
          setShown(text ? { text, ...at } : null);
        },
        e.detail >= 2 ? 500 : 0,
      );
    };
    const down = (e: PointerEvent) => {
      if (!toolbar.current?.contains(e.target as Node)) hide();
    };
    const changed = () => {
      if (window.getSelection()?.isCollapsed ?? true) setShown(null);
    };
    const key = (e: KeyboardEvent) => e.key === "Escape" && hide();
    el.addEventListener("mouseup", up);
    el.addEventListener("scroll", hide);
    document.addEventListener("pointerdown", down, true);
    document.addEventListener("selectionchange", changed);
    document.addEventListener("keydown", key);
    window.addEventListener("resize", hide);
    return () => {
      clearTimeout(timer);
      el.removeEventListener("mouseup", up);
      el.removeEventListener("scroll", hide);
      document.removeEventListener("pointerdown", down, true);
      document.removeEventListener("selectionchange", changed);
      document.removeEventListener("keydown", key);
      window.removeEventListener("resize", hide);
    };
  }, [viewport]);

  if (!shown || !thread) return null;
  const tooLong = shown.text.length > MAX_QUOTE_CHARS;
  return createPortal(
    <Button
      ref={toolbar}
      type="button"
      size="xs"
      variant="glass"
      disabled={tooLong}
      aria-label={tooLong ? "Selection is too long to cite" : "Cite selection in composer"}
      className="fixed z-50 max-w-[calc(100vw-1rem)]"
      style={{ left: shown.x, top: shown.y }}
      onPointerDown={(e) => e.preventDefault()}
      onClick={() => {
        addToDraft(thread, quoteContext(shown.text));
        window.getSelection()?.removeAllRanges();
        setShown(null);
      }}
    >
      <QuoteIcon aria-hidden="true" className="size-3.5" />
      {tooLong ? "Shorten selection" : "Cite"}
    </Button>,
    document.body,
  );
}
