import { useQuery, useQueryClient } from "@tanstack/react-query";
import { CheckIcon, CornerUpRightIcon, ListPlusIcon, Minimize2Icon, PaperclipIcon, PlayIcon } from "lucide-react";
import {
  type ClipboardEvent as ReactClipboardEvent,
  type DragEvent,
  type KeyboardEvent as ReactKeyboardEvent,
  type ReactNode,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { ApiError } from "@/api/client";
import { threadQuery, threadsQuery } from "@/api/queries";
import type { Machine } from "@/api/types";
import {
  caretOnEdge,
  enterAction,
  historyEntries,
  type HistoryPosition,
  isPasteAsText,
  listContinuation,
  listIndent,
  pasteAsFile,
  MAX_PROMPT_CHARS,
  pastedTextName,
  type PageKey,
  promptLengthError,
  requiresModifier,
  stepHistory,
  timelinePageKey,
} from "@/lib/composer";
import { addMention, fileMention, MENTION_TYPE } from "@/lib/chat-context";
import { type Command, detectTrigger, machineMention, replaceRange, threadMention, threadOfLink, threadUrl, type Trigger } from "@/lib/composer-menu";
import { type DraftFile, draftFiles, type StashEntry, useDrafts } from "@/lib/drafts";
import { sensitiveStateLease, sensitiveStateLeaseIsCurrent } from "@/lib/account-storage";
import { capabilitiesOf, type Effort, hasTraits, stepEffort, type Traits } from "@/lib/traits";
import { insertDictation, speechRecognition, useDictation } from "@/lib/dictation";
import { compressImage } from "@/lib/image-compression";
import { MOD, SHIFT } from "@/lib/shortcuts";
import { fmt } from "@/lib/inference";
import { useUi } from "@/lib/store";
import { reportComposer } from "@/lib/typing-guard";
import { cn } from "@/lib/utils";
import { notify } from "../notices";
import { Spinner } from "../ui/spinner";
import { AttachmentStrip } from "./attachment-strip";
import { ComposerMenu, type MenuItem, menuOptionId, useMenuItems } from "./composer-menu";
import { DraftContextChips } from "./context-chips";
import { DictationButton } from "./dictation-button";
import { ContextMeter, type ContextUsage } from "./context-meter";
import { ModelPicker, modelsQuery } from "./model-picker";
import { NoModelBanner } from "./no-model-banner";
import { TraitsPicker } from "./traits-picker";
import { StashBadge, StashMenu } from "./stash-menu";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";

/** `send` starts work; while the thread works, `steer` joins it, `queue` waits for it, `interrupt` stops it first (§14.6). */
export type SendMode = "send" | "steer" | "queue" | "interrupt";

export type Attachment = DraftFile;

/** `compact`: summarize the context before the message (T3 Code's compact and send). */
export type Message = {
  text: string;
  attachments: Attachment[];
  mode: SendMode;
  model?: string;
  effort?: Effort;
  fast?: boolean;
  compact?: boolean;
  /** Start the new thread without leaving its draft (T3 Code's background send). */
  background?: boolean;
};

type Props = {
  /** Where the draft is kept while you're away (§15.1). */
  draftKey: string;
  /** The thread is working: sending steers or queues. */
  running?: boolean;
  /** An approval is pending: sending declines it and steers the agent, rather than queueing behind it (T3 Code). */
  approving?: boolean;
  /** Why nothing can be sent now. */
  disabledReason?: string | null;
  placeholder?: string;
  /** The model the next message asks for, and the thread's. */
  model?: string | null;
  onModel?(model: string): void;
  /** The effort and fast mode the next message asks for (T3 Code's traits). */
  traits?: Traits;
  onTraits?(traits: Traits): void;
  /**
   * How full the model's context is, for the meter by the send button, and
   * compacting it (T3 Code's context window meter). `nearlyFull`: sending
   * compacts first, unless you keep the full history.
   */
  context?: { usage: ContextUsage; onCompact?(): void; compactDisabledReason?: string | null; nearlyFull?: boolean };
  onSend(message: Message): Promise<unknown>;
  onStop?(): void;
  /** More controls in the footer, after the model picker. */
  footer?: ReactNode;
  /** On top of the composer, tucked under its edge: a pending approval, the queue (T3 Code's composer banners). */
  banners?: ReactNode;
  /**
   * Editing a queued message (§14.6): the attachments it keeps so far, by name,
   * which you can drop. Sending updates it ("Update queued message").
   */
  editing?: { attachments: { name: string; media_type: string }[]; onRemoveAttachment(index: number): void };
  /** ⌥↑ with the caret at the start: edit the last queued message. True when it did. */
  onEditQueued?(): boolean;
  /** The last run stopped or failed: with nothing typed, the send button resumes it (T3 Code's Resume thread). */
  onResume?(): Promise<unknown>;
  /** The empty-thread composer sits higher and larger. */
  hero?: boolean;
  /** Your earlier messages in the thread, oldest first, for ↑ and ↓ to recall. */
  history?: readonly string[];
  /** PageUp or PageDown that the composer leaves to the timeline. */
  onPageScroll?(key: PageKey): void;
  /**
   * What `@` mentions (T3 Code's composer mentions): the project's threads, and
   * the files of the thread's machine, the panel's when it shows one of them.
   */
  mentions?: { project?: string; thread?: string; machines?: readonly Machine[] };
  /** `/new`: start another thread in the project. */
  onNewThread?(): void;
  /** `/side` and `/btw` (T3 Code's side chats): offered, and why they can't start now. Sending one is `onSend`'s. */
  sideChat?: { disabledReason: string | null };
  /** `/clear` (T3 Code's fresh session): the next message starts a new context. */
  onClear?(): void;
};

const SIGIL: Record<Trigger["kind"], string> = { mention: "@", command: "/" };

const isMac = typeof navigator !== "undefined" && /Mac|iPhone|iPad/.test(navigator.platform);
const MAX_FILES = 10;
const MAX_BYTES = 5 * 1024 * 1024;
const MAX_TEXT_BYTES = 512 * 1024;

/** Add files to a draft, within what a message may carry (§14.6). What it refused, if anything. */
export async function attachFiles(draftKey: string, list: FileList | File[]): Promise<string | undefined> {
  const lease = sensitiveStateLease();
  const next: Attachment[] = [];
  let refused: string | undefined;
  for (let f of Array.from(list)) {
    if ((useDrafts.getState().files[draftKey]?.length ?? 0) + next.length >= MAX_FILES) {
      refused = `At most ${MAX_FILES} files a message.`;
      break;
    }
    // An image fits 2000 pixels and what a message carries, as T3 Code compresses them.
    if (f.type.startsWith("image/")) f = (await compressImage(f, MAX_BYTES)) ?? f;
    if (f.size > MAX_BYTES) {
      refused = `${f.name} is over 5 MiB.`;
      continue;
    }
    if (f.type.startsWith("text/") && f.size > MAX_TEXT_BYTES) {
      refused = `${f.name} is over 512 KiB, the most a text file may be.`;
      continue;
    }
    const data = await base64(f);
    next.push({ name: f.name || "pasted", media_type: f.type || "application/octet-stream", data });
  }
  if (!sensitiveStateLeaseIsCurrent(lease)) return "The attachments were discarded because the signed-in account changed.";
  useDrafts.getState().setFiles(draftKey, (have) => [...have, ...next]);
  return refused;
}

/**
 * The chat as a drop target (T3 Code's workspace drop): files dragged over
 * any of it show "Drop files to attach", and dropped go in the draft.
 */
export function ChatDropZone({ draftKey, disabled, children }: { draftKey: string; disabled?: boolean; children: ReactNode }) {
  const [over, setOver] = useState<"files" | "mention" | false>(false);
  const depth = useRef(0);
  // A file dragged from the Files tab's tree is a mention (T3 Code's composer mention drop).
  const kind = (e: DragEvent) =>
    disabled ? null : e.dataTransfer.types.includes(MENTION_TYPE) ? "mention" : e.dataTransfer.types.includes("Files") ? "files" : null;
  return (
    <div
      className="relative flex min-h-0 min-w-0 flex-1 flex-col"
      onDragEnter={(e) => {
        const k = kind(e);
        if (!k) return;
        e.preventDefault();
        depth.current += 1;
        setOver(k);
      }}
      onDragOver={(e) => {
        const k = kind(e);
        if (!k) return;
        e.preventDefault();
        // The tree allows only a move; any other effect cancels the drop.
        e.dataTransfer.dropEffect = k === "mention" ? "move" : "copy";
      }}
      onDragLeave={(e) => {
        if (!kind(e)) return;
        depth.current = Math.max(0, depth.current - 1);
        if (depth.current === 0) setOver(false);
      }}
      onDrop={(e) => {
        const k = kind(e);
        if (!k) return;
        e.preventDefault();
        depth.current = 0;
        setOver(false);
        if (k === "mention") {
          const mention = e.dataTransfer.getData(MENTION_TYPE);
          if (mention) addMention(draftKey, mention);
        } else if (e.dataTransfer.files.length)
          void attachFiles(draftKey, e.dataTransfer.files).then((refused) => refused && notify(refused));
      }}
    >
      {children}
      {over && (
        <div className="pointer-events-none absolute inset-2 z-40 flex items-center justify-center rounded-2xl border-2 border-dashed border-primary/60 bg-primary/[0.035]">
          <div
            role="status"
            className="flex items-center gap-2 rounded-full border border-primary/25 bg-background/95 px-4 py-2.5 text-sm font-medium text-foreground shadow-lg"
          >
            <PaperclipIcon className="size-4 text-primary" aria-hidden="true" />
            {over === "mention" ? "Drop to mention in chat" : "Drop files to attach"}
          </div>
        </div>
      )}
    </div>
  );
}

/**
 * T3 Code's composer: Enter sends and Shift+Enter breaks the line; while the
 * thread works, Enter steers it, ⌘Enter queues the message for after it, and
 * ⌥Enter interrupts it first. Files come from the clip, a paste or a drop.
 * ↑ and ↓ recall what you sent; in a list, Shift+Enter starts the next item
 * and Tab indents it. ⌘S stashes the draft for later.
 */
export function Composer({
  draftKey,
  running,
  approving,
  disabledReason: disabledProp,
  placeholder,
  model,
  onModel,
  traits,
  onTraits,
  context,
  onSend,
  onStop,
  footer,
  banners,
  editing,
  onEditQueued,
  onResume,
  hero,
  history,
  onPageScroll,
  mentions,
  onNewThread,
  sideChat,
  onClear,
}: Props) {
  const text = useUi((s) => s.drafts[draftKey] ?? "");
  const setDraft = useUi((s) => s.setDraft);
  const files = useDrafts(draftFiles(draftKey));
  const setFiles = useDrafts((s) => s.setFiles);
  const [sending, setSending] = useState(false);
  const [mod, setMod] = useState(false);
  const [error, setError] = useState<string>();
  const [lengthError, setLengthError] = useState<string | null>(null);
  const input = useRef<HTMLTextAreaElement>(null);
  const picker = useRef<HTMLInputElement>(null);
  // A recalled prompt belongs to the thread it was recalled in.
  const recalled = useRef<{ key: string; position: HistoryPosition } | null>(null);
  const caret = useRef<number | null>(null);
  const pasteAsTextUntil = useRef(0);
  const stash = useDrafts((s) => s.stash);
  const stashPrompt = useDrafts((s) => s.stashPrompt);
  const unstash = useDrafts((s) => s.unstash);
  const [stashOpen, setStashOpen] = useState(false);
  const closeStash = useCallback(() => setStashOpen(false), []);
  const [pulse, setPulse] = useState({ key: 0, on: false });
  const pulseTimer = useRef<ReturnType<typeof setTimeout>>(undefined);

  // The `@` or `/` word at the caret opens the menu, until Escape closes it for that word (T3 Code's composer trigger).
  const [trigger, setTrigger] = useState<(Trigger & { key: string }) | null>(null);
  const dismissed = useRef<Trigger | null>(null);
  const [highlighted, setHighlighted] = useState<string | null>(null);
  const listId = useId();
  const track = (value: string, start: number, end: number) => {
    const next = start === end ? detectTrigger(value, start) : null;
    const d = dismissed.current;
    if (next && d && next.kind === d.kind && next.start === d.start) return setTrigger(null);
    dismissed.current = null;
    setTrigger(next && { ...next, key: draftKey });
  };
  const shownMachine = useUi((s) => s.inspector.machine);
  const searchable = mentions?.machines?.filter((m) => m.workspace && m.head) ?? [];
  const live =
    trigger && trigger.key === draftKey && !sending && text.slice(trigger.start, trigger.end) === SIGIL[trigger.kind] + trigger.query ? trigger : null;
  const qc = useQueryClient();
  const [modelOpen, setModelOpen] = useState(false);
  const [traitsOpen, setTraitsOpen] = useState(false);
  const models = useQuery({ ...modelsQuery, enabled: !!onModel || (!!traits && !!onTraits) });
  // With no model to answer, a message would only fail: say why, and where to link one.
  const noModel = !onModel
    ? null
    : models.isSuccess && models.data.data.length === 0
      ? "This org has no linked model account, so the agent can't answer. Link one (Codex, OpenAI or Anthropic) in Settings → Inference."
      : models.error instanceof ApiError && models.error.status === 503
        ? models.error.message
        : null;
  const disabledReason = disabledProp ?? (noModel ? "Link a model account to send messages." : null);
  const commands: Command[] = [
    ...(onModel ? [{ id: "model" as const, description: "Switch response model for this thread" }] : []),
    ...(traits && onTraits && hasTraits(capabilitiesOf(models.data?.data, model))
      ? [{ id: "effort" as const, description: "Change how hard the model thinks, and fast mode" }]
      : []),
    ...(sideChat && !editing
      ? [
          { id: "side" as const, description: sideChat.disabledReason ?? "Ask a side question in a new side chat", disabled: !!sideChat.disabledReason },
          { id: "btw" as const, description: sideChat.disabledReason ?? "Same as /side", disabled: !!sideChat.disabledReason },
        ]
      : []),
    ...(onClear && !editing ? [{ id: "clear" as const, description: "Start a fresh session; earlier messages stay visible" }] : []),
    ...(context?.onCompact && !editing
      ? [
          {
            id: "compact" as const,
            description: context.compactDisabledReason ?? "Summarize the conversation so far to free up the model's context",
            disabled: !!context.compactDisabledReason,
          },
        ]
      : []),
    ...(onNewThread && !editing ? [{ id: "new" as const, description: "Start a new thread in this project" }] : []),
  ];
  const menuTrigger = live && (live.kind === "mention" ? !!mentions : commands.length > 0) ? live : null;
  const menu = useMenuItems(
    menuTrigger,
    {
      project: mentions?.project,
      thread: mentions?.thread,
      machine: searchable.find((m) => m.id === shownMachine) ?? searchable[0] ?? mentions?.machines?.[0],
      machines: mentions?.machines,
    },
    commands,
  );
  const activeItem = menu.items.find((i) => i.id === highlighted) ?? menu.items[0];

  const preferred = useUi((s) => s.followUp);
  const followUp = approving ? "steer" : preferred;
  const sendKey = useUi((s) => s.sendKey);
  const otherFollowUp = followUp === "steer" ? "queue" : "steer";
  // Holding ⌘ turns the button into the other follow-up, as in T3 Code.
  useEffect(() => {
    const on = (e: KeyboardEvent) => setMod(e.metaKey || e.ctrlKey);
    const off = () => setMod(false);
    window.addEventListener("keydown", on);
    window.addEventListener("keyup", on);
    window.addEventListener("blur", off);
    return () => {
      window.removeEventListener("keydown", on);
      window.removeEventListener("keyup", on);
      window.removeEventListener("blur", off);
    };
  }, []);

  // ⌘⇧V arms the paste that follows it, for a second (T3 Code's paste-as-text shortcut).
  useEffect(() => {
    const arm = (e: KeyboardEvent) => {
      if (e.target === input.current && isPasteAsText(e, isMac)) pasteAsTextUntil.current = Date.now() + 1000;
    };
    const disarm = () => (pasteAsTextUntil.current = 0);
    window.addEventListener("keydown", arm, true);
    window.addEventListener("blur", disarm);
    return () => {
      window.removeEventListener("keydown", arm, true);
      window.removeEventListener("blur", disarm);
    };
  }, []);

  // Grow with the text, up to the cap.
  useLayoutEffect(() => {
    const el = input.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${el.scrollHeight}px`;
    if (caret.current !== null) {
      el.setSelectionRange(caret.current, caret.current);
      caret.current = null;
    }
  }, [text]);

  useEffect(() => {
    input.current?.focus();
  }, [draftKey]);

  // A shown length error follows the prompt, so it clears once the prompt fits.
  if (lengthError !== null && promptLengthError(text) !== lengthError) setLengthError(promptLengthError(text));

  const sendable = (text.trim() !== "" || files.length > 0 || (editing?.attachments.length ?? 0) > 0) && !disabledReason;
  // The thread whose next send keeps the full history.
  const [keepFull, setKeepFull] = useState<string | null>(null);
  const compactTokens = context?.nearlyFull && !running && !editing ? context.usage.used : null;
  const compactsBeforeSend = compactTokens != null && keepFull !== draftKey;
  /** `background`: a new thread starts without leaving its draft; `thenNew`: once sent, a new thread's draft. */
  const submit = async (mode: SendMode, opts: { background?: boolean; thenNew?: boolean } = {}) => {
    if (!sendable || sending) return;
    const tooLong = promptLengthError(text);
    if (tooLong) {
      setLengthError(tooLong);
      return;
    }
    const lease = sensitiveStateLease();
    const message: Message = {
      text: text.trim(),
      attachments: files,
      mode,
      model: model ?? undefined,
      ...(traits?.effort ? { effort: traits.effort } : {}),
      ...(traits ? { fast: traits.fast } : {}),
      ...(compactsBeforeSend && mode === "send" ? { compact: true } : {}),
      ...(opts.background ? { background: true } : {}),
    };
    setSending(true);
    setError(undefined);
    reportComposer({ type: "send" });
    setDraft(draftKey, "");
    setFiles(draftKey, []);
    try {
      await onSend(message);
      if (opts.thenNew) onNewThread?.();
    } catch (e) {
      // Keep what was typed when it didn't go through.
      if (sensitiveStateLeaseIsCurrent(lease)) {
        setDraft(draftKey, message.text);
        setFiles(draftKey, message.attachments);
        setError(e instanceof Error ? e.message : String(e));
      }
    } finally {
      setSending(false);
      input.current?.focus();
    }
  };

  const add = async (list: FileList | File[]) => {
    const refused = await attachFiles(draftKey, list);
    if (refused) setError(refused);
  };

  /**
   * A long paste goes in as a file, unless you paste it as text with ⌘⇧V (T3
   * Code's pasted-text attachments); a thread's link goes in as a mention of
   * it, named for its title (T3 Code's pasted thread links).
   */
  const paste = (e: ReactClipboardEvent<HTMLTextAreaElement>) => {
    const asText = Date.now() <= pasteAsTextUntil.current;
    pasteAsTextUntil.current = 0;
    if (e.clipboardData.files.length) {
      e.preventDefault();
      void add(e.clipboardData.files);
      return;
    }
    const plain = e.clipboardData.getData("text/plain");
    const el = e.currentTarget;
    const linked = !asText && threadOfLink(plain, window.location.origin);
    if (linked) {
      e.preventDefault();
      const title =
        qc.getQueryData(threadsQuery(linked.project).queryKey)?.find((t) => t.id === linked.thread)?.title ??
        qc.getQueryData(threadQuery(linked.thread).queryKey)?.thread.title ??
        "Thread";
      const before = el.value.slice(0, el.selectionStart);
      const mention = `${before && !/\s$/.test(before) ? " " : ""}${threadMention(title, threadUrl(window.location.origin, linked.project, linked.thread))} `;
      const next = replaceRange(el.value, el.selectionStart, el.selectionEnd, mention);
      replace(next.text, next.cursor);
      return;
    }
    const tooLong = el.value.length - (el.selectionEnd - el.selectionStart) + plain.length > MAX_PROMPT_CHARS;
    if (asText || !(pasteAsFile(plain) || tooLong)) return;
    e.preventDefault();
    void add([new File([plain], pastedTextName(files.map((f) => f.name)), { type: "text/plain" })]);
  };

  const replace = (next: string, at = next.length) => {
    caret.current = at;
    setDraft(draftKey, next);
  };

  /**
   * A mention picked from the menu takes the place of the `@` word, as a
   * markdown link the agent reads; a command takes its word out and runs.
   */
  const pick = (item: MenuItem) => {
    if (!menuTrigger) return;
    if (item.type === "command") {
      if (item.disabled) return;
      const next = replaceRange(text, menuTrigger.start, menuTrigger.end, item.command === "side" || item.command === "btw" ? `/${item.command} ` : "");
      setTrigger(null);
      setHighlighted(null);
      replace(next.text, next.cursor);
      if (item.command === "model") return setModelOpen(true);
      if (item.command === "effort") return setTraitsOpen(true);
      if (item.command === "compact") context?.onCompact?.();
      else if (item.command === "clear") onClear?.();
      else if (item.command === "new") return onNewThread?.();
      input.current?.focus();
      return;
    }
    const mention =
      item.type === "file"
        ? fileMention(item.path)
        : item.type === "machine"
          ? machineMention(item.machine.name)
          : threadMention(item.label, threadUrl(window.location.origin, item.thread.project, item.thread.id));
    const next = replaceRange(text, menuTrigger.start, menuTrigger.end, `${mention} `);
    setTrigger(null);
    setHighlighted(null);
    replace(next.text, next.cursor);
    input.current?.focus();
  };

  /** The menu's keys: ↑ and ↓ move, Enter or Tab picks, Escape closes it (T3 Code's). */
  const menuKey = (e: ReactKeyboardEvent<HTMLTextAreaElement>) => {
    if (!menuTrigger || e.nativeEvent.isComposing) return false;
    if (e.key === "Escape") {
      e.stopPropagation();
      dismissed.current = menuTrigger;
      setTrigger(null);
      return true;
    }
    if (e.shiftKey || e.altKey || e.metaKey || e.ctrlKey) return false;
    if ((e.key === "ArrowDown" || e.key === "ArrowUp") && menu.items.length > 0) {
      const at = activeItem ? menu.items.indexOf(activeItem) : 0;
      const n = menu.items.length;
      setHighlighted(menu.items[(at + (e.key === "ArrowDown" ? 1 : -1) + n) % n].id);
      return true;
    }
    if ((e.key === "Enter" || e.key === "Tab") && activeItem) {
      pick(activeItem);
      return true;
    }
    return false;
  };

  /** ↑ and ↓ on the first or last line recall the prompts you sent (T3 Code's prompt history). */
  const recall = (e: ReactKeyboardEvent<HTMLTextAreaElement>, direction: "backward" | "forward") => {
    if (e.shiftKey || e.altKey || e.metaKey || e.ctrlKey || e.nativeEvent.isComposing || files.length > 0) return false;
    const position = recalled.current?.key === draftKey ? recalled.current.position : null;
    if (position === null && text.length > 0) return false;
    const el = e.currentTarget;
    if (!caretOnEdge(el.value, el.selectionStart, el.selectionEnd, direction === "backward" ? "start" : "end")) return false;
    const step = stepHistory({ direction, entries: historyEntries(history ?? []), position, current: text });
    if (!step) return false;
    recalled.current = step.position && { key: draftKey, position: step.position };
    replace(step.prompt);
    return true;
  };

  /** Shift+Enter in a list item starts the next one, Tab indents it (T3 Code's list editing). */
  const listEdit = (e: ReactKeyboardEvent<HTMLTextAreaElement>) => {
    if (e.altKey || e.metaKey || e.ctrlKey || e.nativeEvent.isComposing) return false;
    const el = e.currentTarget;
    if (el.selectionStart !== el.selectionEnd) return false;
    const edit =
      e.key === "Enter" && e.shiftKey
        ? listContinuation(el.value, el.selectionStart)
        : e.key === "Tab" && !e.shiftKey
          ? listIndent(el.value, el.selectionStart, el.selectionEnd)
          : null;
    if (!edit) return false;
    const next = el.value.slice(0, edit.start) + edit.replacement + el.value.slice(edit.end);
    replace(next, e.key === "Tab" ? el.selectionStart + edit.replacement.length : edit.start + edit.replacement.length);
    return true;
  };

  /** ⌘S puts the draft aside; on an empty composer it brings back the only stashed prompt, or opens the stash. */
  const stashKey = () => {
    if (sending) return;
    if (text.trim() || files.length) {
      stashPrompt(text.trim(), files);
      setDraft(draftKey, "");
      setFiles(draftKey, []);
      recalled.current = null;
      setPulse((p) => ({ key: p.key + 1, on: true }));
      clearTimeout(pulseTimer.current);
      pulseTimer.current = setTimeout(() => setPulse((p) => ({ ...p, on: false })), 1200);
    } else if (stash.length === 1) restore(stash[0]);
    else setStashOpen((open) => !open);
  };
  const restore = (entry: StashEntry) => {
    setStashOpen(false);
    if (!unstash(entry.id)) return;
    const current = useUi.getState().drafts[draftKey] ?? "";
    if (entry.text) replace(current.trim() ? `${current.replace(/\s+$/, "")}\n\n${entry.text}` : entry.text);
    const room = MAX_FILES - files.length;
    if (entry.files.length > room) setError(`At most ${MAX_FILES} files a message: ${entry.files.length - room} of the stashed ones didn't fit.`);
    setFiles(draftKey, (have) => [...have, ...entry.files.slice(0, room)]);
    input.current?.focus();
  };
  /**
   * A paste with nothing to take it (focus on the timeline, say) goes to the
   * composer (T3 Code's paste to focus composer): files attach, text goes at
   * the end, a long one as a file.
   */
  const strayPaste = (e: ClipboardEvent) => {
    const el = input.current;
    const target = e.target instanceof Element ? e.target : null;
    if (!el || el.disabled || e.defaultPrevented || !e.clipboardData) return;
    if (target?.closest("input, textarea, select, [contenteditable], [data-terminal-id], [role=dialog]")) return;
    const pasted = e.clipboardData.files;
    const plain = e.clipboardData.getData("text/plain");
    if (pasted.length === 0 && !plain) return;
    e.preventDefault();
    el.focus();
    if (pasted.length) void add(pasted);
    else if (pasteAsFile(plain)) void add([new File([plain], pastedTextName(files.map((f) => f.name)), { type: "text/plain" })]);
    else replace(text + plain);
  };
  const onStrayPaste = useRef(strayPaste);
  useLayoutEffect(() => {
    onStrayPaste.current = strayPaste;
  });
  useEffect(() => {
    const paste = (e: ClipboardEvent) => onStrayPaste.current(e);
    window.addEventListener("paste", paste);
    return () => window.removeEventListener("paste", paste);
  }, []);

  /** ⌘⇧. and ⌘⇧, step the effort up and down (T3 Code's composer.increaseEffort and decreaseEffort). */
  const effortKey = (e: KeyboardEvent) => {
    if (!traits || !onTraits || e.repeat) return false;
    const effort = stepEffort(capabilitiesOf(models.data?.data, model), traits.effort, e.code === "Period" ? 1 : -1);
    if (effort) onTraits({ ...traits, effort });
    return true;
  };
  const onEffortKey = useRef(effortKey);
  useLayoutEffect(() => {
    onEffortKey.current = effortKey;
  });
  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      if ((e.code !== "Period" && e.code !== "Comma") || !(isMac ? e.metaKey : e.ctrlKey) || !e.shiftKey || e.altKey) return;
      if (e.target instanceof Element && e.target.closest("[data-terminal-id]")) return;
      if (onEffortKey.current(e)) e.preventDefault();
    };
    window.addEventListener("keydown", key, true);
    return () => window.removeEventListener("keydown", key, true);
  }, []);

  const onStashKey = useRef(stashKey);
  useLayoutEffect(() => {
    onStashKey.current = stashKey;
  });
  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      if (e.key.toLowerCase() !== "s" || !(isMac ? e.metaKey : e.ctrlKey) || e.shiftKey || e.altKey) return;
      // A file being edited saves instead.
      if (e.target instanceof Element && e.target.closest("[data-terminal-id], [data-file-editor]")) return;
      // Always the stash's, so the browser's save dialog never opens.
      e.preventDefault();
      e.stopPropagation();
      onStashKey.current();
    };
    window.addEventListener("keydown", key, true);
    return () => {
      window.removeEventListener("keydown", key, true);
      clearTimeout(pulseTimer.current);
    };
  }, []);

  // Dictation (T3 Code's composer.dictation, mod+Shift+D): the words go where the caret was.
  const dictationAt = useRef<{ start: number; end: number } | null>(null);
  const dictation = useDictation((spoken) => {
    const current = useUi.getState().drafts[draftKey] ?? "";
    const at = dictationAt.current ?? { start: current.length, end: current.length };
    const start = Math.min(at.start, current.length);
    const put = insertDictation(current, start, Math.min(Math.max(at.end, start), current.length), spoken);
    replace(put.text, put.caret);
    input.current?.focus();
  });
  const startDictation = () => {
    const el = input.current;
    dictationAt.current = el && document.activeElement === el ? { start: el.selectionStart, end: el.selectionEnd } : null;
    dictation.start();
  };
  const dictationKey = () => (dictation.phase === "idle" ? startDictation() : dictation.finish());
  const onDictationKey = useRef(dictationKey);
  useLayoutEffect(() => {
    onDictationKey.current = dictationKey;
  });
  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      if (e.code !== "KeyD" || !(isMac ? e.metaKey : e.ctrlKey) || !e.shiftKey || e.altKey || !speechRecognition()) return;
      if (e.target instanceof Element && e.target.closest("[data-terminal-id]")) return;
      e.preventDefault();
      e.stopPropagation();
      if (!e.repeat) onDictationKey.current();
    };
    window.addEventListener("keydown", key, true);
    return () => window.removeEventListener("keydown", key, true);
  }, []);

  const queueing = running && !editing && (followUp === "queue") !== mod;
  const primary: SendMode = running ? (queueing ? "queue" : "steer") : "send";
  const resume = onResume && !running && !editing && !sendable && !disabledReason ? onResume : undefined;
  const label = resume
    ? "Resume thread"
    : editing
      ? "Update queued message"
      : !running
        ? compactsBeforeSend
          ? "Compact and send"
          : "Send message"
        : queueing
          ? "Queue message"
          : "Steer message";
  const resumeThread = async () => {
    if (!resume || sending) return;
    setSending(true);
    setError(undefined);
    try {
      await resume();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setSending(false);
    }
  };

  return (
    <div className={cn("px-5 pb-4", hero && "pb-0")}>
      {stash.length > 0 && (
        <div className="mx-auto flex w-full max-w-(--chat-content-max-width) px-4">
          <StashBadge count={stash.length} open={stashOpen} pulse={pulse} onToggle={() => setStashOpen((open) => !open)} />
        </div>
      )}
      {(banners || noModel) && (
        <div className="mx-auto w-full max-w-(--chat-content-max-width)">
          {noModel && <NoModelBanner reason={noModel} />}
          {banners}
        </div>
      )}
      <div className="group/composer-surface relative isolate mx-auto w-full max-w-(--chat-content-max-width) before:pointer-events-none before:absolute before:inset-0 before:z-0 before:rounded-2xl before:bg-card/(--glass-opacity) before:backdrop-blur-(--glass-blur) dark:before:bg-[color-mix(in_srgb,var(--color-neutral-950)_97%,var(--color-white))]/(--glass-opacity)">
        {menuTrigger && !stashOpen && (
          <ComposerMenu
            listId={listId}
            kind={menuTrigger.kind}
            items={menu.items}
            loading={menu.loading}
            empty={menu.empty}
            active={activeItem?.id ?? null}
            onHighlight={setHighlighted}
            onSelect={pick}
          />
        )}
        {stashOpen && (
          <StashMenu
            entries={stash}
            shortcut={isMac ? "⌘S" : "Ctrl+S"}
            onRestore={restore}
            onDelete={(e) => unstash(e.id)}
            onClose={closeStash}
          />
        )}
        <div
          className={cn(
            "relative z-10 w-full rounded-2xl shadow-composer dark:shadow-composer-dark",
            "after:pointer-events-none after:absolute after:inset-0 after:z-1 after:rounded-[inherit] after:border after:border-[rgb(0_0_0/8%)] dark:after:border-[color-mix(in_srgb,var(--color-white)_5%,transparent)] dark:after:inset-shadow-2xs dark:after:inset-shadow-[rgb(255_255_255/3%)]",
            "focus-within:after:border-ring/40",
          )}
        >
          <div className="relative z-10 rounded-2xl p-px">
            <AttachmentStrip
              files={files}
              kept={editing?.attachments}
              onRemove={(i) => setFiles(draftKey, (have) => have.filter((_, j) => j !== i))}
              onRemoveKept={editing?.onRemoveAttachment}
            />
            <DraftContextChips draftKey={draftKey} />
            <textarea
              ref={input}
              aria-label="Message"
              rows={hero ? 3 : 2}
              value={text}
              readOnly={sending}
              aria-busy={sending}
              placeholder={
                placeholder ??
                (editing
                  ? "Edit the queued message…"
                  : running
                    ? followUp === "steer"
                      ? `Steer the agent, or ${isMac ? "⌘" : "Ctrl"}↵ to queue…`
                      : `Queue a message for after this run, or ${isMac ? "⌘" : "Ctrl"}↵ to steer…`
                    : "Ask anything…")
              }
              aria-autocomplete="list"
              aria-controls={menuTrigger && !stashOpen && menu.items.length > 0 ? listId : undefined}
              aria-activedescendant={menuTrigger && !stashOpen && activeItem ? menuOptionId(listId, activeItem.id) : undefined}
              onFocus={() => reportComposer({ type: "focus" })}
              onBlur={() => reportComposer({ type: "blur" })}
              onChange={(e) => {
                reportComposer({ type: "type", now: Date.now() });
                setDraft(draftKey, e.target.value);
                track(e.target.value, e.target.selectionStart, e.target.selectionEnd);
              }}
              onSelect={(e) => track(e.currentTarget.value, e.currentTarget.selectionStart, e.currentTarget.selectionEnd)}
              onPaste={paste}
              onKeyDown={(e) => {
                if (e.key === "Escape" && dictation.phase !== "idle") {
                  e.preventDefault();
                  dictation.cancel();
                  return;
                }
                if (!stashOpen && menuKey(e)) {
                  e.preventDefault();
                  return;
                }
                // T3 Code's thread.editQueuedMessage: ⌥↑ at the very start.
                if (
                  e.key === "ArrowUp" &&
                  e.altKey &&
                  !e.shiftKey &&
                  !e.metaKey &&
                  !e.ctrlKey &&
                  e.currentTarget.selectionStart === 0 &&
                  e.currentTarget.selectionEnd === 0 &&
                  onEditQueued?.()
                ) {
                  e.preventDefault();
                  return;
                }
                if ((e.key === "ArrowUp" || e.key === "ArrowDown") && recall(e, e.key === "ArrowUp" ? "backward" : "forward")) {
                  e.preventDefault();
                  return;
                }
                if (listEdit(e)) {
                  e.preventDefault();
                  return;
                }
                const page = onPageScroll && timelinePageKey(e.nativeEvent, e.currentTarget);
                if (page) {
                  e.preventDefault();
                  onPageScroll(page);
                  return;
                }
                if (e.keyCode === 229) return;
                const action = enterAction(e.nativeEvent, { sendKey, prompt: text, running, draft: hero, editing: !!editing });
                if (!action) return;
                e.preventDefault();
                if (editing) void submit("queue");
                else if (action === "interrupt") void submit("interrupt");
                else if (action === "alternate") void submit(otherFollowUp);
                else if (action === "background") void submit("send", { background: true });
                else void submit(running ? followUp : "send", { thenNew: action === "send-and-new" });
              }}
              className="block max-h-52 min-h-[calc(2lh+--spacing(2))] w-full resize-none overflow-y-auto bg-transparent px-4 pt-3.5 pb-1 text-(length:--font-size-prompt) [font-family:var(--font-prompt,var(--font-sans))] leading-relaxed text-foreground outline-none placeholder:text-placeholder"
            />
            {lengthError && (
              <p role="alert" className="px-4 pb-2 text-xs text-destructive-foreground">
                {lengthError}
              </p>
            )}
            <div className="grid grid-cols-[2.75rem_minmax(0,1fr)_auto] items-center gap-1 px-2 pb-2 md:flex">
              <input
                ref={picker}
                type="file"
                multiple
                hidden
                onChange={(e) => {
                  if (e.target.files) void add(e.target.files);
                  e.target.value = "";
                }}
              />
              <div className="contents md:flex md:min-w-0 md:flex-1 md:items-center md:gap-1 md:overflow-x-auto md:[scrollbar-width:none]">
                <Tooltip>
                  <TooltipTrigger
                    render={
                      <button
                        type="button"
                        aria-label="Attach files"
                        onClick={() => picker.current?.click()}
                        className="col-start-1 row-start-2 flex size-11 shrink-0 items-center justify-center rounded-(--control-radius) text-muted-foreground hover:bg-accent hover:text-foreground md:size-7"
                      />
                    }
                  >
                    <PaperclipIcon className="size-5 md:size-4" />
                  </TooltipTrigger>
                  <TooltipPopup>Attach files or images</TooltipPopup>
                </Tooltip>
                <div className="col-span-3 row-start-1 flex min-w-0 items-center gap-1 empty:hidden md:contents">
                  {onModel && <ModelPicker model={model ?? null} onModel={onModel} open={modelOpen} onOpenChange={setModelOpen} />}
                  {traits && onTraits && (
                    <TraitsPicker model={model ?? null} traits={traits} onTraits={onTraits} open={traitsOpen} onOpenChange={setTraitsOpen} />
                  )}
                  {context && <ContextMeter usage={context.usage} onCompact={context.onCompact} compactDisabledReason={context.compactDisabledReason} />}
                </div>
                {footer && <div className="col-start-2 row-start-2 min-w-0 [&>button]:max-w-full [&>button]:min-w-0 md:contents">{footer}</div>}
              </div>
              <div className="col-start-3 row-start-2 ml-auto flex shrink-0 items-center gap-1 md:gap-2">
                <DictationButton dictation={{ ...dictation, start: startDictation }} shortcut={`${MOD}${SHIFT}D`} />
                {compactTokens != null && !resume && (
                  <Tooltip>
                    <TooltipTrigger
                      render={
                        <button
                          type="button"
                          aria-pressed={compactsBeforeSend}
                          aria-label={`Compact ${fmt(compactTokens)} tokens of history before sending`}
                          onClick={() => setKeepFull(compactsBeforeSend ? draftKey : null)}
                          className={cn(
                            "flex h-8 max-md:min-h-11 max-md:min-w-11 max-md:justify-center max-md:px-0 shrink-0 cursor-pointer items-center gap-1.5 rounded-full border px-2.5 text-xs tabular-nums outline-none transition-colors focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset [&_svg]:pointer-events-none [&_svg]:size-3.5",
                            compactsBeforeSend ? "border-warning/40 text-warning-foreground hover:bg-warning/8" : "border-border text-muted-foreground hover:text-foreground",
                          )}
                        />
                      }
                    >
                      <Minimize2Icon aria-hidden="true" />
                      <span className="max-md:hidden">{compactsBeforeSend ? "Compact" : "Full"}</span>
                      <span className="max-md:hidden">{fmt(compactTokens)}</span>
                    </TooltipTrigger>
                    <TooltipPopup>
                      {compactsBeforeSend
                        ? `Next send compacts ${fmt(compactTokens)} tokens first. Click to keep full history`
                        : `Next send keeps all ${fmt(compactTokens)} tokens. Click to compact first`}
                    </TooltipPopup>
                  </Tooltip>
                )}
                {running && !sendable && onStop && !editing ? (
                  <Tooltip>
                    <TooltipTrigger
                      render={
                        <button
                          type="button"
                          aria-label="Stop"
                          onClick={onStop}
                          className="flex size-11 shrink-0 cursor-pointer items-center justify-center rounded-full bg-destructive/90 text-white shadow-xs shadow-destructive/24 transition-colors hover:bg-destructive md:size-8"
                        />
                      }
                    >
                      <svg className="size-4 md:size-3" width="12" height="12" viewBox="0 0 12 12" fill="currentColor" aria-hidden="true">
                        <rect x="2" y="2" width="8" height="8" rx="1.5" />
                      </svg>
                    </TooltipTrigger>
                    <TooltipPopup>Interrupt</TooltipPopup>
                  </Tooltip>
                ) : (
                  <Tooltip>
                    <TooltipTrigger render={<span className="inline-flex" />}>
                      <button
                        type="button"
                        aria-label={disabledReason ?? label}
                        disabled={(!sendable && !resume) || sending}
                        onClick={(e) => void (resume ? resumeThread() : submit(running && !editing ? (e.metaKey || e.ctrlKey ? otherFollowUp : followUp) : primary))}
                        className="relative flex size-11 items-center justify-center overflow-hidden rounded-full bg-message-action text-message-action-foreground shadow-xs shadow-message-action/24 transition-all duration-150 enabled:cursor-pointer hover:scale-105 hover:bg-message-action-hover disabled:pointer-events-none disabled:bg-foreground/12 disabled:text-muted-foreground disabled:shadow-none disabled:hover:scale-100 md:size-8"
                      >
                        {sending ? (
                          <Spinner className="size-4" />
                        ) : resume ? (
                          <PlayIcon className="size-4 fill-current" />
                        ) : editing ? (
                          <CheckIcon className="size-4" />
                        ) : running ? (
                          queueing ? (
                            <ListPlusIcon className="size-4" />
                          ) : (
                            <CornerUpRightIcon className="size-4" />
                          )
                        ) : (
                          <svg className="size-5 md:size-3.5" width="14" height="14" viewBox="0 0 14 14" fill="none" aria-hidden="true">
                            <path d="M7 11.5V2.5M7 2.5L3 6.5M7 2.5L11 6.5" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" />
                          </svg>
                        )}
                      </button>
                    </TooltipTrigger>
                    <TooltipPopup>
                      {disabledReason ??
                        (resume
                          ? "Resume thread"
                          : editing
                            ? "Update queued message (Enter)"
                            : running
                              ? `Enter to ${followUp}, ${isMac ? "⌘" : "Ctrl"}↵ to ${otherFollowUp}, ${isMac ? "⌥" : "Alt"}↵ to interrupt and steer`
                              : compactsBeforeSend
                                ? `Summarize ${fmt(compactTokens!)} tokens of history, then send`
                                : `Send (${requiresModifier(sendKey, text) ? `${isMac ? "⌘" : "Ctrl+"}Enter` : "Enter"})`)}
                    </TooltipPopup>
                  </Tooltip>
                )}
              </div>
            </div>
          </div>
        </div>
      </div>
      {(error || disabledReason) && (
        <p className="mx-auto mt-2 max-w-(--chat-content-max-width) px-1 text-xs text-muted-foreground" role={error ? "alert" : undefined}>
          {error ? <span className="text-destructive-foreground">{error}</span> : disabledReason}
        </p>
      )}
    </div>
  );
}

function base64(f: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const r = new FileReader();
    r.onload = () => resolve(String(r.result).replace(/^data:[^,]*,/, ""));
    r.onerror = () => reject(r.error);
    r.readAsDataURL(f);
  });
}
