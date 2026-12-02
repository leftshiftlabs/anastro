import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { GaugeIcon } from "lucide-react";
import { useEffect, useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { inferenceAccountQuery } from "@/api/queries";
import type { Thread } from "@/api/types";
import { upcoming } from "@/lib/format";
import { resetOutcome } from "@/lib/inference";
import { Confirm } from "../confirm";
import { notify } from "../notices";
import { Alert, AlertDescription, AlertTitle } from "../ui/alert";
import { Button } from "../ui/button";
import { showToast } from "../ui/toast";

export function limitDescription(t: Thread, now = Date.now()): string {
  const limit = t.usage_limit;
  if (!limit) return "Usage limit reached. Reset time unavailable; retry manually.";
  const reset = Date.parse(limit.reset_at);
  const zone = new Intl.DateTimeFormat().resolvedOptions().timeZone;
  const resumes = Date.parse(limit.resume_at ?? limit.reset_at);
  if (limit.auto_resume) return `Resumes ${upcoming(resumes)} (${zone}). Limit resets ${upcoming(reset)}.`;
  return reset > now
    ? `Paused until ${upcoming(reset)} (${zone}), when the usage limit resets.`
    : `The usage limit reset at ${upcoming(reset)} (${zone}). Retry to continue.`;
}

/** Recovery choices are saved on the control plane; no browser timer dispatches work. */
export function UsageLimitBanner({ thread }: { thread: Thread }) {
  const qc = useQueryClient();
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const update = () => setNow(Date.now());
    const timer = setInterval(update, 15_000);
    window.addEventListener("focus", update);
    return () => { clearInterval(timer); window.removeEventListener("focus", update); };
  }, []);
  const change = useMutation({
    mutationFn: (body: { auto_resume?: boolean; snooze?: boolean }) => call(api.PATCH("/v1/threads/{id}/limit-recovery", {
      params: { path: { id: thread.id } }, body: { id: thread.usage_limit!.id, ...body },
    })),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ["thread", thread.id] });
      void qc.invalidateQueries({ queryKey: ["threads"] });
    },
    onError: (e) => notify(errorMessage(e)),
  });
  const account = useQuery({ ...inferenceAccountQuery(thread.usage_limit?.account ?? ""), enabled: !!thread.usage_limit?.account });
  const credits = account.data?.usage?.reset_credits?.available ?? 0;
  const redeem = useMutation({
    mutationFn: (id: string) => call(api.POST("/v1/inference/accounts/{id}/reset", { params: { path: { id } }, body: {} })),
    onSuccess: (r) => {
      showToast(resetOutcome[r.outcome], r.account.label);
      qc.setQueryData(inferenceAccountQuery(r.account.id).queryKey, r.account);
      void qc.invalidateQueries({ queryKey: ["inference", r.account.org, "accounts"] });
      void qc.invalidateQueries({ queryKey: ["thread", thread.id] });
      void qc.invalidateQueries({ queryKey: ["threads"] });
    },
    onError: (e) => notify(`Using a reset: ${errorMessage(e)}`),
  });
  const limit = thread.usage_limit;
  const future = !!limit && Date.parse(limit.reset_at) > now;
  const snoozed = future && Date.parse(thread.snoozed_until ?? "") === Date.parse(limit.reset_at);
  return (
    <Alert variant="warning" className="mx-4 mt-3 shrink-0">
      <GaugeIcon />
      <AlertTitle>Usage limit reached</AlertTitle>
      <AlertDescription>
        <span>{limitDescription(thread, now)}</span>
        {limit && <span className="mt-2 flex flex-wrap gap-2">
          <Button variant="outline" size="xs" disabled={change.isPending || (!future && !limit.auto_resume)}
            onClick={() => change.mutate({ auto_resume: !limit.auto_resume })}>
            {limit.auto_resume ? "Cancel auto-resume" : "Resume at reset"}
          </Button>
          <Button variant="outline" size="xs" disabled={change.isPending || !future}
            onClick={() => change.mutate({ snooze: !snoozed })}>
            {snoozed ? "Wake now" : "Snooze until reset"}
          </Button>
          {account.data && credits > 0 && (
            <Confirm
              title={`Use a reset on ${account.data.label}?`}
              description="It spends one of the plan's reset credits to refill its limits now. Paused threads then resume."
              action="Use reset"
              onConfirm={() => redeem.mutate(account.data.id)}
              trigger={
                <Button variant="outline" size="xs" disabled={redeem.isPending}>
                  Use a reset ({credits} left)
                </Button>
              }
            />
          )}
        </span>}
      </AlertDescription>
    </Alert>
  );
}
