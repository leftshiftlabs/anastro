import { useUi } from "@/lib/store";
import { cn } from "@/lib/utils";

export type SendMode = "send" | "interrupt";

type Props = {
  /** Where the draft is kept while you're away (§15.1). */
  draftKey: string;
  /** The thread is working: sending steers it (§15.3). */
  busy?: boolean;
  disabled?: boolean;
  placeholder?: string;
  footer?: React.ReactNode;
  onSend(text: string, mode: SendMode): Promise<unknown> | void;
};

/** `⌘↵` sends (or steers a busy thread); `⌥↵` interrupts and steers (§14.6). */
export function Composer({ draftKey, busy, disabled, placeholder, footer, onSend }: Props) {
  const text = useUi((s) => s.drafts[draftKey] ?? "");
  const setDraft = useUi((s) => s.setDraft);
  const send = async (mode: SendMode) => {
    const message = text.trim();
    if (!message || disabled) return;
    setDraft(draftKey, "");
    try {
      await onSend(message, mode);
    } catch {
      // Keep what was typed when it didn't go through.
      setDraft(draftKey, message);
    }
  };
  return (
    <div className="p-4 pt-2">
      <div className={cn("rounded-lg border bg-card p-3 focus-within:border-primary", disabled && "opacity-60")}>
        <textarea
          aria-label="Message"
          className="w-full resize-none bg-transparent outline-none placeholder:text-muted-foreground"
          rows={2}
          value={text}
          disabled={disabled}
          placeholder={placeholder ?? (busy ? "Steer…" : "Reply…")}
          onChange={(e) => setDraft(draftKey, e.target.value)}
          onKeyDown={(e) => {
            if (e.key !== "Enter") return;
            if (e.altKey) {
              e.preventDefault();
              void send(busy ? "interrupt" : "send");
            } else if (e.metaKey || e.ctrlKey) {
              e.preventDefault();
              void send("send");
            }
          }}
        />
        <div className="flex items-center gap-3 text-xs text-muted-foreground">
          <div className="flex flex-1 items-center gap-2">{footer}</div>
          <span>
            <kbd className="font-mono">⌘↵</kbd> {busy ? "steer" : "send"}
            {busy && (
              <>
                {" · "}
                <kbd className="font-mono">⌥↵</kbd> interrupt
              </>
            )}
          </span>
        </div>
      </div>
    </div>
  );
}
