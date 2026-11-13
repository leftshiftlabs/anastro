import { Check, Copy } from "lucide-react";
import { type ComponentProps, type ReactNode, useState } from "react";
import { cn } from "@/lib/utils";
import { RightPanelReopen } from "./inspector";
import { NavToggle } from "./nav-toggle";
import { Button } from "./ui/button";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "./ui/select";

/** Copy a value, saying so for a moment. */
export function CopyButton({ text, label = "Copy" }: { text: string; label?: string }) {
  const [done, setDone] = useState(false);
  return (
    <Button
      size="xs"
      variant="outline"
      onClick={() => {
        void navigator.clipboard?.writeText(text);
        setDone(true);
        setTimeout(() => setDone(false), 1500);
      }}
    >
      {done ? <Check /> : <Copy />} {done ? "Copied" : label}
    </Button>
  );
}

/** A secret or code to read off the screen, in mono. */
export function CodeBox({ children, className, ...props }: ComponentProps<"code">) {
  return (
    <code
      className={cn("block rounded-lg border bg-background px-3 py-2 font-mono text-xs break-all text-foreground dark:bg-input/32", className)}
      {...props}
    >
      {children}
    </code>
  );
}

/** A labelled select over `[value, label]` options (T3 Code's Base UI select). */
export function Choice<T extends string>({
  label,
  value,
  options,
  onChange,
  size = "sm",
  className,
  disabled,
}: {
  label: string;
  value: T;
  options: readonly (readonly [T, string])[];
  onChange(value: T): void;
  size?: "xs" | "sm" | "default";
  className?: string;
  disabled?: boolean;
}) {
  return (
    <Select
      value={value}
      onValueChange={(v) => v !== null && onChange(v as T)}
      items={options.map(([value, label]) => ({ value, label }))}
      disabled={disabled}
    >
      <SelectTrigger aria-label={label} size={size} className={cn("w-auto min-w-32", className)}>
        <SelectValue />
      </SelectTrigger>
      <SelectPopup>
        {options.map(([v, l]) => (
          <SelectItem key={v} value={v}>
            {l}
          </SelectItem>
        ))}
      </SelectPopup>
    </Select>
  );
}

/** A page's top bar, as tall as the sidebar's (T3 Code's workspace topbar). */
export function PageHeader({
  title,
  titleLabel,
  context,
  children,
  className,
}: {
  title: ReactNode;
  titleLabel?: string;
  context?: ReactNode;
  children?: ReactNode;
  className?: string;
}) {
  return (
    <header
      className={cn("flex h-(--workspace-topbar-height) shrink-0 items-center gap-3 border-b ps-5 pe-3", className)}
    >
      <NavToggle />
      <h1 aria-label={titleLabel} className="truncate text-sm font-semibold">{title}</h1>
      {context && <span className="truncate text-sm text-muted-foreground">{context}</span>}
      <div className="ms-auto flex shrink-0 items-center gap-2">
        {children}
        <RightPanelReopen />
      </div>
    </header>
  );
}

/** The scrolling body under a header, in a readable column. */
export function PageBody({
  className,
  width = "readable",
  ...props
}: ComponentProps<"div"> & { width?: "readable" | "wide" | "full" }) {
  return (
    <div className="min-h-0 flex-1 overflow-y-auto">
      <div
        className={cn(
          "mx-auto flex w-full flex-col gap-8 px-5 pt-6 pb-12 sm:px-6",
          width === "readable" && "max-w-4xl",
          width === "wide" && "max-w-6xl",
          className,
        )}
        {...props}
      />
    </div>
  );
}

/** A labelled number for a summary strip. */
export function Stat({ label, value, detail }: { label: string; value: ReactNode; detail?: ReactNode }) {
  return (
    <div className="min-w-0 rounded-xl border border-border/60 bg-card/40 px-4 py-3 shadow-xs/5">
      <div className="text-xs text-muted-foreground">{label}</div>
      <div className="mt-1 truncate text-lg font-semibold tabular-nums">{value}</div>
      {detail && <div className="truncate text-xs text-muted-foreground">{detail}</div>}
    </div>
  );
}

/** How full something is: a thin bar, amber past 80%, red at 100%. */
export function Meter({ used, label, className }: { used: number; label: string; className?: string }) {
  const pct = Math.max(0, Math.min(100, Math.round(used * 100)));
  return (
    <div
      role="meter"
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={pct}
      className={cn("h-1.5 w-full overflow-hidden rounded-full bg-input/60", className)}
    >
      <div
        className={cn("h-full rounded-full", pct >= 100 ? "bg-destructive" : pct >= 80 ? "bg-warning" : "bg-primary")}
        style={{ width: `${pct}%` }}
      />
    </div>
  );
}
