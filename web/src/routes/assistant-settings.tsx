// Settings → Assistant (docs/assistant.md §9, §10): what it watches, when it
// tells you, its model for background runs, pausing it, and turning it off.
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useId, useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import type { components } from "@/api/cluster";
import { projectsQuery } from "@/api/queries";
import { modelsQuery } from "@/components/chat/model-picker";
import { Confirm } from "@/components/confirm";
import { notify } from "@/components/notices";
import { SettingsEmpty, SettingsLoading, SettingsRow, SettingsSection } from "@/components/settings-layout";
import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/switch";
import { useCurrent } from "@/lib/org";
import { SettingsPage } from "./settings";
import { assistantQuery, TimezoneInput, when } from "./assistant";

type Assistant = components["schemas"]["Assistant"];
type Update = components["schemas"]["UpdateAssistant"];

const NUDGES = [
  [10 * 60, "10 minutes"],
  [30 * 60, "30 minutes"],
  [60 * 60, "1 hour"],
  [2 * 3600, "2 hours"],
  [4 * 3600, "4 hours"],
] as const;

const select = "h-8 rounded-md border bg-background px-2 text-sm";

export function AssistantSettings() {
  const { org } = useCurrent();
  const a = useQuery({ ...assistantQuery(org?.id ?? ""), enabled: !!org });
  return (
    <SettingsPage title="Assistant">
      {!org || a.isPending ? (
        <SettingsSection title="Assistant">
          <SettingsLoading />
        </SettingsSection>
      ) : a.isError ? (
        <p className="text-destructive-foreground">{errorMessage(a.error)}</p>
      ) : !a.data ? (
        <SettingsSection title="Assistant">
          <SettingsEmpty>
            Your assistant is off in {org.name}.{" "}
            <Link to="/assistant" className="text-primary hover:underline">
              Turn it on
            </Link>
          </SettingsEmpty>
        </SettingsSection>
      ) : (
        <Form org={org.id} orgName={org.name} assistant={a.data} />
      )}
    </SettingsPage>
  );
}

