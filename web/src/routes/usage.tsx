// Settings → Usage (mod+U), after T3 Code's UsagePage (MIT; see
// THIRD_PARTY_NOTICES.md): the gateway's record of your model calls (§17.3)
// over a period, its total, each day's, and by account and model. The
// gateway records tokens, not prices, so there's no cost to show.
import { queryOptions, useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { inferenceAccountsQuery } from "@/api/queries";
import type { UsageEntry } from "@/api/types";
import { Choice } from "@/components/page";
import { SettingsEmpty, SettingsLoading, SettingsSection } from "@/components/settings-layout";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { Tooltip, TooltipPopup, TooltipTrigger } from "@/components/ui/tooltip";
import { short } from "@/lib/format";
import { fmt, totalsBy } from "@/lib/inference";
import { useCurrent } from "@/lib/org";
import { SettingsPage } from "./settings";

/** T3 Code's usage periods. */
export const PERIODS = [
  { days: 1, label: "Past 24h" },
  { days: 7, label: "7 days" },
  { days: 30, label: "30 days" },
  { days: 90, label: "90 days" },
] as const;

const usageSince = (org: string, all: boolean, since: string) =>
  queryOptions({
    queryKey: ["inference", org, "usage", { all, since }],
    queryFn: () => call(api.GET("/v1/inference/usage", { params: { query: { org, all, since } } })),
    retry: false,
  });

/** The UTC days from `days` ago to today, oldest first, as the gateway names them. */
export function periodDays(days: number, now = new Date()): string[] {
  return Array.from({ length: days }, (_, i) => new Date(now.getTime() - (days - 1 - i) * 86_400_000).toISOString().slice(0, 10));
}

const tokens = (e: Pick<UsageEntry, "input_tokens" | "output_tokens">) => e.input_tokens + e.output_tokens;

export function UsageSettings() {
  const { org } = useCurrent();
  const [days, setDays] = useState<number>(30);
  const [all, setAll] = useState(false);
  // A day's start, so the query keeps its key through the day.
  const since = `${periodDays(days)[0]}T00:00:00Z`;
  const usage = useQuery({ ...usageSince(org?.id ?? "", all, since), enabled: !!org });
  const accounts = useQuery({ ...inferenceAccountsQuery(org?.id ?? ""), enabled: !!org });
  const admin = org?.role === "owner" || org?.role === "admin";
  const entries = usage.data ?? [];
  const total = entries.reduce((n, e) => n + tokens(e), 0);
  const requests = entries.reduce((n, e) => n + e.requests, 0);
  const cached = entries.reduce((n, e) => n + e.cached_tokens, 0);
  const byDay = new Map<string, number>();
  for (const e of entries) byDay.set(e.day, (byDay.get(e.day) ?? 0) + tokens(e));
  const shownDays = periodDays(Math.max(days, 7));
  const peak = Math.max(1, ...shownDays.map((d) => byDay.get(d) ?? 0));
  const label = (id: string) => accounts.data?.find((a) => a.id === id)?.label ?? short(id);
  const byAccount = totalsBy(entries, (e) => e.account);
  const byModel = totalsBy(entries, (e) => `${e.account} ${e.model}`);
  return (
    <SettingsPage title="Usage">
      <SettingsSection
        title="Tokens"
        description="Your model calls through the gateway, as it recorded them."
        headerAction={
          <div className="flex w-full min-w-0 flex-wrap items-center gap-2 @min-[36rem]/settings-section:w-auto">
            {admin && (
              <Choice
                label="Whose usage"
                size="xs"
                className="min-w-0 flex-1 @min-[36rem]/settings-section:min-w-32 @min-[36rem]/settings-section:flex-none"
                value={all ? "all" : "me"}
                onChange={(v) => setAll(v === "all")}
                options={[
                  ["me", "Just me"],
                  ["all", "Everyone"],
                ]}
              />
            )}
            <Choice label="Usage period" size="xs" className="min-w-0 flex-1 @min-[36rem]/settings-section:min-w-32 @min-[36rem]/settings-section:flex-none" value={String(days)} onChange={(v) => setDays(Number(v))} options={PERIODS.map((p) => [String(p.days), p.label] as const)} />
          </div>
        }
        variant="plain"
      >
        {usage.isError ? (
          <SettingsEmpty>{errorMessage(usage.error)}</SettingsEmpty>
        ) : usage.isPending ? (
          <SettingsLoading rows={1} />
        ) : (
          <div className="grid min-w-0 gap-6 px-3 sm:px-4 @min-[42rem]/settings-section:grid-cols-[minmax(0,18rem)_minmax(0,1fr)]">
            <div className="flex min-w-0 flex-col gap-5">
              <div className="flex flex-col gap-1">
                <span className="text-4xl font-semibold text-foreground tabular-nums" aria-label={`${total.toLocaleString()} tokens`}>
                  {fmt(total)}
                </span>
                <span className="text-xs text-muted-foreground">
                  {requests.toLocaleString()} requests · {fmt(cached)} cached input
                </span>
              </div>
              {byAccount.map(([account, t]) => {
                const n = t.input + t.output;
                return (
                  <div key={account} className="flex flex-col gap-1">
                    <div className="flex items-baseline justify-between gap-4">
                      <span className="min-w-0 truncate text-sm text-foreground">{label(account)}</span>
                      <span className="text-xs text-muted-foreground tabular-nums">{fmt(n)}</span>
                    </div>
                    <span className="relative h-1 rounded-full bg-muted-foreground/20">
                      <span className="absolute inset-y-0 left-0 rounded-full bg-primary" style={{ width: `${total ? (n / total) * 100 : 0}%` }} />
                    </span>
                  </div>
                );
              })}
            </div>
            <div role="img" aria-label="Tokens by day" className="flex h-40 items-end gap-px rounded-xl border border-border/60 bg-card/40 p-3">
              {shownDays.map((d) => {
                const n = byDay.get(d) ?? 0;
                return (
                  <Tooltip key={d}>
                    <TooltipTrigger render={<span className="flex h-full min-w-0 flex-1 items-end" />}>
                      <span className="w-full rounded-t-sm bg-primary/70 hover:bg-primary" style={{ height: `${Math.max(n ? 3 : 0, (n / peak) * 100)}%` }} />
                    </TooltipTrigger>
                    <TooltipPopup side="top">
                      {d}: {n.toLocaleString()} tokens
                    </TooltipPopup>
                  </Tooltip>
                );
              })}
            </div>
          </div>
        )}
      </SettingsSection>
      <SettingsSection title="By model">
        {usage.isPending ? (
          <SettingsLoading rows={1} />
        ) : byModel.length === 0 ? (
          <SettingsEmpty>No requests in this period.</SettingsEmpty>
        ) : (
          <Table>
            <TableHeader>
              <TableRow className="hover:bg-transparent">
                <TableHead className="ps-4">Model</TableHead>
                <TableHead>Account</TableHead>
                <TableHead className="text-right">Requests</TableHead>
                <TableHead className="text-right">Input</TableHead>
                <TableHead className="text-right">Cached</TableHead>
                <TableHead className="text-right">Output</TableHead>
                <TableHead className="pe-4 text-right">Share</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {byModel.map(([k, t]) => {
                const [account, model] = [k.slice(0, k.indexOf(" ")), k.slice(k.indexOf(" ") + 1)];
                return (
                  <TableRow key={k}>
                    <TableCell className="ps-4 font-mono">{model}</TableCell>
                    <TableCell>{label(account)}</TableCell>
                    <TableCell className="text-right tabular-nums">{fmt(t.requests)}</TableCell>
                    <TableCell className="text-right tabular-nums">{fmt(t.input)}</TableCell>
                    <TableCell className="text-right tabular-nums">{fmt(t.cached)}</TableCell>
                    <TableCell className="text-right tabular-nums">{fmt(t.output)}</TableCell>
                    <TableCell className="pe-4 text-right tabular-nums">{total ? `${Math.round(((t.input + t.output) / total) * 100)}%` : "–"}</TableCell>
                  </TableRow>
                );
              })}
            </TableBody>
          </Table>
        )}
      </SettingsSection>
    </SettingsPage>
  );
}
