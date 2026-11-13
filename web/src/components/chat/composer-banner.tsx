// T3 Code's composer banners (MIT; see THIRD_PARTY_NOTICES.md): ComposerBanner's
// attached surface, rows, count and toggle, for what sits on top of the
// composer (a pending approval, a question, the queue).
import { mergeProps } from "@base-ui/react/merge-props";
import { useRender } from "@base-ui/react/use-render";
import { ChevronDownIcon, XIcon } from "lucide-react";
import type { ComponentProps } from "react";
import { cn } from "@/lib/utils";
import { Button } from "../ui/button";
import { ScrollArea } from "../ui/scroll-area";

type Variant = "default" | "warning";

/** Tucked under the composer's top edge, a little narrower than it. */
function Attachment({ className, ...props }: ComponentProps<"div">) {
  return (
    <div
      data-slot="composer-banner-attachment"
      className={cn(
        "relative z-0 mx-auto -mb-4 w-[calc(100%-1.5rem)]",
        "[&+[data-slot=composer-banner-attachment]>[data-slot=composer-banner]]:rounded-t-none [&+[data-slot=composer-banner-attachment]>[data-slot=composer-banner]]:border-t-0",
        className,
      )}
      {...props}
    />
  );
}

function Root({
  className,
  variant = "default",
  density = "default",
  ...props
}: ComponentProps<"div"> & { variant?: Variant; density?: "default" | "spacious" }) {
  return (
    <div
      data-slot="composer-banner"
      data-variant={variant}
      className={cn(
        "@container min-w-0 rounded-t-2xl border border-b-0 px-1 pt-1 pb-5 text-xs/4 shadow-composer backdrop-blur-(--glass-blur) dark:shadow-composer-dark",
        "[--composer-banner-icon-column:--spacing(7)] sm:[--composer-banner-icon-column:--spacing(6)]",
        variant === "warning"
          ? "border-warning/28 bg-[color-mix(in_srgb,var(--warning)_8%,var(--card))]"
          : "border-[rgb(0_0_0/8%)] bg-card/(--glass-opacity) dark:border-[color-mix(in_srgb,var(--color-white)_5%,transparent)]",
        density === "spacious" && "px-3 pt-3",
        className,
      )}
      {...props}
    />
  );
}

function Row({ className, render, layout = "inline", ...props }: useRender.ComponentProps<"div"> & { layout?: "inline" | "approval" }) {
  return useRender({
    defaultTagName: "div",
    render,
    props: mergeProps<"div">(
      {
        className: cn(
          "group/banner-row grid min-h-(--composer-banner-icon-column) max-md:min-h-11 w-full min-w-0 grid-cols-[var(--composer-banner-icon-column)_minmax(0,1fr)_auto] items-center gap-x-1 text-start",
          "[&:is(button)]:cursor-pointer [&:is(button)]:rounded-md [&:is(button)]:focus-visible:outline-2 [&:is(button)]:focus-visible:-outline-offset-2 [&:is(button)]:focus-visible:outline-ring",
          layout === "approval" && "items-start gap-x-2 gap-y-3",
          className,
        ),
        "data-composer-banner-row": "true",
        "data-composer-banner-layout": layout,
      } as ComponentProps<"div">,
      props,
    ),
  });
}

function Icon({ className, ...props }: ComponentProps<"span">) {
  return (
    <span
      aria-hidden
      data-slot="composer-banner-icon"
      className={cn(
        "col-start-1 row-start-1 flex w-(--composer-banner-icon-column) min-w-0 flex-none items-center justify-center text-muted-foreground [&>svg]:size-3",
        "group-data-[composer-banner-layout=approval]/banner-row:pt-0.5 group-data-[composer-banner-layout=approval]/banner-row:text-warning group-data-[composer-banner-layout=approval]/banner-row:[&>svg]:size-4",
        className,
      )}
      {...props}
    />
  );
}

function Content({ className, ...props }: ComponentProps<"span">) {
  return (
    <span
      data-slot="composer-banner-content"
      className={cn("col-start-2 row-start-1 flex min-w-0 items-center gap-1", "@max-[560px]:group-data-[composer-banner-layout=approval]/banner-row:col-end-4", className)}
      {...props}
    />
  );
}

function Actions({ className, ...props }: ComponentProps<"span">) {
  return (
    <span
      data-slot="composer-banner-actions"
      className={cn(
        "col-start-3 row-start-1 flex flex-wrap items-center justify-end gap-1",
        "group-data-[composer-banner-layout=approval]/banner-row:self-center group-data-[composer-banner-layout=approval]/banner-row:gap-1.5 @max-[560px]:group-data-[composer-banner-layout=approval]/banner-row:col-start-2 @max-[560px]:group-data-[composer-banner-layout=approval]/banner-row:col-end-4 @max-[560px]:group-data-[composer-banner-layout=approval]/banner-row:row-start-2",
        className,
      )}
      {...props}
    />
  );
}

function Count({ className, ...props }: ComponentProps<"span">) {
  return <span className={cn("inline-flex min-w-(--composer-banner-icon-column,1em) flex-none justify-center font-medium text-muted-foreground tabular-nums", className)} {...props} />;
}

function ToggleIcon({ expanded }: { expanded: boolean }) {
  return (
    <Button render={<span aria-hidden />} size="icon-xs" variant="ghost" tabIndex={-1} className="pointer-events-none">
      <ChevronDownIcon className={cn("size-3.5", !expanded && "rotate-180")} />
    </Button>
  );
}

function Dismiss({ className, children, ...props }: ComponentProps<typeof Button>) {
  return (
    <Button size="icon-xs" variant="ghost" className={className} {...props}>
      {children ?? <XIcon className="size-3.5" />}
    </Button>
  );
}

/** What a banner holds below its row, scrolling past a height. */
function Scroll({ className, children, ...props }: ComponentProps<typeof ScrollArea>) {
  return (
    <ScrollArea radius="none" scrollFade className={cn("h-auto max-h-[min(24rem,40dvh)]", className)} {...props}>
      <div className="[[data-has-overflow-y]>&]:pe-2">{children}</div>
    </ScrollArea>
  );
}

/** Lined up with the row's content, past its icon. */
function Body({ className, ...props }: ComponentProps<"div">) {
  return <div className={cn("min-w-0 ps-8 sm:ps-7", className)} {...props} />;
}

export const ComposerBanner = { Attachment, Root, Row, Icon, Content, Actions, Count, ToggleIcon, Dismiss, Scroll, Body };
