// T3 Code's ComposerSpeechButton and ComposerSpeechRecordingPill (MIT; see
// THIRD_PARTY_NOTICES.md): a mic to start, then a pill with what's been
// heard, to cancel or finish.
import { CheckIcon, MicIcon, XIcon } from "lucide-react";
import { useEffect, useState } from "react";
import type { useDictation } from "@/lib/dictation";
import { Spinner } from "../ui/spinner";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";

function Elapsed() {
  const [seconds, setSeconds] = useState(0);
  useEffect(() => {
    const started = Date.now();
    const timer = window.setInterval(() => setSeconds(Math.floor((Date.now() - started) / 1000)), 250);
    return () => window.clearInterval(timer);
  }, []);
  return (
    <span className="max-md:sr-only shrink-0 text-xs text-muted-foreground tabular-nums">
      {Math.floor(seconds / 60)}:{String(seconds % 60).padStart(2, "0")}
    </span>
  );
}

const round =
  "flex size-11 shrink-0 md:size-7 cursor-pointer items-center justify-center rounded-full text-muted-foreground outline-none hover:bg-accent hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring disabled:pointer-events-none [&_svg]:size-4";

/** Nothing where the browser can't recognize speech. */
export function DictationButton({ dictation, shortcut }: { dictation: ReturnType<typeof useDictation>; shortcut: string }) {
  if (!dictation.supported) return null;
  // Pressing these keeps the composer's focus and caret, where the words go.
  const keepFocus = (e: { preventDefault(): void }) => e.preventDefault();
  if (dictation.phase === "idle")
    return (
      <Tooltip>
        <TooltipTrigger
          render={<button type="button" aria-label="Start voice input" onPointerDown={keepFocus} onMouseDown={keepFocus} onClick={dictation.start} className={round} />}
        >
          <MicIcon />
        </TooltipTrigger>
        <TooltipPopup>Start voice input ({shortcut})</TooltipPopup>
      </Tooltip>
    );
  const finishing = dictation.phase === "finishing";
  return (
    <div className="flex h-11 min-w-0 md:h-8 items-center gap-1.5 rounded-full border border-border bg-background/60 px-0.5">
      <button type="button" aria-label="Cancel voice input" onPointerDown={keepFocus} onMouseDown={keepFocus} onClick={dictation.cancel} className={round}>
        <XIcon />
      </button>
      <span aria-hidden className="size-1.5 shrink-0 animate-pulse rounded-full bg-primary motion-reduce:animate-none" />
      <Elapsed />
      <span role="status" aria-live="off" className="max-md:sr-only max-w-48 min-w-0 truncate text-xs text-muted-foreground">
        {finishing ? "Transcribing" : dictation.heard || "Listening"}
      </span>
      <Tooltip>
        <TooltipTrigger
          render={
            <button
              type="button"
              aria-label="Finish voice input"
              disabled={finishing}
              onPointerDown={keepFocus}
              onMouseDown={keepFocus}
              onClick={dictation.finish}
              className={`${round} bg-primary text-primary-foreground hover:bg-primary/90 hover:text-primary-foreground`}
            />
          }
        >
          {finishing ? <Spinner className="size-4" /> : <CheckIcon />}
        </TooltipTrigger>
        <TooltipPopup>Finish voice input ({shortcut})</TooltipPopup>
      </Tooltip>
    </div>
  );
}
