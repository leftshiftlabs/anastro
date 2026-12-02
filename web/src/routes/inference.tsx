import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Bot, CircleAlert, CircleCheck, Cpu, ExternalLink, Pencil, Plus, Power, RotateCcw, Trash2 } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { ApiError, api, call, errorMessage } from "@/api/client";
import { inferenceAccountsQuery, inferenceLoginQuery, inferenceUsageQuery, membersQuery, projectInferenceQuery } from "@/api/queries";
import type { InferenceAccount, InferenceLogin, Org, Project, TestResult, UsageEntry } from "@/api/types";
import { Confirm } from "@/components/confirm";
import { ProjectSettingsLinks } from "@/components/project-settings-links";
import { Choice, CodeBox, CopyButton, Meter } from "@/components/page";
import { Field, SettingsEmpty, SettingsLoading, SettingsRow, SettingsSection } from "@/components/settings-layout";
import { ErrorAlert } from "@/components/error-alert";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Dialog, DialogDescription, DialogFooter, DialogHeader, DialogPanel, DialogPopup, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { RefreshIcon } from "@/components/ui/refresh-icon";
import { Spinner } from "@/components/ui/spinner";
import { Switch } from "@/components/ui/switch";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { showToast } from "@/components/ui/toast";
import { ago, short } from "@/lib/format";
import { type AccountKind, accountWindows, fmt, kindName, kinds, probes, resetOutcome, shown, status, today, totalsBy } from "@/lib/inference";
import { useCurrent } from "@/lib/org";
import { cn } from "@/lib/utils";
import { report, SettingsPage } from "./settings";

/** How often a device-code login is polled while it waits. */
export const LOGIN_POLL_MS = 2_000;

const manages = (org: Org) => org.role === "owner" || org.role === "admin";

/** Settings → Inference (§15.3, §17.2): the org's linked model accounts and their usage. */
export function InferenceSettings() {
  const { org } = useCurrent();
  return (
    <SettingsPage title="Inference">
      {org ? (
        <Inference org={org} />
      ) : (
        <SettingsSection title="Accounts">
          <SettingsLoading />
        </SettingsSection>
      )}
    </SettingsPage>
  );
}

function Inference({ org }: { org: Org }) {
  const accounts = useQuery(inferenceAccountsQuery(org.id));
  const [all, setAll] = useState(false);
  const usage = useQuery({ ...inferenceUsageQuery(org.id, all), enabled: accounts.isSuccess });
  const members = useQuery(membersQuery(org.id));
  const [dialog, setDialog] = useState<{ reauth?: InferenceAccount } | undefined>();
  const admin = manages(org);

  if (accounts.error instanceof ApiError && accounts.error.status === 503) return <Disabled message={accounts.error.message} />;

  const list = shown(accounts.data ?? []);
  const names = new Map(members.data?.map((m) => [m.user_id, m.name]));
  return (
    <>
      <SettingsSection
        title="Accounts"
        icon={<Bot className="size-4 text-muted-foreground" />}
        description={`Subscriptions and API keys linked once for ${org.name}. Every thread and machine in it can use them; credentials never leave the control plane.`}
        headerAction={
          admin && (
            <Button size="xs" onClick={() => setDialog({})}>
              <Plus /> Add account
            </Button>
          )
        }
      >
        {accounts.isPending ? (
          <SettingsLoading />
        ) : accounts.isError ? (
          <SettingsEmpty>{errorMessage(accounts.error)}</SettingsEmpty>
        ) : list.length === 0 ? (
          <SettingsEmpty>
            No accounts yet.{" "}
            {admin
              ? "Add a ChatGPT plan or an API key so threads can call models."
              : `An owner or admin of ${org.name} links them.`}
          </SettingsEmpty>
        ) : (
          list.map((a) => (
            <Account
              key={a.id}
              account={a}
              admin={admin}
              linkedBy={a.linked_by ? (names.get(a.linked_by) ?? short(a.linked_by)) : undefined}
              usage={usage.data ?? []}
              onReauth={() => setDialog({ reauth: a })}
            />
          ))
        )}
      </SettingsSection>
      {accounts.isSuccess && (accounts.data.length > 0 || (usage.data ?? []).length > 0) && (
        <Usage accounts={accounts.data} entries={usage.data} error={usage.error} all={all} setAll={admin ? setAll : undefined} />
      )}
      {accounts.isSuccess && (
        <ProjectSettingsLinks description="Each project decides in its settings whether agents inside its machines may use these accounts with a machine token. Off until a project owner turns it on." />
      )}
      {!admin && list.length > 0 && (
        <p className="px-4 text-xs text-muted-foreground">Owners and admins of {org.name} link, re-authenticate and remove accounts.</p>
      )}
      <LinkDialog org={org} open={dialog !== undefined} reauth={dialog?.reauth} onClose={() => setDialog(undefined)} />
    </>
  );
}

/** A project's machine tokens (§17.4): agents inside its machines may call the gateway. */
export function MachineTokens({ project }: { project: Project }) {
  return (
    <SettingsSection
      title="Agents in machines"
      icon={<Cpu className="size-4 text-muted-foreground" />}
      description="Let agents you run inside this project's machines use the org's inference accounts. Each machine gets OPENAI_API_KEY and ANTHROPIC_API_KEY, a token that works only from inside it, with base URLs to the gateway."
    >
      <MachineTokensRow project={project} />
    </SettingsSection>
  );
}

