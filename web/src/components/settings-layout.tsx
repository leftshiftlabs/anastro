import type { ComponentProps, ReactNode } from "react";
import { cn } from "@/lib/utils";

// T3 Code's settings layout (settingsLayout.tsx, SettingsGroup.tsx), without its scopes and search.

/** A bordered card of rows, divided. */
export function SettingsGroup({
  variant = "grouped",
  className,
  ...props
}: ComponentProps<"div"> & { variant?: "grouped" | "plain" }) {
  return (
    <div
      data-slot="settings-group"
      {...props}
      className={cn(
        "relative overflow-visible text-foreground",
        variant === "grouped"
          ? "rounded-xl border border-border/60 bg-card/40 shadow-xs/5 [&>*+*]:border-t [&>*+*]:border-border/50 [&>[data-slot=settings-row]]:rounded-none"
          : "space-y-3",
        className,
      )}
    />
  );
}

/** A titled section: a heading with an optional action, over a group. */
export function SettingsSection({
  title,
  description,
  icon,
  headerAction,
  variant = "grouped",
  children,
  className,
  ...props
}: Omit<ComponentProps<"section">, "title"> & {
  title: string;
  description?: ReactNode;
  icon?: ReactNode;
  headerAction?: ReactNode;
  variant?: "grouped" | "plain";
}) {
  return (
    <section aria-label={title} className={cn("@container/settings-section space-y-2.5", className)} {...props}>
      <div className="flex min-h-7 flex-col items-start gap-3 px-3 sm:px-4 @min-[36rem]/settings-section:flex-row @min-[36rem]/settings-section:justify-between @min-[36rem]/settings-section:gap-4">
        <div className="min-w-0 @min-[36rem]/settings-section:flex-1">
          <h2 className="flex min-h-7 items-center gap-2 text-base font-semibold text-foreground">
            {icon}
            {title}
          </h2>
          {description && <p className="max-w-2xl text-xs text-muted-foreground">{description}</p>}
        </div>
        {headerAction && <div className="flex min-h-7 w-full min-w-0 flex-wrap items-center gap-2 @min-[36rem]/settings-section:w-auto @min-[36rem]/settings-section:shrink-0">{headerAction}</div>}
      </div>
      <SettingsGroup variant={variant}>{children}</SettingsGroup>
    </section>
  );
}

/** A row: title and description on the left, its control on the right; children below. */
export function SettingsRow({
  title,
  description,
  status,
  control,
  children,
  className,
  ...props
}: Omit<ComponentProps<"div">, "title"> & {
  title: ReactNode;
  description?: ReactNode;
  status?: ReactNode;
  control?: ReactNode;
}) {
  return (
    <div
      data-slot="settings-row"
      className={cn("@container/settings-row rounded-xl px-3 sm:px-4", children ? "pt-3 pb-3" : "py-3", className)}
      {...props}
    >
      <div className="flex flex-col gap-3 @min-[32rem]/settings-row:grid @min-[32rem]/settings-row:grid-cols-[minmax(0,1fr)_auto] @min-[32rem]/settings-row:items-center @min-[32rem]/settings-row:gap-8">
        <div className="min-w-0 flex-1 space-y-1">
          <div className="flex min-h-5 min-w-0 items-center gap-1.5 text-sm font-medium text-foreground">{title}</div>
          {description && (
            <p className="max-w-2xl text-xs leading-normal text-pretty text-muted-foreground">{description}</p>
          )}
          {status && <div className="pt-0.5 text-xs text-muted-foreground">{status}</div>}
        </div>
        {control && (
          <div className="flex w-full min-w-0 shrink-0 flex-wrap items-center gap-2 @min-[32rem]/settings-row:w-auto @min-[32rem]/settings-row:justify-end">
            {control}
          </div>
        )}
      </div>
      {children}
    </div>
  );
}

/** A row that says there's nothing here yet. */
export function SettingsEmpty({ children }: { children: ReactNode }) {
  return <div className="px-3 py-4 text-sm text-muted-foreground sm:px-4">{children}</div>;
}

/** Skeleton rows while a group loads. */
export function SettingsLoading({ rows = 2 }: { rows?: number }) {
  return (
    <>
      {Array.from({ length: rows }, (_, i) => (
        <div key={i} className="space-y-2 px-3 py-3.5 sm:px-4" aria-busy="true">
          <div className="h-3.5 w-40 animate-pulse rounded bg-border/60" />
          <div className="h-3 w-64 animate-pulse rounded bg-border/40" />
        </div>
      ))}
    </>
  );
}

/** A labelled form field, label above. */
export function Field({
  label,
  hint,
  children,
  className,
}: {
  label: ReactNode;
  hint?: ReactNode;
  children: ReactNode;
  className?: string;
}) {
  return (
    <label className={cn("flex min-w-0 flex-col gap-1.5", className)}>
      <span className="text-xs font-medium text-foreground">{label}</span>
      {children}
      {hint && <span className="text-xs text-muted-foreground">{hint}</span>}
    </label>
  );
}
