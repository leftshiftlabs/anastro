// Settings → Assistant (docs/assistant.md §9, §10): what it watches, when it
// tells you, its model for background runs, pausing it, and turning it off.
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useId, useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import type { components } from "@/api/cluster";
import { inferenceAccountsQuery, projectsQuery } from "@/api/queries";
import { modelsQuery } from "@/components/chat/model-picker";
import { Confirm } from "@/components/confirm";
import { notify } from "@/components/notices";
import { SettingsEmpty, SettingsLoading, SettingsRow, SettingsSection } from "@/components/settings-layout";
import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/switch";
import { useCurrent } from "@/lib/org";
import { cn } from "@/lib/utils";
import { SettingsPage } from "./settings";
import { assistantQuery, TimezoneInput, when } from "./assistant";
import { ago } from "@/lib/format";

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

const EFFORTS = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];
const CLASSES: [string, string, string][] = [
  ["read", "Read", "Reading threads, pull requests, and connectors' read-only tools"],
  ["self", "Its own", "Its memory, timers, watches and notices"],
  ["delegate", "Delegate", "Starting threads, and messaging or steering your own"],
  ["outward", "Outward", "Connectors' tools that change things, and messaging a teammate's thread"],
  ["destructive", "Destructive", "Connectors' tools marked destructive"],
];
const DEFAULT_RULE: Record<string, string> = { read: "act", self: "act", delegate: "act", outward: "review", destructive: "ask" };
const RULE_WORDS: Record<string, string> = { act: "Go ahead", review: "Review first", ask: "Ask me" };

/** `HH:MM-HH:MM` as its two ends. */
const ends = (w: string | null | undefined): [string, string] => {
  const [a, b] = (w ?? "").split("-");
  return [a || "22:00", b || "07:00"];
};

function Window({ label, value, onChange }: { label: string; value: string; onChange(v: string): void }) {
  const [from, to] = ends(value);
  return (
    <div className="flex items-center gap-1.5">
      <input type="time" aria-label={`${label} from`} className={select} value={from} onChange={(e) => onChange(`${e.target.value}-${to}`)} />
      <span className="text-muted-foreground">to</span>
      <input type="time" aria-label={`${label} to`} className={select} value={to} onChange={(e) => onChange(`${from}-${e.target.value}`)} />
    </div>
  );
}

function ModelSelect({ label, value, ids, none, onChange }: { label: string; value: string | null | undefined; ids: string[]; none: string; onChange(v: string): void }) {
  return (
    <select aria-label={label} className={select} value={value ?? ""} onChange={(e) => onChange(e.target.value)}>
      <option value="">{none}</option>
      {ids.map((id) => (
        <option key={id} value={id}>
          {id}
        </option>
      ))}
      {value && !ids.includes(value) && <option value={value}>{value}</option>}
    </select>
  );
}