function MachineTokensRow({ project }: { project: Project }) {
  const qc = useQueryClient();
  const settings = useQuery(projectInferenceQuery(project.id));
  const set = useMutation({
    mutationFn: (on: boolean) =>
      call(api.PATCH("/v1/projects/{project}/inference", { params: { path: { project: project.id } }, body: { machine_tokens: on } })),
    onSuccess: (data) => qc.setQueryData(projectInferenceQuery(project.id).queryKey, data),
    onError: report("Changing machine tokens"),
  });
  const d = settings.data;
  const description = settings.isError
    ? errorMessage(settings.error)
    : d && !d.cluster_allows
      ? "This cluster doesn't allow machine tokens (inference.policy.allow_machine_tokens), so its machines get none."
      : d && !d.can_edit
        ? "The project's owners decide."
        : undefined;
  return (
    <SettingsRow
      title="Machine tokens"
      description={description}
      data-testid={`machine-tokens-${project.name}`}
      control={
        <Switch
          aria-label={`Machine tokens for ${project.display_name}`}
          checked={d?.machine_tokens ?? false}
          disabled={!d?.can_edit || set.isPending}
          onCheckedChange={(on) => set.mutate(on)}
        />
      }
    />
  );
}

/** The API's 503, and what turns inference on (§17.1). */
function Disabled({ message }: { message: string }) {
  return (
    <SettingsSection title="Inference isn't enabled" icon={<Power className="size-4 text-muted-foreground" />}>
      <SettingsRow title="This cluster doesn't broker model access yet" description={message} data-testid="inference-disabled">
        <div className="mt-3 space-y-3 text-xs text-muted-foreground">
          <p>Turn it on in the cluster's config, anastro.toml:</p>
          <CodeBox className="whitespace-pre">{"[inference]\nenabled = true"}</CodeBox>
          <p>
            Every control-plane node then needs the <code className="text-foreground">inference/kek</code> and{" "}
            <code className="text-foreground">tokens/signing_key</code> secrets: <code className="text-foreground">anastroctl cluster bundle init</code>{" "}
            generates both. Apply the config, and this page lists the org's accounts.
          </p>
        </div>
      </SettingsRow>
    </SettingsSection>
  );
}

const tones = { success: "success", warning: "warning", error: "error", secondary: "secondary" } as const;

