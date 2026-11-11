// T3 Code's context window meter (MIT; see THIRD_PARTY_NOTICES.md):
// ContextWindowMeter, with what Pi's answers report of their context.
import { Minimize2Icon } from "lucide-react";
import { fmt } from "@/lib/inference";
import { Button } from "../ui/button";
import { Popover, PopoverPopup, PopoverTrigger } from "../ui/popover";

export type ContextUsage = {
  /** Tokens the next request starts from; null until an answer measures it (after a compaction, say). */
  used: number | null;
  /** The model's context window, when the gateway knows it. */
  max: number | null;
  /** Every token the thread's model calls read and wrote, from the gateway's accounting. */
  processed?: number;
};

function percent(value: number | null): string | null {
  if (value === null || !Number.isFinite(value)) return null;
  if (value < 10) return `${value.toFixed(1).replace(/\.0$/, "")}%`;
  return `${Math.round(value)}%`;
}

/**
 * A ring of how full the model's context is, with the numbers on hover and
 * "Compact context" to summarize the older part now.
 */
export function ContextMeter({
  usage,
  onCompact,
  compactDisabledReason,
}: {
  usage: ContextUsage;
  onCompact?: () => void;
  compactDisabledReason?: string | null;
}) {
  const used = usage.used ?? 0;
  const pct = usage.max ? (used / usage.max) * 100 : null;
  const shown = percent(pct);
  const normalized = Math.max(0, Math.min(100, pct ?? 0));
  const radius = 9.75;
  const circumference = 2 * Math.PI * radius;
  const color = normalized > 90 ? "var(--color-destructive)" : "color-mix(in oklab, var(--color-muted-foreground) 72%, transparent)";
  return (
    <Popover>
      <PopoverTrigger
        openOnHover
        delay={150}
        closeDelay={onCompact ? 150 : 0}
        render={
          <Button
            size="icon-sm"
            variant="ghost-muted"
            className="size-7"
            aria-label={usage.max !== null && shown ? `Context window ${shown} used` : `Context window ${fmt(used)} tokens used`}
          >
            <span className="relative flex size-5 items-center justify-center">
              <svg viewBox="0 0 24 24" className="absolute inset-0 mx-0! size-full -rotate-90 transform-gpu" aria-hidden="true">
                <circle cx="12" cy="12" r={radius} fill="none" className="stroke-muted-foreground/24" strokeWidth="3" />
                <circle
                  cx="12"
                  cy="12"
                  r={radius}
                  fill="none"
                  stroke={color}
                  strokeWidth="3"
                  strokeLinecap="round"
                  strokeDasharray={circumference}
                  strokeDashoffset={circumference * (1 - normalized / 100)}
                  className="transition-[stroke-dashoffset,stroke] duration-500 ease-out motion-reduce:transition-none"
                />
              </svg>
            </span>
          </Button>
        }
      />
      <PopoverPopup tooltipStyle side="top" align="end" padding="none" width="sm" className="text-left whitespace-normal">
        <div className="flex flex-col gap-2 p-3">
          <div className="flex items-center justify-between gap-3">
            <div className="text-xs font-medium text-muted-foreground">Context window</div>
            <div className="text-xs text-muted-foreground tabular-nums">
              {usage.used === null ? (
                "Measured on the next answer"
              ) : usage.max !== null && shown ? (
                <>
                  <span>{shown}</span>
                  <span className="mx-1">·</span>
                  <span>
                    {fmt(used)}/{fmt(usage.max)}
                  </span>
                </>
              ) : (
                fmt(used)
              )}
            </div>
          </div>
          {usage.max !== null && (
            <div
              className="h-1.5 w-full overflow-hidden rounded-full bg-muted/60"
              role="progressbar"
              aria-valuemin={0}
              aria-valuemax={100}
              aria-valuenow={Math.round(normalized)}
              aria-label="Context window usage"
            >
              <div
                className="h-full rounded-full transition-[width,background-color] duration-500 ease-out motion-reduce:transition-none"
                style={{ width: `${normalized}%`, backgroundColor: color }}
              />
            </div>
          )}
          {!!usage.processed && (
            <div className="flex items-center justify-between gap-3 text-xs leading-4 text-muted-foreground">
              <span>Total processed</span>
              <span className="font-medium tabular-nums">{fmt(usage.processed)}</span>
            </div>
          )}
          <div className="mt-1 text-xs font-medium text-pretty text-muted-foreground">
            The context is summarized automatically when it nears the window.
          </div>
          {onCompact && (
            <>
              <Button size="xs" variant="outline" className="mt-1 w-full justify-center" disabled={!!compactDisabledReason} onClick={onCompact}>
                <Minimize2Icon aria-hidden="true" />
                Compact context
              </Button>
              {compactDisabledReason && <div className="text-xs text-pretty text-muted-foreground">{compactDisabledReason}</div>}
            </>
          )}
        </div>
      </PopoverPopup>
    </Popover>
  );
}
