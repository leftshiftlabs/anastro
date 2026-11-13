// T3 Code's pending user input in the composer (MIT; see THIRD_PARTY_NOTICES.md):
// ComposerPendingUserInputPanel and the pending actions of
// ComposerPrimaryActions, for the agent's questions (§14.6).
import { CheckIcon, MessageCircleQuestionIcon } from "lucide-react";
import { useEffect, useEffectEvent, useRef, useState } from "react";
import type { Question } from "@/api/types";
import { answersFor, type Draft, resolve, toggle, writeCustom } from "@/lib/questions";
import { useTypingGuard } from "@/lib/typing-guard";
import { cn } from "@/lib/utils";
import { Button } from "../ui/button";
import { Collapsible, CollapsiblePanel, CollapsibleTrigger } from "../ui/collapsible";
import { Input } from "../ui/input";
import { ComposerBanner } from "./composer-banner";
import { Markdown } from "./markdown";

/** Answer a question, an answer per question, or dismiss it. */
export type Answer = (question: Question, answers: string[][] | "dismiss") => void;

/** How long a pick that moves on waits, so you see what you picked. */
const ADVANCE_MS = 200;

/**
 * The oldest of the agent's pending questions, on top of the composer: one
 * question at a time, its options with their descriptions (1–9 to pick),
 * your own answer below them, Previous and Next across the questions, and
 * Submit; the × dismisses them, and the agent goes on without.
 */
export function QuestionPanel({ pending, answer, answering = false }: { pending: Question[]; answer: Answer; answering?: boolean }) {
  // One that arrives while you type waits for you to pause (T3 Code's typing guard).
  const question = useTypingGuard(pending)[0];
  if (!question) return null;
  return <QuestionCard key={question.id} question={question} answer={answer} answering={answering} />;
}

