import { Dialog as SheetPrimitive } from "@base-ui/react/dialog";
import type { CSSProperties } from "react";
import { cn } from "@/lib/utils";

const Sheet = SheetPrimitive.Root;

function SheetBackdrop({ className, ...props }: SheetPrimitive.Backdrop.Props) {
  return (
    <SheetPrimitive.Backdrop
      className={cn(
        "fixed inset-0 z-(--z-sheet) bg-background/60 backdrop-blur-xs transition-all duration-200 data-ending-style:opacity-0 data-starting-style:opacity-0",
        className,
      )}
      data-slot="sheet-backdrop"
      {...props}
    />
  );
}

function SheetViewport({ className, side, ...props }: SheetPrimitive.Viewport.Props & { side?: "right" | "left" }) {
  return (
    <SheetPrimitive.Viewport
      className={cn(
        "fixed inset-0 z-(--z-sheet) grid",
        side === "left" && "flex justify-start",
        side === "right" && "flex justify-end",
        className,
      )}
      data-slot="sheet-viewport"
      {...props}
    />
  );
}

/** A dialog that slides in from a side (T3 Code's ui/sheet.tsx). */
function SheetPopup({
  className,
  children,
  keepMounted = false,
  transitionDurationMs,
  side = "right",
  style,
  ...props
}: SheetPrimitive.Popup.Props & {
  keepMounted?: boolean;
  transitionDurationMs?: number;
  side?: "right" | "left";
}) {
  const transitionStyle =
    transitionDurationMs === undefined ? undefined : ({ transitionDuration: `${transitionDurationMs}ms` } satisfies CSSProperties);
  return (
    <SheetPrimitive.Portal keepMounted={keepMounted}>
      <SheetBackdrop style={transitionStyle} />
      <SheetViewport side={side}>
        <SheetPrimitive.Popup
          className={cn(
            "relative flex max-h-full min-h-0 w-full min-w-0 flex-col bg-popover not-dark:bg-clip-padding pt-[env(safe-area-inset-top)] pr-[env(safe-area-inset-right)] pb-[env(safe-area-inset-bottom)] pl-[env(safe-area-inset-left)] text-popover-foreground shadow-lg/5 transition-[opacity,translate] duration-200 ease-in-out will-change-transform before:pointer-events-none before:absolute before:inset-0 before:shadow-[0_1px_--theme(--color-black/4%)] data-ending-style:opacity-0 data-starting-style:opacity-0 max-sm:before:hidden dark:before:shadow-[0_-1px_--theme(--color-white/6%)]",
            side === "left" &&
              "data-ending-style:-translate-x-8 data-starting-style:-translate-x-8 w-[calc(100%-(--spacing(12)))] max-w-md border-e",
            side === "right" &&
              "col-start-2 w-[calc(100%-(--spacing(12)))] max-w-md border-s data-ending-style:translate-x-8 data-starting-style:translate-x-8",
            className,
          )}
          data-slot="sheet-popup"
          style={{ ...transitionStyle, ...style }}
          {...props}
        >
          {children}
        </SheetPrimitive.Popup>
      </SheetViewport>
    </SheetPrimitive.Portal>
  );
}

export { Sheet, SheetBackdrop, SheetPopup };
