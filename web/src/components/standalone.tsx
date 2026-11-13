import type { ReactNode } from "react";
import { Mark } from "@/components/mark";

// T3 Code's standalone pages (standalone-page.tsx): one glass card, centred.

export function StandalonePage({ children }: { children: ReactNode }) {
  return (
    <div className="flex h-dvh items-center-safe justify-center overflow-y-auto bg-background pr-[max(1rem,env(safe-area-inset-right))] pl-[max(1rem,env(safe-area-inset-left))] pt-[max(2.5rem,env(safe-area-inset-top))] pb-[max(2.5rem,env(safe-area-inset-bottom))] text-foreground sm:pr-[max(1.5rem,env(safe-area-inset-right))] sm:pl-[max(1.5rem,env(safe-area-inset-left))]">
      <section className="dialog-glass w-full max-w-md rounded-2xl border p-6 text-sm">{children}</section>
    </div>
  );
}

export function StandaloneHeader({ title, description, context }: { title: ReactNode; description?: ReactNode; context?: ReactNode }) {
  return (
    <div>
      <div className="flex items-baseline justify-between gap-3 text-muted-foreground">
        <span className="flex items-center gap-2 font-display text-base font-bold text-foreground">
          <Mark className="size-6" />
          Anastro
        </span>
        {context && <span className="text-xs">{context}</span>}
      </div>
      <h1 className="mt-6 font-display text-xl leading-tight font-bold">{title}</h1>
      {description && <p className="mt-2 text-sm text-muted-foreground">{description}</p>}
    </div>
  );
}

/** A line between ways of doing the same thing. */
export function Or() {
  return (
    <div className="flex items-center gap-3 text-xs text-muted-foreground" aria-hidden>
      <span className="h-px flex-1 bg-border" /> or <span className="h-px flex-1 bg-border" />
    </div>
  );
}