function Form({ org, orgName, assistant: a }: { org: string; orgName: string; assistant: Assistant }) {
  const qc = useQueryClient();
  const tzId = useId();
  const projects = (useQuery(projectsQuery).data ?? []).filter((p) => p.org_id === org && !p.one_off_for);
  const models = useQuery(modelsQuery);
  const ids = [...new Set((models.data?.data ?? []).map((m) => m.id))];
  const [timezone, setTimezone] = useState(a.timezone);
  const update = useMutation({
    mutationFn: (body: Update) => call(api.PATCH("/v1/assistant", { params: { query: { org } }, body })),
    onSuccess: (next) => {
      qc.setQueryData(assistantQuery(org).queryKey, next);
      notify("Saved.");
    },
    onError: (e) => notify(`Saving: ${errorMessage(e)}`),
  });
  const off = useMutation({
    mutationFn: () => call(api.DELETE("/v1/assistant", { params: { query: { org } }, parseAs: "text" })),
    onSuccess: () => {
      qc.setQueryData(assistantQuery(org).queryKey, null);
      notify("Your assistant is off.");
    },
  });
  const toggleProject = (id: string, on: boolean) => {
    const rest = a.projects.slice(1).filter((p) => p !== id);
    update.mutate({ projects: on ? [...rest, id] : rest });
  };
  const pause = (v: string) => {
    if (v === "resume") return update.mutate({ resume: true });
    const now = new Date();
    const until =
      v === "hour"
        ? new Date(now.getTime() + 3600_000)
        : v === "morning"
          ? (() => {
              const d = new Date(now.getTime() + 86_400_000);
              d.setHours(9, 0, 0, 0);
              return d;
            })()
          : v === "week"
            ? new Date(now.getTime() + 7 * 86_400_000)
            : new Date(now.getTime() + 365 * 86_400_000);
    update.mutate({ paused_until: until.toISOString() });
  };
  const paused = a.status === "paused";
  const tzValid = timezone.trim().length > 0;
  return (
    <>
      <SettingsSection title="What it watches" description="Your one-off threads always. It reads only the projects you add here, and starts threads only in them.">
        {projects.length === 0 ? (
          <SettingsEmpty>No projects in {orgName} yet.</SettingsEmpty>
        ) : (
          projects.map((p) => (
            <SettingsRow
              key={p.id}
              title={p.display_name}
              control={
                <Switch aria-label={`Watch ${p.display_name}`} checked={a.projects.includes(p.id)} onCheckedChange={(on) => toggleProject(p.id, on)} />
              }
            />
          ))
        )}
      </SettingsSection>
      <SettingsSection title="When it tells you">
        <SettingsRow
          title="A thread waits on you"
          description="How long a thread of yours waits on your approval or answer before it tells you."
          control={
            <select
              aria-label="Tell me a thread waits on me after"
              className={select}
              value={a.nudge_after_secs}
              onChange={(e) => update.mutate({ nudge_after_secs: Number(e.target.value) })}
            >
              {NUDGES.map(([secs, label]) => (
                <option key={secs} value={secs}>
                  after {label}
                </option>
              ))}
              {!NUDGES.some(([s]) => s === a.nudge_after_secs) && <option value={a.nudge_after_secs}>after {Math.round(a.nudge_after_secs / 60)} minutes</option>}
            </select>
          }
        />
        <SettingsRow
          title="Timezone"
          description="Its timers and the morning brief run in it."
          control={
            <div className="flex w-64 flex-col gap-1">
              <TimezoneInput
                id={tzId}
                value={timezone}
                onChange={setTimezone}
                onBlur={() => tzValid && timezone !== a.timezone && update.mutate({ timezone: timezone.trim() })}
              />
            </div>
          }
        />
      </SettingsSection>
      <SettingsSection title="Model">
        <SettingsRow
          title="Background runs"
          description="Its chat uses the model picked in the chat's composer. Background runs can use a cheaper one."
          control={
            <select
              aria-label="Model for background runs"
              className={select}
              value={a.run_model ?? ""}
              disabled={models.isError}
              onChange={(e) => update.mutate({ run_model: e.target.value })}
            >
              <option value="">Same as the chat</option>
              {ids.map((id) => (
                <option key={id} value={id}>
                  {id}
                </option>
              ))}
              {a.run_model && !ids.includes(a.run_model) && <option value={a.run_model}>{a.run_model}</option>}
            </select>
          }
          status={models.isError ? "No model accounts are linked, so there's nothing to pick from yet." : undefined}
        />
      </SettingsSection>
      <SettingsSection title="Pause and turn off">
        <SettingsRow
          title={paused ? "Background runs are paused" : "Pause background runs"}
          description={
            paused
              ? a.paused_until && new Date(a.paused_until).getTime() - Date.now() < 180 * 86_400_000
                ? `Until ${when(a.paused_until, a.timezone)}. Its chat still works; what happens meanwhile waits for it.`
                : "Until you resume. Its chat still works; what happens meanwhile waits for it."
              : "Its chat still works while it's paused; what happens meanwhile waits for it."
          }
          control={
            paused ? (
              <Button size="sm" variant="outline" onClick={() => pause("resume")}>
                Resume
              </Button>
            ) : (
              <select aria-label="Pause background runs" className={select} value="" onChange={(e) => e.target.value && pause(e.target.value)}>
                <option value="">Pause…</option>
                <option value="hour">For an hour</option>
                <option value="morning">Until tomorrow 09:00</option>
                <option value="week">For a week</option>
                <option value="forever">Until I resume</option>
              </select>
            )
          }
        />
        <SettingsRow
          title="Turn off and forget"
          description="Deletes its memory, timers and notices. Its chat and past runs are kept; turning it on again starts afresh."
          control={
            <Confirm
              trigger={
                <Button size="sm" variant="destructive-outline" disabled={off.isPending}>
                  Turn off
                </Button>
              }
              title="Turn off your assistant?"
              description="It forgets everything it remembered about you, and its timers and notices are deleted. Its chat and past runs are kept."
              action="Turn off and forget"
              onConfirm={() => off.mutate()}
            />
          }
        />
      </SettingsSection>
    </>
  );
}