function QuestionCard({ question, answer, answering }: { question: Question; answer: Answer; answering: boolean }) {
  const [index, setIndex] = useState(0);
  const [drafts, setDrafts] = useState<Record<number, Draft>>({});
  const [collapsed, setCollapsed] = useState(false);
  const timer = useRef<number | null>(null);
  const items = question.questions;
  const item = items[Math.min(index, items.length - 1)];
  const draft = drafts[index];
  const last = index >= items.length - 1;
  const answered = item ? resolve(item, draft) !== null : false;
  const all = answersFor(items, drafts);

  useEffect(
    () => () => {
      if (timer.current !== null) window.clearTimeout(timer.current);
    },
    [],
  );

  const advance = (next: Record<number, Draft> = drafts) => {
    if (answering) return;
    if (!last) {
      if (item && resolve(item, next[index]) !== null) setIndex(index + 1);
      return;
    }
    const answers = answersFor(items, next);
    if (answers) answer(question, answers);
  };

  const pick = (label: string) => {
    if (answering || !item) return;
    const next = { ...drafts, [index]: toggle(item, draft, label) };
    setDrafts(next);
    if (item.multi_select) return;
    if (timer.current !== null) window.clearTimeout(timer.current);
    timer.current = window.setTimeout(() => {
      timer.current = null;
      advance(next);
    }, ADVANCE_MS);
  };

  const pickFromKey = useEffectEvent(pick);
  useEffect(() => {
    if (!item || answering || collapsed) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.metaKey || e.ctrlKey || e.altKey) return;
      const t = e.target;
      if (t instanceof HTMLInputElement || t instanceof HTMLTextAreaElement) return;
      if (t instanceof HTMLElement && t.closest('[contenteditable]:not([contenteditable="false"])')) return;
      const digit = Number.parseInt(e.key, 10);
      if (Number.isNaN(digit) || digit < 1 || digit > 9) return;
      const option = item.options[digit - 1];
      if (!option) return;
      e.preventDefault();
      pickFromKey(option.label);
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [item, answering, collapsed]);

  if (!item) return null;
  const dismiss = () => {
    if (!answering) answer(question, "dismiss");
  };
  return (
    <ComposerBanner.Attachment>
      <ComposerBanner.Root density="spacious">
        <Collapsible open={!collapsed} onOpenChange={(open) => setCollapsed(!open)}>
          <CollapsibleTrigger
            render={<ComposerBanner.Row render={<button type="button" />} />}
            title={collapsed ? "Show the question and its options" : "Hide the question and its options"}
          >
            <ComposerBanner.Icon>
              <MessageCircleQuestionIcon />
            </ComposerBanner.Icon>
            <ComposerBanner.Content>
              <span className="shrink-0 font-medium text-muted-foreground">{item.header}</span>
              {collapsed && <span className="min-w-0 flex-1 truncate text-secondary-label">{item.question}</span>}
            </ComposerBanner.Content>
            <ComposerBanner.Actions>
              {items.length > 1 && (
                <span className="text-3xs font-medium text-muted-foreground tabular-nums">
                  {index + 1}/{items.length}
                </span>
              )}
              <ComposerBanner.ToggleIcon expanded={!collapsed} />
              <ComposerBanner.Dismiss
                render={<span role="button" tabIndex={0} />}
                aria-label="Dismiss question without answering"
                title="Dismiss question without answering"
                disabled={answering}
                onClick={(e) => {
                  e.preventDefault();
                  e.stopPropagation();
                  dismiss();
                }}
                onKeyDown={(e) => {
                  if (e.key !== "Enter" && e.key !== " ") return;
                  e.preventDefault();
                  e.stopPropagation();
                  dismiss();
                }}
              />
            </ComposerBanner.Actions>
          </CollapsibleTrigger>
          <CollapsiblePanel>
            <ComposerBanner.Scroll>
              <ComposerBanner.Body className="pe-1 pb-1 wrap-anywhere">
                <div className="text-foreground/85">
                  <Markdown text={item.question} />
                </div>
                {item.multi_select && <p className="mt-1 text-xs text-secondary-label">Select one or more options.</p>}
                <div className="mt-2 space-y-0.5" role="group" aria-label={item.header}>
                  {item.options.map((option, i) => {
                    const selected = draft?.selected.includes(option.label) ?? false;
                    return (
                      <button
                        key={option.label}
                        type="button"
                        disabled={answering}
                        aria-pressed={selected}
                        onClick={() => pick(option.label)}
                        className={cn(
                          "group flex max-md:min-h-11 w-full items-center gap-2 rounded-md px-2.5 py-2 text-left outline-none transition-colors duration-150 focus-visible:ring-1 focus-visible:ring-primary/25 focus-visible:ring-inset",
                          selected ? "bg-muted/55 text-foreground" : "bg-transparent text-foreground/85 hover:bg-muted/30",
                          answering ? "cursor-not-allowed opacity-50" : "cursor-pointer",
                        )}
                      >
                        <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                          <span className="text-sm font-medium">{option.label}</span>
                          {option.description && option.description !== option.label && (
                            <span className="text-2xs text-secondary-label">{option.description}</span>
                          )}
                        </span>
                        {selected ? (
                          <CheckIcon className="size-3.5 shrink-0 text-primary" />
                        ) : i < 9 ? (
                          <kbd className="flex size-5 shrink-0 items-center justify-center text-3xs font-medium text-muted-foreground tabular-nums">
                            {i + 1}
                          </kbd>
                        ) : null}
                      </button>
                    );
                  })}
                </div>
                <div className="mt-2 px-1">
                  <Input
                    size="sm"
                    aria-label="Your own answer"
                    placeholder={item.multi_select ? "Add your own answer" : "Or type your own answer"}
                    value={draft?.custom ?? ""}
                    disabled={answering}
                    onChange={(e) => setDrafts({ ...drafts, [index]: writeCustom(item, draft, e.target.value) })}
                    onKeyDown={(e) => {
                      if (e.key !== "Enter" || e.nativeEvent.isComposing) return;
                      e.preventDefault();
                      advance();
                    }}
                  />
                </div>
                <div className="mt-3 flex items-center justify-end gap-2 px-1">
                  {index > 0 && (
                    <Button size="sm" variant="outline" disabled={answering} onClick={() => setIndex(index - 1)}>
                      Previous
                    </Button>
                  )}
                  <Button size="sm" className="rounded-full px-4" disabled={answering || (last ? all === null : !answered)} onClick={() => advance()}>
                    {answering ? "Submitting…" : !last ? "Next question" : index > 0 ? "Submit answers" : "Submit answer"}
                  </Button>
                </div>
              </ComposerBanner.Body>
            </ComposerBanner.Scroll>
          </CollapsiblePanel>
        </Collapsible>
      </ComposerBanner.Root>
    </ComposerBanner.Attachment>
  );
}
