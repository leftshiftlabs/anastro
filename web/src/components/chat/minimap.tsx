import { ChevronDownIcon, ChevronUpIcon } from "lucide-react";
import { type MouseEvent, useEffect, useRef, useState } from "react";
import { cn } from "@/lib/utils";
import { Button } from "../ui/button";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";

export type MinimapItem = { id: string; userText: string; assistantText?: string };

const SPACING = 8;

const top = (index: number, count: number) => (count <= 1 ? 0 : (Math.max(0, Math.min(index, count - 1)) / (count - 1)) * 100);

/**
 * A strip per message you sent, down the chat's left edge (T3 Code's timeline
 * minimap): hover one to read it, click to jump back to it.
 */
export function Minimap({
  items,
  current,
  atEnd,
  visible: inView,
  onSelect,
  onWheel,
}: {
  items: MinimapItem[];
  current: number | null;
  atEnd: boolean;
  visible: string[];
  onSelect(item: MinimapItem): void;
  onWheel(event: WheelEvent): void;
}) {
  const [active, setActive] = useState<number | null>(null);
  const strip = useRef<HTMLDivElement>(null);
  const visible = items.length >= 2;
  useEffect(() => {
    const el = strip.current;
    if (!el) return;
    const wheel = (event: WheelEvent) => {
      if (event.ctrlKey || !event.deltaY) return;
      onWheel(event);
    };
    // React's wheel listeners are passive, so cancel native scrolling here.
    el.addEventListener("wheel", wheel, { passive: false });
    return () => el.removeEventListener("wheel", wheel);
  }, [onWheel, visible]);
  if (!visible) return null;
  const activeItem = active !== null ? items[active] : undefined;
  const fromPointer = (e: MouseEvent<HTMLElement>) => {
    const rect = e.currentTarget.getBoundingClientRect();
    const ratio = Math.max(0, Math.min(1, (e.clientY - rect.top) / Math.max(1, rect.height)));
    return Math.round(ratio * (items.length - 1));
  };
  const previous = current !== null ? items[current - 1] : undefined;
  const next = current !== null && !atEnd ? items[current + 1] : undefined;
  return (
    <div ref={strip} className="pointer-events-none absolute inset-y-0 left-0 z-40 w-18" data-testid="timeline-minimap">
      <div
        className="pointer-events-auto absolute top-1/2 left-3 w-10 -translate-y-1/2"
        style={{ height: `min(${(items.length - 1) * SPACING}px, max(8px, calc(100% - 4rem)))` }}
      >
        <Nav direction="previous" disabled={!previous} onClick={() => previous && onSelect(previous)} />
        <button
          type="button"
          aria-label={`Jump to message: ${activeItem?.userText ?? "your messages"}`}
          className="absolute inset-y-0 left-0 w-full cursor-pointer bg-transparent focus-visible:ring-2 focus-visible:ring-ring/70 focus-visible:outline-none"
          onMouseMove={(e) => setActive(fromPointer(e))}
          onMouseLeave={() => setActive(null)}
          onBlur={() => setActive(null)}
          onFocus={() => setActive((a) => a ?? current ?? 0)}
          onKeyDown={(e) => {
            if (e.key === "ArrowDown" || e.key === "ArrowUp") {
              e.preventDefault();
              const d = e.key === "ArrowDown" ? 1 : -1;
              setActive((a) => Math.max(0, Math.min(items.length - 1, (a ?? 0) + d)));
            } else if (e.key === "Home" || e.key === "End") {
              e.preventDefault();
              setActive(e.key === "Home" ? 0 : items.length - 1);
            } else if ((e.key === "Enter" || e.key === " ") && activeItem) {
              e.preventDefault();
              onSelect(activeItem);
            }
          }}
          onClick={(e) => {
            const item = items[fromPointer(e)];
            if (item) onSelect(item);
            e.currentTarget.blur();
          }}
        >
          {items.map((item, i) => {
            const distance = active === null ? null : Math.abs(i - active);
            return (
              <span
                key={item.id}
                aria-hidden
                data-in-view={inView.includes(item.id)}
                data-current={i === current}
                style={{ top: `${top(i, items.length)}%` }}
                className={cn(
                  "pointer-events-none absolute left-0 h-0.5 w-6 origin-left -translate-y-1/2 rounded-full transition-transform duration-150",
                  "after:absolute after:inset-0 after:rounded-full after:bg-foreground/55 after:opacity-0 after:transition-opacity after:duration-150 data-[in-view=true]:after:opacity-100",
                  distance === 0 ? "bg-muted-foreground/60" : "bg-muted-foreground/25",
                  distance === 0
                    ? "scale-x-100"
                    : distance === 1
                      ? "scale-x-[0.667]"
                      : distance === 2
                        ? "scale-x-[0.417]"
                        : "scale-x-[0.333]",
                )}
              />
            );
          })}
          {activeItem && (
            <span
              className="pointer-events-none absolute left-8 w-80"
              style={{
                top: `${top(active ?? 0, items.length)}%`,
                transform: `translateY(${active === 0 ? "0%" : active === items.length - 1 ? "-100%" : "-50%"})`,
              }}
            >
              <span className="dropdown-glass block rounded-xl p-3 text-left text-popover-foreground shadow-xl shadow-black/25">
                <span className="block truncate text-sm leading-5 font-medium">{activeItem.userText || "Your message"}</span>
                {activeItem.assistantText && (
                  <span className="mt-1 line-clamp-3 text-sm leading-5 text-muted-foreground">{activeItem.assistantText}</span>
                )}
              </span>
            </span>
          )}
        </button>
        <Nav direction="next" disabled={!next} onClick={() => next && onSelect(next)} />
      </div>
    </div>
  );
}

function Nav({ direction, disabled, onClick }: { direction: "previous" | "next"; disabled: boolean; onClick(): void }) {
  const previous = direction === "previous";
  const label = previous ? "Previous turn" : "Next turn";
  const Icon = previous ? ChevronUpIcon : ChevronDownIcon;
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <span
            className={cn(
              "absolute left-1 z-10 inline-flex -translate-x-1/2 opacity-0 transition-opacity duration-150 hover:opacity-100 focus-within:opacity-100",
              previous ? "bottom-[calc(100%+2px)]" : "top-[calc(100%+2px)]",
            )}
          />
        }
      >
        <Button aria-label={label} disabled={disabled} onClick={onClick} size="icon-micro" variant="ghost-muted">
          <Icon className="size-4 text-foreground/90" />
        </Button>
      </TooltipTrigger>
      <TooltipPopup side={previous ? "top" : "bottom"}>{label}</TooltipPopup>
    </Tooltip>
  );
}