function Account({
  account: a,
  admin,
  linkedBy,
  usage,
  onReauth,
}: {
  account: InferenceAccount;
  admin: boolean;
  linkedBy?: string;
  usage: UsageEntry[];
  onReauth(): void;
}) {
  const qc = useQueryClient();
  const [tested, setTested] = useState<TestResult>();
  const refresh = () => void qc.invalidateQueries({ queryKey: ["inference", a.org, "accounts"] });
  const test = useMutation({
    mutationFn: () => call(api.POST("/v1/inference/accounts/{id}/test", { params: { path: { id: a.id } }, body: {} })),
    onSuccess: (r) => {
      setTested(r);
      refresh();
    },
    onError: report(`Testing ${a.label}`),
  });
  const makeDefault = useMutation({
    mutationFn: () => call(api.POST("/v1/inference/accounts/{id}/default", { params: { path: { id: a.id } } })),
    onSuccess: refresh,
    onError: report("Setting the default"),
  });
  const remove = useMutation({
    mutationFn: () => call(api.DELETE("/v1/inference/accounts/{id}", { params: { path: { id: a.id } } })),
    onSuccess: refresh,
    onError: report(`Removing ${a.label}`),
  });
  const probe = useMutation({
    mutationFn: () => call(api.POST("/v1/inference/accounts/{id}/usage", { params: { path: { id: a.id } } })),
    onSuccess: refresh,
    onError: report(`Refreshing ${a.label}'s usage`),
  });
  const s = status[a.status];
  const reported = accountWindows(a);
  const credits = a.usage?.reset_credits;
  const spent = today(usage, a);
  const thirty = totalsBy(
    usage.filter((e) => e.account === a.id),
    () => "all",
  )[0]?.[1];
  const facts = [
    kindName(a.kind),
    a.plan && `${a.plan} plan`,
    a.email ?? a.account_id,
    a.base_url,
    `linked ${ago(a.linked_at)}${linkedBy ? ` by ${linkedBy}` : ""}`,
    a.last_refresh && `refreshed ${ago(a.last_refresh)}`,
  ].filter(Boolean);
  return (
    <SettingsRow
      data-testid={`account-${a.label}`}
      title={
        <>
          <span className="truncate">{a.label}</span>
          {a.default && <Badge variant="info">Default</Badge>}
          <Badge variant={tones[s.tone]}>{s.label}</Badge>
        </>
      }
      description={facts.join(" · ")}
      status={
        (a.status !== "active" || a.status_detail) && (
          <span className={cn("block space-y-0.5", a.status !== "active" && "text-warning-foreground")}>
            {a.status === "limited" && a.limited_until && (
              <span className="block">
                Limit reached; resets {new Date(a.limited_until).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}.
              </span>
            )}
            {a.status === "needs_reauth" && (
              <span className="block">Its sign-in stopped working: threads using it pause until it's re-authenticated.</span>
            )}
            {a.status_detail && <span className="block text-muted-foreground">The provider said: {a.status_detail}</span>}
          </span>
        )
      }
      control={
        admin && (
          <>
            <Button size="xs" variant={a.status === "needs_reauth" ? "default" : "outline"} onClick={onReauth}>
              Re-authenticate
            </Button>
            <Button size="xs" variant="outline" disabled={test.isPending} onClick={() => test.mutate()}>
              {test.isPending && <Spinner />} Test
            </Button>
            {!a.default && (
              <Button size="xs" variant="ghost" disabled={makeDefault.isPending} onClick={() => makeDefault.mutate()}>
                Set default
              </Button>
            )}
            <EditAccount account={a} />
            <Confirm
              title={`Remove ${a.label}?`}
              description={
                a.kind === "codex-oauth"
                  ? "Its credentials are deleted here, and threads using it need another account. The ChatGPT login isn't revoked at OpenAI: sign out of other sessions there to end it."
                  : "Its key is deleted, and threads using it need another account."
              }
              action="Remove"
              onConfirm={() => remove.mutate()}
              trigger={
                <Button size="icon-xs" variant="ghost-destructive" aria-label={`Remove ${a.label}`}>
                  <Trash2 />
                </Button>
              }
            />
          </>
        )
      }
    >
      {(reported.length > 0 || a.usage || probes(a) || a.daily_token_budget || thirty || tested) && (
        <div className="mt-3 space-y-3">
          {(reported.length > 0 || a.daily_token_budget) && (
            <div className="grid gap-x-6 gap-y-3 sm:grid-cols-2">
              {reported.map((w) => (
                <UsageBar
                  key={w.name}
                  name={w.name}
                  used={w.used}
                  detail={[
                    `${Math.round(w.used * 100)}% used`,
                    w.detail,
                    w.resets && `resets ${w.resets.toLocaleString([], { weekday: "short", hour: "2-digit", minute: "2-digit" })}`,
                  ]
                    .filter(Boolean)
                    .join(" · ")}
                />
              ))}
              {!!a.daily_token_budget && (
                <UsageBar
                  name="Today's budget"
                  used={spent / a.daily_token_budget}
                  detail={`${fmt(spent)} of ${fmt(a.daily_token_budget)} tokens`}
                />
              )}
            </div>
          )}
          {(a.usage?.checked_at || a.usage?.probe === "failed" || probes(a)) && (
            <p className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-muted-foreground">
              {a.usage?.checked_at && <span>Usage checked {ago(a.usage.checked_at)}</span>}
              {a.usage?.probe === "failed" && <span>Couldn't check it: {(a.usage.detail ?? "the provider didn't answer").replace(/\.$/, "")}.</span>}
              {probes(a) && (
                <Button size="xs" variant="ghost" disabled={probe.isPending} onClick={() => probe.mutate()}>
                  <RefreshIcon refreshing={probe.isPending} /> Refresh usage
                </Button>
              )}
            </p>
          )}
          {a.usage?.probe === "unsupported" && a.usage.detail && (
            <p className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-muted-foreground">
              <span>{sentence(a.usage.detail)}</span>
              {admin && a.kind === "claude-code" && (
                <Button size="xs" variant="ghost" onClick={onReauth}>
                  Sign in with Claude
                </Button>
              )}
            </p>
          )}
          {credits && credits.available > 0 && <Resets account={a} admin={admin} />}
          {thirty && (
            <p className="text-xs text-muted-foreground">
              Last 30 days: {fmt(thirty.requests)} requests · {fmt(thirty.input)} in · {fmt(thirty.output)} out
            </p>
          )}
          {tested && (
            <p
              role="status"
              className={cn("flex items-center gap-1.5 text-xs", tested.ok ? "text-success-foreground" : "text-error-foreground")}
            >
              {tested.ok ? <CircleCheck className="size-3.5" /> : <CircleAlert className="size-3.5" />}
              {tested.ok
                ? `Test passed: ${tested.model} answered in ${tested.latency_ms} ms.`
                : `Test failed with ${tested.model}${tested.detail ? `: ${tested.detail}` : "."}`}
            </p>
          )}
        </div>
      )}
    </SettingsRow>
  );
}

const sentence = (s: string) => `${s.charAt(0).toUpperCase()}${s.slice(1)}${/[.!?]$/.test(s) ? "" : "."}`;

const day = (t: string) => new Date(t).toLocaleDateString([], { month: "short", day: "numeric" });

/** The account's reset credits; owners and admins redeem one, choosing which kind when there are several (§17.3). */
function Resets({ account: a, admin }: { account: InferenceAccount; admin: boolean }) {
  const qc = useQueryClient();
  const [open, setOpen] = useState(false);
  const credits = a.usage!.reset_credits!;
  const options = credits.options ?? [];
  const redeem = useMutation({
    mutationFn: (credit?: string) =>
      call(api.POST("/v1/inference/accounts/{id}/reset", { params: { path: { id: a.id } }, body: credit ? { credit } : {} })),
    onSuccess: (r) => {
      setOpen(false);
      showToast(resetOutcome[r.outcome], a.label);
      void qc.invalidateQueries({ queryKey: ["inference", a.org, "accounts"] });
      void qc.invalidateQueries({ queryKey: ["inference", "account", a.id] });
      void qc.invalidateQueries({ queryKey: ["threads"] });
    },
    onError: report(`Using a reset on ${a.label}`),
  });
  const count = `${credits.available} ${credits.available === 1 ? "reset" : "resets"} available`;
  return (
    <div className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-muted-foreground" data-testid={`resets-${a.label}`}>
      <span>
        {count}
        {credits.next_expires_at && ` · next expires ${day(credits.next_expires_at)}`}
      </span>
      {admin && (
        <>
          <Button size="xs" variant="outline" disabled={redeem.isPending} onClick={() => setOpen(true)}>
            {redeem.isPending ? <Spinner /> : <RotateCcw />} Use a reset
          </Button>
          <Dialog open={open} onOpenChange={setOpen}>
            <DialogPopup className="max-w-md">
              <DialogHeader>
                <DialogTitle>Use a reset on {a.label}?</DialogTitle>
                <DialogDescription>
                  The provider refills its limits now, and threads its limit paused resume. {options.length > 1 ? "Choose which kind:" : `${count}.`}
                </DialogDescription>
              </DialogHeader>
              {options.length > 1 && (
                <DialogPanel className="space-y-2">
                  {options.map((o) => (
                    <button
                      key={o.id}
                      type="button"
                      disabled={o.available < 1 || redeem.isPending}
                      onClick={() => redeem.mutate(o.id)}
                      className="flex w-full flex-col items-start gap-0.5 rounded-xl border bg-card/40 px-4 py-3 text-left outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring disabled:pointer-events-none disabled:opacity-60"
                    >
                      <span className="text-sm font-medium">{o.label}</span>
                      <span className="text-xs text-muted-foreground">{o.description}</span>
                      <span className="text-xs text-muted-foreground">
                        {o.available} left{o.expires_at && ` · expires ${day(o.expires_at)}`}
                      </span>
                    </button>
                  ))}
                </DialogPanel>
              )}
              <DialogFooter variant="bare">
                <Button variant="ghost" onClick={() => setOpen(false)}>
                  Cancel
                </Button>
                {options.length <= 1 && (
                  <Button disabled={redeem.isPending} onClick={() => redeem.mutate(options[0]?.id)}>
                    {redeem.isPending && <Spinner />} Use a reset
                  </Button>
                )}
              </DialogFooter>
            </DialogPopup>
          </Dialog>
        </>
      )}
    </div>
  );
}

function UsageBar({ name, used, detail }: { name: string; used: number; detail: string }) {
  return (
    <div className="min-w-0 space-y-1.5">
      <div className="flex items-baseline justify-between gap-2 text-xs">
        <span className="shrink-0 font-medium whitespace-nowrap">{name}</span>
        <span className="truncate text-muted-foreground">{detail}</span>
      </div>
      <Meter used={used} label={name} />
    </div>
  );
}

/** Rename an account, or set its daily token budget. */
function EditAccount({ account: a }: { account: InferenceAccount }) {
  const qc = useQueryClient();
  const [open, setOpen] = useState(false);
  const [label, setLabel] = useState(a.label);
  const [budget, setBudget] = useState(a.daily_token_budget ? String(a.daily_token_budget) : "");
  const save = useMutation({
    mutationFn: () =>
      call(
        api.PATCH("/v1/inference/accounts/{id}", {
          params: { path: { id: a.id } },
          body: { label: label.trim(), daily_token_budget: budget.trim() ? Number(budget) : 0 },
        }),
      ),
    onSuccess: () => {
      setOpen(false);
      void qc.invalidateQueries({ queryKey: ["inference", a.org, "accounts"] });
    },
  });
  return (
    <>
      <Button
        size="icon-xs"
        variant="ghost"
        aria-label={`Edit ${a.label}`}
        onClick={() => {
          setLabel(a.label);
          setBudget(a.daily_token_budget ? String(a.daily_token_budget) : "");
          save.reset();
          setOpen(true);
        }}
      >
        <Pencil />
      </Button>
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogPopup className="max-w-md">
          <form
            className="flex min-h-0 flex-col"
            onSubmit={(e) => {
              e.preventDefault();
              save.mutate();
            }}
          >
            <DialogHeader>
              <DialogTitle>Edit {a.label}</DialogTitle>
            </DialogHeader>
            <DialogPanel>
              <Field label="Label" hint="Shown in the model picker.">
                <Input aria-label="Label" value={label} onChange={(e) => setLabel(e.target.value)} />
              </Field>
              <Field label="Daily token budget" hint="Tokens per UTC day across the org; requests are refused once it's spent. Empty: no budget.">
                <Input
                  aria-label="Daily token budget"
                  type="number"
                  min={0}
                  placeholder="No budget"
                  value={budget}
                  onChange={(e) => setBudget(e.target.value)}
                />
              </Field>
              <ErrorAlert error={save.error} />
            </DialogPanel>
            <DialogFooter variant="bare">
              <Button variant="ghost" onClick={() => setOpen(false)}>
                Cancel
              </Button>
              <Button type="submit" disabled={!label.trim() || save.isPending}>
                Save
              </Button>
            </DialogFooter>
          </form>
        </DialogPopup>
      </Dialog>
    </>
  );
}

type ClaudeMethod = "sign-in" | "token";

type Step = { at: "choose" } | { at: "form"; kind: AccountKind } | { at: "code"; login: InferenceLogin } | { at: "done"; label: string };

/**
 * Add an account, or re-authenticate one (§17.2): an API key links at once;
 * ChatGPT shows a link and a one-time code, and links once it's entered;
 * Claude and Antigravity show a link whose page gives a code to paste back.
 */
function LinkDialog({ org, open, reauth, onClose }: { org: Org; open: boolean; reauth?: InferenceAccount; onClose(): void }) {
  const qc = useQueryClient();
  const first: Step = reauth ? { at: "form", kind: reauth.kind as AccountKind } : { at: "choose" };
  const [step, setStep] = useState<Step>(first);
  const [label, setLabel] = useState("");
  const [key, setKey] = useState("");
  const [baseUrl, setBaseUrl] = useState("");
  const [method, setMethod] = useState<ClaudeMethod>("sign-in");
  const [opened, setOpened] = useState(false);
  if (open !== opened) {
    // Each time it opens, it starts over.
    setOpened(open);
    if (open) {
      setStep(first);
      setLabel("");
      setKey("");
      setBaseUrl("");
      setMethod("sign-in");
    }
  }
  const linked = (name: string) => {
    void qc.invalidateQueries({ queryKey: ["inference", org.id] });
    setStep({ at: "done", label: name });
  };
  const submit = useMutation({
    mutationFn: async (kind: AccountKind) => {
      const claudeSignIn = kind === "claude-code" && method === "sign-in";
      const signIn = kind === "codex-oauth" || kind === "antigravity" || claudeSignIn;
      const apiKey = signIn || kind === "claude-code" ? undefined : key.trim();
      const claudeToken = kind === "claude-code" && !claudeSignIn ? key.trim() : undefined;
      if (reauth)
        return call(
          api.POST("/v1/inference/accounts/{id}/reauth", { params: { path: { id: reauth.id } }, body: { api_key: apiKey, claude_token: claudeToken } }),
        );
      return call(
        api.POST("/v1/inference/accounts", {
          body: {
            kind,
            org: org.id,
            label: label.trim() || undefined,
            api_key: apiKey,
            claude_token: claudeToken,
            base_url: !signIn && kind !== "claude-code" && baseUrl.trim() ? baseUrl.trim() : undefined,
          },
        }),
      );
    },
    onSuccess: (outcome) => {
      if (outcome.state === "pending") setStep({ at: "code", login: outcome.login });
      else linked(outcome.account.label);
    },
  });
  const kind = step.at === "form" ? step.kind : undefined;
  const pasteBack = kind === "antigravity" || (kind === "claude-code" && method === "sign-in");
  const title = reauth
    ? `Re-authenticate ${reauth.label}`
    : step.at === "choose"
      ? "Add an inference account"
      : step.at === "done"
        ? "Account linked"
        : `Add ${kindName(kind ?? (step.at === "code" ? step.login.kind : ""))}`;

  return (
    <Dialog open={open} onOpenChange={(o) => !o && onClose()}>
      <DialogPopup className="max-w-lg">
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          {step.at === "choose" && <DialogDescription>For {org.name}. Everyone in it can use the account.</DialogDescription>}
        </DialogHeader>
        {step.at === "choose" && (
          <DialogPanel className="space-y-2">
            {kinds.map((k) => (
              <button
                key={k.kind}
                type="button"
                onClick={() => {
                  submit.reset();
                  setStep({ at: "form", kind: k.kind });
                }}
                className="flex w-full flex-col items-start gap-0.5 rounded-xl border bg-card/40 px-4 py-3 text-left outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring"
              >
                <span className="text-sm font-medium">{k.name}</span>
                <span className="text-xs text-muted-foreground">{k.description}</span>
              </button>
            ))}
          </DialogPanel>
        )}
        {kind && (
          <form
            className="flex min-h-0 flex-col"
            onSubmit={(e) => {
              e.preventDefault();
              submit.mutate(kind);
            }}
          >
            <DialogPanel>
              {kind === "antigravity" ? (
                <>
                  <p className="text-sm text-muted-foreground">
                    {reauth
                      ? "You'll get a new Google sign-in link. The account keeps its ID, and threads using it carry on."
                      : "You'll get a Google sign-in link. Antigravity's page then shows a code to paste back here. Requests run through Antigravity's own agent and use your plan's limits."}
                  </p>
                  {!reauth && (
                    <Alert variant="warning" controlAlignment="first-line">
                      <CircleAlert />
                      <AlertTitle>Use your own plan, for your own threads</AlertTitle>
                      <AlertDescription>
                        Google's terms restrict third-party access to Antigravity and it has suspended accounts over it. Anastro only
                        runs Google's own agent, but that is no guarantee. Everyone in this org will use this Google account.
                      </AlertDescription>
                    </Alert>
                  )}
                  {!reauth && (
                    <Field label="Label" hint="Shown in the model picker.">
                      <Input aria-label="Label" placeholder="My Antigravity" value={label} onChange={(e) => setLabel(e.target.value)} />
                    </Field>
                  )}
                </>
              ) : kind === "codex-oauth" ? (
                <>
                  <p className="text-sm text-muted-foreground">
                    {reauth
                      ? "You'll get a new link and one-time code. The account keeps its ID, and threads using it carry on."
                      : "You'll get a link and a one-time code to enter on any device signed in to ChatGPT. This is how the Codex CLI signs in."}
                  </p>
                  {!reauth && (
                    <Field label="Label" hint="Shown in the model picker.">
                      <Input aria-label="Label" placeholder="Frank's Pro" value={label} onChange={(e) => setLabel(e.target.value)} />
                    </Field>
                  )}
                </>
              ) : (
                <>
                  {!reauth && (
                    <Field label="Label" hint="Shown in the model picker.">
                      <Input
                        aria-label="Label"
                        placeholder={kind === "claude-code" ? "My Claude" : kind === "openai-api-key" ? "OpenAI" : "Anthropic"}
                        value={label}
                        onChange={(e) => setLabel(e.target.value)}
                      />
                    </Field>
                  )}
                  {kind === "claude-code" && (
                    <Field label="How to sign in">
                      <Choice<ClaudeMethod>
                        label="How to sign in"
                        value={method}
                        onChange={setMethod}
                        options={[
                          ["sign-in", "Sign in with Claude"],
                          ["token", "Setup token"],
                        ]}
                      />
                    </Field>
                  )}
                  {kind === "claude-code" && method === "sign-in" ? (
                    <p className="text-sm text-muted-foreground">
                      {reauth
                        ? "You'll get a new Claude sign-in link. The account keeps its ID, and threads using it carry on."
                        : "You'll get a Claude sign-in link. Claude's page then shows a code to paste back here."}{" "}
                      Recommended: it shows the plan's usage and lets owners and admins redeem resets. Requests use your subscription limits.
                    </p>
                  ) : (
                    <>
                      {kind === "claude-code" && (
                        <p className="text-sm text-muted-foreground">
                          Run <code>claude setup-token</code> on your computer, sign in with your Claude plan, and paste the token here.
                          Requests use your subscription limits, but the plan's usage and resets can't be read with it. Replace the token
                          here when it expires.
                        </p>
                      )}
                      <Field
                        label={kind === "claude-code" ? "Subscription token" : reauth ? "New API key" : "API key"}
                        hint="Stored encrypted on the control plane; never shown again."
                      >
                        <Input
                          aria-label={kind === "claude-code" ? "Subscription token" : "API key"}
                          type="password"
                          autoComplete="off"
                          font="mono"
                          placeholder={kind === "claude-code" ? "sk-ant-oat01-…" : kind === "openai-api-key" ? "sk-…" : "sk-ant-…"}
                          value={key}
                          onChange={(e) => setKey(e.target.value)}
                        />
                      </Field>
                    </>
                  )}
                  {!reauth && kind !== "claude-code" && (
                    <Field
                      label="Base URL (optional)"
                      hint={`For another ${kind === "openai-api-key" ? "OpenAI" : "Anthropic"}-compatible API. It must be https://; requests go there from inside the cluster.`}
                    >
                      <Input
                        aria-label="Base URL"
                        type="url"
                        font="mono"
                        placeholder={kind === "openai-api-key" ? "https://api.openai.com/v1" : "https://api.anthropic.com"}
                        value={baseUrl}
                        onChange={(e) => setBaseUrl(e.target.value)}
                      />
                    </Field>
                  )}
                </>
              )}
              <ErrorAlert error={submit.error} />
            </DialogPanel>
            <DialogFooter variant="bare">
              {!reauth && (
                <Button variant="ghost" className="sm:me-auto" onClick={() => setStep({ at: "choose" })}>
                  Back
                </Button>
              )}
              <Button variant="ghost" onClick={onClose}>
                Cancel
              </Button>
              <Button type="submit" disabled={submit.isPending || (kind !== "codex-oauth" && !pasteBack && !key.trim())}>
                {submit.isPending && <Spinner />}
                {pasteBack ? "Get a link" : kind === "codex-oauth" ? "Get a code" : reauth ? kind === "claude-code" ? "Replace token" : "Replace key" : "Link account"}
              </Button>
            </DialogFooter>
          </form>
        )}
        {step.at === "code" && (step.login.kind === "antigravity" || step.login.kind === "claude-code") && (
          <PasteBackSignIn
            login={step.login}
            onLinked={() => linked(step.login.label)}
            again={() => submit.mutate(step.login.kind as AccountKind)}
            busy={submit.isPending}
            onClose={onClose}
          />
        )}
        {step.at === "code" && step.login.kind === "codex-oauth" && (
          <DeviceCode
            login={step.login}
            onLinked={() => linked(step.login.label)}
            again={() => submit.mutate("codex-oauth")}
            busy={submit.isPending}
            onClose={onClose}
          />
        )}
        {step.at === "done" && (
          <>
            <DialogPanel>
              <p className="flex items-center gap-2 text-sm" role="status">
                <CircleCheck className="size-4 text-success" /> {step.label} is {reauth ? "re-authenticated" : "linked"}.
              </p>
            </DialogPanel>
            <DialogFooter variant="bare">
              <Button onClick={onClose}>Done</Button>
            </DialogFooter>
          </>
        )}
      </DialogPopup>
    </Dialog>
  );
}

/** The link and one-time code, polled until it's entered, expires or fails. */
function DeviceCode({
  login: started,
  onLinked,
  again,
  busy,
  onClose,
}: {
  login: InferenceLogin;
  onLinked(): void;
  again(): void;
  busy: boolean;
  onClose(): void;
}) {
  const login = useQuery({
    ...inferenceLoginQuery(started.id),
    initialData: started,
    staleTime: LOGIN_POLL_MS,
    refetchInterval: (q) => (q.state.data?.status === "pending" ? LOGIN_POLL_MS : false),
    refetchIntervalInBackground: true,
  });
  const l = login.data;
  const done = useRef(onLinked);
  done.current = onLinked;
  useEffect(() => {
    if (l.status === "linked") done.current();
  }, [l.status]);
  return (
    <>
      <DialogPanel>
        {l.status === "pending" && (
          <>
            <ol className="space-y-4 text-sm">
              <li className="space-y-2">
                <p>1. Open this link on any device signed in to ChatGPT:</p>
                <div className="flex items-center gap-2">
                  <Button
                    size="sm"
                    variant="outline"
                    render={<a href={l.verification_uri} target="_blank" rel="noreferrer" />}
                    className="min-w-0 flex-1 justify-start"
                  >
                    <ExternalLink /> <span className="truncate">{l.verification_uri}</span>
                  </Button>
                  <CopyButton text={l.verification_uri} label="Copy link" />
                </div>
              </li>
              <li className="space-y-2">
                <p>2. Enter this code:</p>
                <div className="flex items-center gap-2">
                  <div
                    data-testid="device-code"
                    className="flex-1 rounded-xl border bg-background py-3 text-center font-mono text-2xl tracking-[0.25em] dark:bg-input/32"
                  >
                    {l.user_code}
                  </div>
                  <CopyButton text={l.user_code} />
                </div>
              </li>
            </ol>
            <p className="flex items-center gap-2 text-xs text-muted-foreground" role="status">
              <Spinner size="sm" /> Waiting for the code… It expires at{" "}
              {new Date(l.expires_at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })} and works once.
            </p>
            <p className="text-xs text-muted-foreground">
              Device-code sign-in has to be on in ChatGPT → Settings → Security; in a managed workspace an admin may need to allow it.
            </p>
          </>
        )}
        {l.status === "linked" && (
          <p className="flex items-center gap-2 text-sm" role="status">
            <CircleCheck className="size-4 text-success" /> Linked.
          </p>
        )}
        {l.status === "expired" && (
          <Alert variant="warning" controlAlignment="first-line">
            <CircleAlert />
            <AlertTitle>The code expired before it was entered</AlertTitle>
            <AlertDescription>
              <p>
                If you entered it and nothing happened, device-code sign-in is probably off: turn it on in ChatGPT → Settings → Security
                (in a managed workspace, an admin may need to allow it), then get a new code.
              </p>
              {l.detail && <p>{l.detail}</p>}
            </AlertDescription>
          </Alert>
        )}
        {l.status === "failed" && (
          <Alert variant="error" controlAlignment="first-line">
            <CircleAlert />
            <AlertTitle>Signing in failed</AlertTitle>
            <AlertDescription>{l.detail ?? "OpenAI refused the login."}</AlertDescription>
          </Alert>
        )}
      </DialogPanel>
      <DialogFooter variant="bare">
        <Button variant="ghost" onClick={onClose}>
          {l.status === "pending" ? "Finish later" : "Close"}
        </Button>
        {(l.status === "expired" || l.status === "failed") && (
          <Button onClick={again} disabled={busy}>
            {busy && <Spinner />} Get a new code
          </Button>
        )}
      </DialogFooter>
    </>
  );
}

