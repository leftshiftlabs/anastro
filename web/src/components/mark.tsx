import { cn } from "@/lib/utils";

/** Anastro's mark (sites/brand): an A of two hyphae, an agent's (left) and a machine's
 *  (right), joined at the crossbar. Its colors follow the theme. */
export function Mark({ className }: { className?: string }) {
  return (
    <svg viewBox="0 0 48 48" fill="none" strokeLinecap="round" aria-hidden className={cn("size-5 shrink-0", className)}>
      <path d="M11 42C13.5 30 17 17 21.5 7" stroke="var(--agent)" strokeWidth={4.6} />
      <path d="M37 42C34.5 30 31 17 26.5 7" stroke="var(--machine)" strokeWidth={4.6} />
      <path d="M15.6 28C20 25 28 25 32.4 28" stroke="var(--foreground)" strokeWidth={5.2} />
    </svg>
  );
}