function EffortSelect({ label, value, onChange }: { label: string; value: string | null | undefined; onChange(v: string): void }) {
  return (
    <select aria-label={label} className={select} value={value ?? ""} onChange={(e) => onChange(e.target.value)}>
      <option value="">Default effort</option>
      {EFFORTS.map((e) => (
        <option key={e} value={e}>
          {e}
        </option>
      ))}
    </select>
  );
}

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
  const accounts = useQuery(inferenceAccountsQuery(org)).data ?? [];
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
        <SettingsRow
          title="Quiet hours"
          description="Timers, check-ins and notices wait them out. Approvals and questions wait too."
          control={
            <div className="flex flex-wrap items-center gap-2">
              {a.quiet_hours && <Window label="Quiet hours" value={a.quiet_hours} onChange={(quiet_hours) => update.mutate({ quiet_hours })} />}
              <Switch
                aria-label="Quiet hours"
                checked={!!a.quiet_hours}
                onCheckedChange={(on) => update.mutate({ quiet_hours: on ? "22:00-07:00" : "" })}
              />
            </div>
          }
        />
        {a.quiet_hours && (
          <SettingsRow
            title="Urgent notices break quiet hours"
            description="Only what it marks urgent, such as a production problem."
            control={<Switch aria-label="Urgent notices break quiet hours" checked={a.quiet_high} onCheckedChange={(quiet_high) => update.mutate({ quiet_high })} />}
          />
        )}
        <SettingsRow
          title="Working hours"
          description="Connector check-ins run only then."
          control={
            <div className="flex flex-wrap items-center gap-2">
              <Window label="Working hours" value={a.working_hours} onChange={(working_hours) => update.mutate({ working_hours })} />
              <select aria-label="Working days" className={select} value={a.working_days} onChange={(e) => update.mutate({ working_days: e.target.value })}>
                <option value="weekdays">Weekdays</option>
                <option value="daily">Every day</option>
              </select>
            </div>
          }
        />
        <CheckinRow org={org} />
      </SettingsSection>
      <SettingsSection title="Model">
        <SettingsRow
          title="Its chat"
          description="Also set from the chat's model picker."
          control={
            <div className="flex flex-wrap items-center gap-2">
              <ModelSelect label="Model for its chat" value={a.model} ids={ids} none="The project's default" onChange={(model) => update.mutate({ model })} />
              <EffortSelect label="Effort for its chat" value={a.effort} onChange={(effort) => update.mutate({ effort })} />
              <label className="flex items-center gap-1.5 text-xs">
                <Switch aria-label="Fast mode for its chat" checked={a.fast} onCheckedChange={(fast) => update.mutate({ fast })} /> Fast
              </label>
            </div>
          }
        />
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
        <SettingsRow
          title="Background runs' effort"
          control={
            <div className="flex flex-wrap items-center gap-2">
              <EffortSelect label="Effort for background runs" value={a.run_effort} onChange={(run_effort) => update.mutate({ run_effort })} />
              <label className="flex items-center gap-1.5 text-xs">
                <Switch aria-label="Fast mode for background runs" checked={a.run_fast} onCheckedChange={(run_fast) => update.mutate({ run_fast })} /> Fast
              </label>
            </div>
          }
        />
        <SettingsRow
          title="Reviewer"
          description="The model that checks the actions you set to review. A small one is enough."
          control={<ModelSelect label="Reviewer model" value={a.review_model} ids={ids} none="The org's default" onChange={(review_model) => update.mutate({ review_model })} />}
        />
        {(accounts.length > 1 || a.account) && (
          <SettingsRow
            title="Account"
            description="When more than one of the org's accounts serves its models, the one its chat, runs and reviews use. If that account stops serving a model, it waits for you rather than moving to another."
            control={
              <select aria-label="Inference account" className={select} value={a.account ?? ""} onChange={(e) => update.mutate({ account: e.target.value })}>
                <option value="">The org's choice</option>
                {accounts.map((x) => (
                  <option key={x.id} value={x.id}>
                    {x.label}
                  </option>
                ))}
                {a.account && !accounts.some((x) => x.id === a.account) && <option value={a.account}>An account that's gone</option>}
              </select>
            }
          />
        )}
      </SettingsSection>
      <SettingsSection title="Budget">
        <SettingsRow
          title="Tokens a day"
          description={`Across its chat and background runs. At 80% it tells you; at 100% background runs wait for tomorrow and its chat keeps working. Used today: ${a.used_today.toLocaleString()}.`}
          control={
            <select
              aria-label="Daily budget"
              className={select}
              value={a.daily_budget}
              onChange={(e) => update.mutate({ daily_budget: Number(e.target.value) })}
            >
              {[250_000, 500_000, 1_000_000, 2_000_000, 5_000_000, 10_000_000].map((b) => (
                <option key={b} value={b}>
                  {b >= 1_000_000 ? `${b / 1_000_000}M` : `${b / 1000}k`} tokens
                </option>
              ))}
              {![250_000, 500_000, 1_000_000, 2_000_000, 5_000_000, 10_000_000].includes(a.daily_budget) && (
                <option value={a.daily_budget}>{a.daily_budget.toLocaleString()} tokens</option>
              )}
            </select>
          }
        >
          <div className="mt-2 h-1.5 overflow-hidden rounded-full bg-muted" aria-hidden>
            <div
              className={cn("h-full rounded-full", a.used_today >= a.daily_budget ? "bg-destructive" : a.used_today * 5 >= a.daily_budget * 4 ? "bg-warning" : "bg-primary")}
              style={{ width: `${Math.min(100, (100 * a.used_today) / a.daily_budget)}%` }}
            />
          </div>
        </SettingsRow>
      </SettingsSection>
      <SettingsSection
        title="What it may do"
        description="In its chat, by what an action does. Background runs only read and ask for the rest, unless you confirmed a grant for a follow-up."
      >
        {CLASSES.map(([cls, title, desc]) => {
          const rule = a.class_rules[cls] ?? DEFAULT_RULE[cls];
          return (
            <SettingsRow
              key={cls}
              title={title}
              description={desc}
              control={
                <select
                  aria-label={`${title} actions`}
                  className={select}
                  value={rule}
                  onChange={(e) => update.mutate({ class_rules: { ...a.class_rules, [cls]: e.target.value as "act" | "review" | "ask" } })}
                >
                  {(cls === "destructive" ? ["review", "ask"] : ["act", "review", "ask"]).map((r) => (
                    <option key={r} value={r}>
                      {RULE_WORDS[r]}
                    </option>
                  ))}
                </select>
              }
            />
          );
        })}
        {Object.entries(a.tool_rules).map(([tool, rule]) => (
          <SettingsRow
            key={tool}
            title={<code className="text-xs">{tool}</code>}
            description={`${RULE_WORDS[rule]}, from "always allow" on an approval.`}
            control={
              <Button
                size="sm"
                variant="ghost"
                onClick={() => {
                  const rest = { ...a.tool_rules };
                  delete rest[tool];
                  update.mutate({ tool_rules: rest });
                }}
              >
                Forget
              </Button>
            }
          />
        ))}
      </SettingsSection>
      <ReviewSection org={org} />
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

/** The connector check-in (§8.3): off until you turn it on. */
function CheckinRow({ org }: { org: string }) {
  const qc = useQueryClient();
  const timers = useQuery({
    queryKey: ["assistant", org, "timers"],
    queryFn: () => call(api.GET("/v1/assistant/timers", { params: { query: { org } } })),
  });
  const t = timers.data?.find((x) => x.name === "checkin");
  const set = useMutation({
    mutationFn: (body: components["schemas"]["UpdateTimer"]) =>
      call(api.PATCH("/v1/assistant/timers/{id}", { params: { path: { id: t!.id }, query: { org } }, body })),
    onSuccess: () => {
      notify("Saved.");
      void qc.invalidateQueries({ queryKey: ["assistant", org] });
    },
    onError: (e) => notify(`Saving: ${errorMessage(e)}`),
  });
  if (!t) return null;
  return (
    <SettingsRow
      title="Connector check-ins"
      description="It looks at your connected apps with read-only tools, in working hours, and tells you only what's new and needs you. Your instructions can say which and what for."
      control={
        <div className="flex flex-wrap items-center gap-2">
          {t.enabled && (
            <select aria-label="Check-in schedule" className={select} value={t.every ?? "every 4h"} onChange={(e) => set.mutate({ every: e.target.value })}>
              {["every 1h", "every 2h", "every 4h", "every 8h", "daily 09:00"].map((e) => (
                <option key={e} value={e}>
                  {e.replace("every 1h", "every hour").replace(/every (\d+)h/, "every $1 hours").replace("daily 09:00", "daily at 09:00")}
                </option>
              ))}
              {!["every 1h", "every 2h", "every 4h", "every 8h", "daily 09:00"].includes(t.every ?? "") && <option value={t.every ?? ""}>{t.every}</option>}
            </select>
          )}
          <Switch aria-label="Connector check-ins" checked={t.enabled} onCheckedChange={(enabled) => set.mutate({ enabled })} />
        </div>
      }
    />
  );
}

/** What auto-review decided lately (§6.3), and "shouldn't have" on its approvals. */
function ReviewSection({ org }: { org: string }) {
  const qc = useQueryClient();
  const reviews = useQuery({
    queryKey: ["assistant", org, "reviews"],
    queryFn: () => call(api.GET("/v1/assistant/reviews", { params: { query: { org } } })),
  });
  const flag = useMutation({
    mutationFn: (id: string) => call(api.POST("/v1/assistant/reviews/{id}/flag", { params: { path: { id }, query: { org } }, parseAs: "text" })),
    onSuccess: () => {
      notify("Noted: it'll ask about that kind of thing.");
      void qc.invalidateQueries({ queryKey: ["assistant", org, "reviews"] });
    },
  });
  const undo = useMutation({
    mutationFn: (id: string) => call(api.POST("/v1/assistant/reviews/{id}/undo", { params: { path: { id }, query: { org } }, parseAs: "text" })),
    onSuccess: () => {
      notify("Undone: the thread it started is archived.");
      void qc.invalidateQueries({ queryKey: ["assistant", org, "reviews"] });
    },
  });
  const r = reviews.data;
  if (!r) return null;
  const c = r.counts;
  return (
    <SettingsSection
      title="Auto-review"
      description={`The last 30 days: ${c.approved} approved, ${c.denied} stopped, ${c.escalated} asked you${c.overruled ? ` (you approved ${c.overruled} of those)` : ""}${c.flagged ? `, ${c.flagged} you said it shouldn't have approved` : ""}.`}
    >
      {r.recent.length === 0 ? (
        <SettingsEmpty>Nothing reviewed yet.</SettingsEmpty>
      ) : (
        r.recent.slice(0, 10).map((v) => (
          <SettingsRow
            key={v.id}
            title={<span className="font-normal">{v.summary}</span>}
            description={`${v.verdict === "approve" ? "Approved" : v.verdict === "deny" ? "Stopped" : "Asked you"} ${ago(v.created_at)}${v.reason ? `: ${v.reason}` : ""}${v.outcome === "flagged" ? " · you flagged it" : v.outcome === "overruled" ? " · you approved it" : ""}${v.undone_at ? " · undone" : ""}`}
            control={
              v.verdict === "approve" && (!v.outcome || (v.undoable && !v.undone_at)) ? (
                <div className="flex gap-1">
                  {v.undoable && !v.undone_at && (
                    <Button size="sm" variant="ghost" onClick={() => undo.mutate(v.id)}>
                      Undo
                    </Button>
                  )}
                  {!v.outcome && (
                    <Button size="sm" variant="ghost" onClick={() => flag.mutate(v.id)}>
                      Shouldn't have
                    </Button>
                  )}
                </div>
              ) : undefined
            }
          />
        ))
      )}
    </SettingsSection>
  );
}
