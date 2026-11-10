import { useQuery } from "@tanstack/react-query";
import { healthQuery, versionQuery } from "@/api/queries";
import { cn } from "@/lib/utils";

export function StatusBadge() {
  const health = useQuery(healthQuery);
  const version = useQuery(versionQuery);

  const state = health.isPending
    ? "connecting"
    : health.isError
      ? "unreachable"
      : health.data.status === "ok"
        ? `ok · db ${health.data.database}`
        : `degraded · db ${health.data.database}`;

  const color = health.isPending
    ? "bg-muted"
    : !health.isError && health.data.status === "ok"
      ? "bg-emerald-500"
      : "bg-amber-500";

  return (
    <div className="flex items-center gap-2 text-xs text-muted-foreground">
      <span className={cn("size-2 rounded-full", color)} aria-hidden />
      <span>{`apid ${state}`}</span>
      {version.data && <span className="ml-auto font-mono">v{version.data.version}</span>}
    </div>
  );
}