const pasteBackCopy = {
  antigravity: { name: "Antigravity", account: "Google account" },
  "claude-code": { name: "Claude", account: "Claude account" },
} as const;

/**
 * A sign-in whose page shows a code to paste back: Claude's, or Antigravity's Google link (the code is handed to the
 * waiting `agy --login`); polled until it links, expires or fails.
 */
function PasteBackSignIn({
  login: started,
  onLinked,
  again,
  busy,
  onClose,
}: {
  login: InferenceLogin;
  onLinked(): void;
  again(): void;
  busy: boolean;
  onClose(): void;
}) {
  const [code, setCode] = useState("");
  const [sent, setSent] = useState(false);
  const login = useQuery({
    ...inferenceLoginQuery(started.id),
    initialData: started,
    staleTime: LOGIN_POLL_MS,
    refetchInterval: (q) => (sent && q.state.data?.status === "pending" ? LOGIN_POLL_MS : false),
    refetchIntervalInBackground: true,
  });
  const enter = useMutation({
    mutationFn: () => call(api.POST("/v1/inference/logins/{id}/code", { params: { path: { id: started.id } }, body: { code: code.trim() } })),
    onSuccess: () => setSent(true),
  });
  const l = login.data;
  const copy = pasteBackCopy[started.kind as keyof typeof pasteBackCopy] ?? pasteBackCopy.antigravity;
  const done = useRef(onLinked);
  done.current = onLinked;
  useEffect(() => {
    if (l.status === "linked") done.current();
  }, [l.status]);
  return (
    <form
      className="flex min-h-0 flex-col"
      onSubmit={(e) => {
        e.preventDefault();
        if (code.trim()) enter.mutate();
      }}
    >
      <DialogPanel>
        {l.status === "pending" && (
          <>
            <ol className="space-y-4 text-sm">
              <li className="space-y-2">
                <p>1. Open this link on any device and sign in with the {copy.account} to use:</p>
                <div className="flex items-center gap-2">
                  <Button
                    size="sm"
                    variant="outline"
                    render={<a href={l.verification_uri} target="_blank" rel="noreferrer" />}
                    className="min-w-0 flex-1 justify-start"
                  >
                    <ExternalLink /> <span className="truncate">{l.verification_uri}</span>
                  </Button>
                  <CopyButton text={l.verification_uri} label="Copy link" />
                </div>
              </li>
              <li className="space-y-2">
                <p>2. {copy.name}'s page then shows a code. Paste it, or the page's whole address:</p>
                <Input
                  aria-label={`Code from ${copy.name}`}
                  type="password"
                  autoComplete="off"
                  font="mono"
                  placeholder="Code"
                  value={code}
                  disabled={sent}
                  onChange={(e) => setCode(e.target.value)}
                />
              </li>
            </ol>
            {sent ? (
              <p className="flex items-center gap-2 text-xs text-muted-foreground" role="status">
                <Spinner size="sm" /> Signing in to {copy.name}…
              </p>
            ) : (
              <p className="text-xs text-muted-foreground">
                The link expires at {new Date(l.expires_at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}. Paste the code only
                here; it works once, and only for this sign-in.
              </p>
            )}
            <ErrorAlert error={enter.error} />
          </>
        )}
        {l.status === "linked" && (
          <p className="flex items-center gap-2 text-sm" role="status">
            <CircleCheck className="size-4 text-success" /> Linked.
          </p>
        )}
        {(l.status === "expired" || l.status === "failed") && (
          <Alert variant={l.status === "expired" ? "warning" : "error"} controlAlignment="first-line">
            <CircleAlert />
            <AlertTitle>{l.status === "expired" ? "The sign-in expired before its code was entered" : "Signing in failed"}</AlertTitle>
            <AlertDescription>{l.detail ?? `${copy.name} refused the sign-in.`}</AlertDescription>
          </Alert>
        )}
      </DialogPanel>
      <DialogFooter variant="bare">
        <Button variant="ghost" onClick={onClose}>
          {l.status === "pending" ? "Finish later" : "Close"}
        </Button>
        {l.status === "pending" && !sent && (
          <Button type="submit" disabled={!code.trim() || enter.isPending}>
            {enter.isPending && <Spinner />} Sign in
          </Button>
        )}
        {(l.status === "expired" || l.status === "failed") && (
          <Button onClick={again} disabled={busy}>
            {busy && <Spinner />} Get a new link
          </Button>
        )}
      </DialogFooter>
    </form>
  );
}

/** Tokens over the last 30 days, per account and model. */
function Usage({
  accounts,
  entries,
  error,
  all,
  setAll,
}: {
  accounts: InferenceAccount[];
  entries?: UsageEntry[];
  error: unknown;
  all: boolean;
  setAll?: (all: boolean) => void;
}) {
  const label = (id: string) => accounts.find((a) => a.id === id)?.label ?? short(id);
  const rows = totalsBy(entries ?? [], (e) => `${e.account} ${e.model}`);
  return (
    <SettingsSection
      title="Usage"
      description="Requests and tokens over the last 30 days, as the gateway recorded them."
      headerAction={
        setAll && (
          <Choice
            label="Whose usage"
            size="xs"
            value={all ? "all" : "me"}
            onChange={(v) => setAll(v === "all")}
            options={[
              ["me", "Just me"],
              ["all", "Everyone"],
            ]}
          />
        )
      }
    >
      {error ? (
        <SettingsEmpty>{errorMessage(error)}</SettingsEmpty>
      ) : !entries ? (
        <SettingsLoading rows={1} />
      ) : rows.length === 0 ? (
        <SettingsEmpty>No requests yet.</SettingsEmpty>
      ) : (
        <Table>
          <TableHeader>
            <TableRow className="hover:bg-transparent">
              <TableHead className="ps-4">Account</TableHead>
              <TableHead>Model</TableHead>
              <TableHead className="text-right">Requests</TableHead>
              <TableHead className="text-right">Input</TableHead>
              <TableHead className="text-right">Cached</TableHead>
              <TableHead className="pe-4 text-right">Output</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {rows.map(([k, t]) => {
              const [account, model] = [k.slice(0, k.indexOf(" ")), k.slice(k.indexOf(" ") + 1)];
              return (
                <TableRow key={k} data-testid={`usage-${model}`}>
                  <TableCell className="ps-4">{label(account)}</TableCell>
                  <TableCell className="font-mono">{model}</TableCell>
                  <TableCell className="text-right tabular-nums">{fmt(t.requests)}</TableCell>
                  <TableCell className="text-right tabular-nums">{fmt(t.input)}</TableCell>
                  <TableCell className="text-right tabular-nums">{fmt(t.cached)}</TableCell>
                  <TableCell className="pe-4 text-right tabular-nums">{fmt(t.output)}</TableCell>
                </TableRow>
              );
            })}
          </TableBody>
        </Table>
      )}
    </SettingsSection>
  );
}
