// Settings → GitHub (§19.1): the cluster's GitHub App, the org's
// installations of it, which repositories each project's machines may clone
// and push, and your own linked account. GitHub sends the browser back here
// from the app's manifest flow, an install and an account link.
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate, useSearch } from "@tanstack/react-router";
import { CircleAlert, CircleCheck, ExternalLink, FolderGit2, GitBranch, GitCommitHorizontal, Plus, Power, Trash2, UserRound } from "lucide-react";
import { useEffect, useState } from "react";
import { ApiError, api, call, errorMessage } from "@/api/client";
import {
  allInstallationsQuery,
  githubAppQuery,
  githubUserQuery,
  orgInstallationsQuery,
  gitSettingsQuery,
  projectReposQuery,
  whoamiQuery,
} from "@/api/queries";
import type { GitSettings as Git, GithubApp, GithubInstallation, Org, Project } from "@/api/types";
import { Confirm } from "@/components/confirm";
import { Choice, CodeBox } from "@/components/page";
import { Field, SettingsEmpty, SettingsLoading, SettingsRow, SettingsSection } from "@/components/settings-layout";
import { ErrorOrStepUp } from "@/components/step-up";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Dialog, DialogDescription, DialogFooter, DialogHeader, DialogPanel, DialogPopup, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Spinner } from "@/components/ui/spinner";
import { Switch } from "@/components/ui/switch";
import { Textarea } from "@/components/ui/textarea";
import { ago } from "@/lib/format";
import { useCurrent } from "@/lib/org";
import { report, SettingsPage } from "./settings";

/** What GitHub brings back: a code (the manifest flow, an account link) or an installation. */
export type GithubSearch = { code?: string; state?: string; installation_id?: string; setup_action?: string };

const PAGE = "/settings/github";
const PENDING = "anastro.github.pending";

/** The flow this browser left for GitHub, to tell a returning `code` apart and to know an install's org. */
type Pending = { kind: "app" | "user" | "install"; state: string; org?: string };

function leaveFor(url: string, pending: Pending) {
  sessionStorage.setItem(PENDING, JSON.stringify(pending));
  window.location.assign(url);
}

function takePending(): Pending | undefined {
  const raw = sessionStorage.getItem(PENDING);
  sessionStorage.removeItem(PENDING);
  try {
    return raw ? (JSON.parse(raw) as Pending) : undefined;
  } catch {
    return undefined;
  }
}

const manages = (org: Org) => org.role === "owner" || org.role === "admin";

/** Each return is one-time: StrictMode's second effect mustn't spend its state again. */
const handled = new Set<string>();

type Outcome = { ok: boolean; message: string };

export function GithubSettings() {
  const search = useSearch({ strict: false }) as GithubSearch;
  const { org } = useCurrent();
  const me = useQuery(whoamiQuery).data;
  const clusterAdmin = me?.kind === "user" && me.cluster_role === "cluster:admin";
  const app = useQuery(githubAppQuery);
  const outcome = useReturn(search, org);
  const off = app.error instanceof ApiError && app.error.status === 503;
  return (
    <SettingsPage title="GitHub">
      {outcome && (
        <Alert variant={outcome.ok ? "success" : "error"} role={outcome.ok ? "status" : "alert"} data-testid="github-outcome">
          {outcome.ok ? <CircleCheck /> : <CircleAlert />}
          <AlertDescription>{outcome.message}</AlertDescription>
        </Alert>
      )}
      {off ? (
        <Disabled message={errorMessage(app.error)} />
      ) : (
        <>
          <AppSection clusterAdmin={clusterAdmin} />
          {app.data && org && (
            <>
              <Installations org={org} app={app.data} clusterAdmin={clusterAdmin} />
              <Repositories org={org} />
              <Account app={app.data} />
            </>
          )}
        </>
      )}
      {org && <GitIdentity org={org} bot={app.data?.bot} />}
    </SettingsPage>
  );
}

/** Finish whatever GitHub sent the browser back from, once, then clear the URL. */
function useReturn(search: GithubSearch, org: Org | undefined): Outcome | undefined {
  const qc = useQueryClient();
  const navigate = useNavigate();
  const [outcome, setOutcome] = useState<Outcome>();
  const { code, state, installation_id } = search;
  const waiting = !!installation_id && !!state && !org;
  useEffect(() => {
    const key = code ?? (installation_id && `${installation_id}:${state ?? ""}`);
    if (!key || waiting || handled.has(key)) return;
    handled.add(key);
    const pending = takePending();
    const finish = async (): Promise<string> => {
      if (code && state) {
        if (pending?.kind === "user" && pending.state === state) {
          const link = await call(api.POST("/v1/integrations/github/user", { body: { code, state } }));
          return `Linked GitHub account ${link.login}.`;
        }
        const made = await call(api.POST("/v1/integrations/github/app/conversions", { body: { code, state } }));
        return `Registered the GitHub App ${made.name}. Install it on the accounts whose repositories your projects use.`;
      }
      if (!state) return "GitHub updated the installation.";
      const into = pending?.kind === "install" && pending.state === state && pending.org ? pending.org : org!.id;
      const inst = await call(
        api.POST("/v1/orgs/{org}/github/installations", {
          params: { path: { org: into } },
          body: { installation_id: Number(installation_id), state },
        }),
      );
      return `Installed on ${inst.account} and linked to the org.`;
    };
    finish()
      .then((message) => setOutcome({ ok: true, message }))
      .catch((e: unknown) => setOutcome({ ok: false, message: `GitHub didn't finish: ${errorMessage(e)}` }))
      .finally(() => {
        void qc.invalidateQueries({ queryKey: ["github"] });
        void navigate({ to: PAGE, search: {}, replace: true });
      });
  }, [code, state, installation_id, waiting, org, qc, navigate]);
  return outcome;
}

function Disabled({ message }: { message: string }) {
  return (
    <SettingsSection title="GitHub isn't available" icon={<Power className="size-4 text-muted-foreground" />}>
      <SettingsRow title="This cluster has GitHub turned off" description={message} data-testid="github-disabled">
        <div className="mt-3 space-y-2 text-xs text-muted-foreground">
          <p>
            Turn it on in <code className="text-foreground">anastro.toml</code>, with the{" "}
            <code className="text-foreground">integrations/kek</code> secret that{" "}
            <code className="text-foreground">anastroctl secret init</code> generates:
          </p>
          <CodeBox>{"[integrations.github]\nenabled = true"}</CodeBox>
        </div>
      </SettingsRow>
    </SettingsSection>
  );
}

function AppSection({ clusterAdmin }: { clusterAdmin: boolean }) {
  const app = useQuery(githubAppQuery);
  const [creating, setCreating] = useState(false);
  const [importing, setImporting] = useState(false);
  const none = app.error instanceof ApiError && app.error.status === 409;
  return (
    <>
      <SettingsSection
        title="GitHub App"
        icon={<GitBranch className="size-4 text-muted-foreground" />}
        description="One app for the whole cluster. Machines get hour-long tokens from it for their project's repositories, never a long-lived credential."
        headerAction={
          clusterAdmin &&
          none && (
            <>
              <Button size="xs" variant="ghost" onClick={() => setImporting(true)}>
                Use an existing app
              </Button>
              <Button size="xs" onClick={() => setCreating(true)}>
                <Plus /> Create GitHub App
              </Button>
            </>
          )
        }
      >
        {app.isPending ? (
          <SettingsLoading rows={1} />
        ) : app.data ? (
          <AppRow app={app.data} />
        ) : none ? (
          <SettingsEmpty>
            {clusterAdmin
              ? "No GitHub App yet. Create one: GitHub asks you to confirm it, with the permissions machines need."
              : "No GitHub App yet. A cluster admin creates it."}
          </SettingsEmpty>
        ) : (
          <SettingsEmpty>{errorMessage(app.error)}</SettingsEmpty>
        )}
      </SettingsSection>
      <CreateDialog open={creating} onClose={() => setCreating(false)} />
      <ImportDialog open={importing} onClose={() => setImporting(false)} />
    </>
  );
}

function AppRow({ app }: { app: GithubApp }) {
  return (
    <SettingsRow
      data-testid="github-app"
      title={
        <>
          <span className="truncate">{app.name}</span>
          {app.webhooks ? (
            <Badge variant="success" size="sm">
              Webhooks
            </Badge>
          ) : (
            <Badge variant="outline" size="sm">
              No webhooks
            </Badge>
          )}
        </>
      }
      description={[
        `App ${app.app_id}`,
        app.owner && `owned by ${app.owner}`,
        `commits as ${app.bot}`,
        app.user_authorization ? "people can link their accounts" : "no account links (no client secret)",
        `registered ${ago(app.created_at)}`,
      ]
        .filter(Boolean)
        .join(" · ")}
      control={
        <Button size="xs" variant="outline" render={<a href={app.html_url} target="_blank" rel="noreferrer" />}>
          <ExternalLink /> On GitHub
        </Button>
      }
    />
  );
}

/** GitHub's manifest flow: post the manifest from this page, and GitHub sends the browser back here with a code. */
function CreateDialog({ open, onClose }: { open: boolean; onClose(): void }) {
  const [owner, setOwner] = useState("");
  const [name, setName] = useState("Anastro");
  const [administration, setAdministration] = useState(false);
  const start = useMutation({
    mutationFn: () =>
      call(
        api.POST("/v1/integrations/github/app/manifest", {
          body: {
            redirect_url: `${window.location.origin}${PAGE}`,
            ui_url: window.location.origin,
            github_org: owner.trim() || undefined,
            name: name.trim() || undefined,
            administration,
          },
        }),
      ),
    onSuccess: (m) => {
      sessionStorage.setItem(PENDING, JSON.stringify({ kind: "app", state: m.state } satisfies Pending));
      const form = document.createElement("form");
      form.method = "post";
      form.action = m.post_url;
      const field = document.createElement("input");
      field.type = "hidden";
      field.name = "manifest";
      field.value = JSON.stringify(m.manifest);
      form.append(field);
      document.body.append(form);
      form.submit();
    },
  });
  return (
    <Dialog open={open} onOpenChange={(o) => !o && onClose()}>
      <DialogPopup className="max-w-lg">
        <DialogHeader>
          <DialogTitle>Create a GitHub App</DialogTitle>
          <DialogDescription>
            GitHub opens with the app filled in: contents and pull requests read and write, checks and statuses read. Confirm it there and you come
            back here.
          </DialogDescription>
        </DialogHeader>
        <form
          className="flex min-h-0 flex-col"
          onSubmit={(e) => {
            e.preventDefault();
            start.mutate();
          }}
        >
          <DialogPanel className="space-y-4">
            <Field label="Name" hint="Unique on GitHub. Commits it makes show as <name>[bot].">
              <Input aria-label="Name" value={name} onChange={(e) => setName(e.target.value)} />
            </Field>
            <Field label="GitHub organization (optional)" hint="Owns the app. Empty: your own GitHub account does.">
              <Input aria-label="GitHub organization" font="mono" placeholder="acme" value={owner} onChange={(e) => setOwner(e.target.value)} />
            </Field>
            <label className="flex items-start justify-between gap-4 text-sm">
              <span className="space-y-1">
                <span className="block font-medium">Administration</span>
                <span className="block text-xs text-muted-foreground">Read and write, so Anastro can set up branch rulesets that keep agents off default branches.</span>
              </span>
              <Switch aria-label="Administration" checked={administration} onCheckedChange={setAdministration} />
            </label>
            <ErrorOrStepUp error={start.error} retry={() => start.mutate()} />
          </DialogPanel>
          <DialogFooter variant="bare">
            <Button variant="ghost" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" disabled={start.isPending}>
              {start.isPending && <Spinner />}
              Continue on GitHub
            </Button>
          </DialogFooter>
        </form>
      </DialogPopup>
    </Dialog>
  );
}

/** An app made by hand on GitHub: its ID and private key, and for account links and webhooks its secrets. */
function ImportDialog({ open, onClose }: { open: boolean; onClose(): void }) {
  const qc = useQueryClient();
  const [appId, setAppId] = useState("");
  const [key, setKey] = useState("");
  const [clientId, setClientId] = useState("");
  const [clientSecret, setClientSecret] = useState("");
  const [webhookSecret, setWebhookSecret] = useState("");
  const save = useMutation({
    mutationFn: () =>
      call(
        api.PUT("/v1/integrations/github/app", {
          body: {
            app_id: Number(appId),
            private_key: key,
            client_id: clientId.trim() || undefined,
            client_secret: clientSecret || undefined,
            webhook_secret: webhookSecret || undefined,
          },
        }),
      ),
    onSuccess: (app) => {
      qc.setQueryData(githubAppQuery.queryKey, app);
      void qc.invalidateQueries({ queryKey: ["github"] });
      setKey("");
      setClientSecret("");
      setWebhookSecret("");
      onClose();
    },
  });
  const valid = /^\d+$/.test(appId.trim()) && key.includes("PRIVATE KEY");
  return (
    <Dialog open={open} onOpenChange={(o) => !o && onClose()}>
      <DialogPopup className="max-w-lg">
        <DialogHeader>
          <DialogTitle>Use an existing GitHub App</DialogTitle>
          <DialogDescription>
            From the app's settings on GitHub. Its key and secrets are sealed on the control plane. Give it the callback URL below for account links.
          </DialogDescription>
        </DialogHeader>
        <form
          className="flex min-h-0 flex-col"
          onSubmit={(e) => {
            e.preventDefault();
            if (valid) save.mutate();
          }}
        >
          <DialogPanel className="space-y-4">
            <Field label="App ID">
              <Input aria-label="App ID" font="mono" inputMode="numeric" value={appId} onChange={(e) => setAppId(e.target.value)} />
            </Field>
            <Field label="Private key" hint="The .pem GitHub generated.">
              <Textarea
                aria-label="Private key"
                className="font-mono"
                rows={4}
                placeholder="-----BEGIN RSA PRIVATE KEY-----"
                value={key}
                onChange={(e) => setKey(e.target.value)}
              />
            </Field>
            <Field label="Client ID (optional)">
              <Input aria-label="Client ID" font="mono" value={clientId} onChange={(e) => setClientId(e.target.value)} />
            </Field>
            <Field label="Client secret (optional)" hint="Lets people link their GitHub accounts.">
              <Input aria-label="Client secret" type="password" autoComplete="off" value={clientSecret} onChange={(e) => setClientSecret(e.target.value)} />
            </Field>
            <Field label="Webhook secret (optional)" hint="Pull request and check events arrive with it.">
              <Input aria-label="Webhook secret" type="password" autoComplete="off" value={webhookSecret} onChange={(e) => setWebhookSecret(e.target.value)} />
            </Field>
            <Field label="Callback URL">
              <CodeBox>{`${window.location.origin}${PAGE}`}</CodeBox>
            </Field>
            <ErrorOrStepUp error={save.error} retry={() => save.mutate()} />
          </DialogPanel>
          <DialogFooter variant="bare">
            <Button variant="ghost" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" disabled={save.isPending || !valid}>
              {save.isPending && <Spinner />}
              Save
            </Button>
          </DialogFooter>
        </form>
      </DialogPopup>
    </Dialog>
  );
}

function installationFacts(i: GithubInstallation) {
  return [i.account_type === "Organization" ? "Organization" : "User account", i.repository_selection === "all" ? "all repositories" : "selected repositories", `installation ${i.id}`].join(" · ");
}

function Installations({ org, app, clusterAdmin }: { org: Org; app: GithubApp; clusterAdmin: boolean }) {
  const qc = useQueryClient();
  const admin = manages(org);
  const installations = useQuery(orgInstallationsQuery(org.id));
  const all = useQuery({ ...allInstallationsQuery, enabled: clusterAdmin });
  const refresh = () => void qc.invalidateQueries({ queryKey: ["github", "installations"] });
  const install = useMutation({
    mutationFn: () => call(api.POST("/v1/orgs/{org}/github/install", { params: { path: { org: org.id } } })),
    onSuccess: (r) => leaveFor(r.url, { kind: "install", state: r.state, org: org.id }),
    onError: report("Installing the app"),
  });
  const link = useMutation({
    mutationFn: (id: number) =>
      call(api.POST("/v1/orgs/{org}/github/installations", { params: { path: { org: org.id } }, body: { installation_id: id } })),
    onSuccess: refresh,
    onError: report("Linking the installation"),
  });
  const unlink = useMutation({
    mutationFn: (id: number) =>
      call(api.DELETE("/v1/orgs/{org}/github/installations/{installation}", { params: { path: { org: org.id, installation: id } } })),
    onSuccess: () => {
      refresh();
      void qc.invalidateQueries({ queryKey: ["project"] });
    },
    onError: report("Unlinking the installation"),
  });
  const mine = (installations.data ?? []).filter((i) => !i.removed);
  const unclaimed = (all.data ?? []).filter((i) => !i.org && !i.removed);
  return (
    <SettingsSection
      title="Installations"
      icon={<FolderGit2 className="size-4 text-muted-foreground" />}
      description={`The GitHub accounts ${org.name}'s projects can take repositories from. Install ${app.name} on an organization or user, and pick its repositories there.`}
      headerAction={
        admin && (
          <Button size="xs" disabled={install.isPending} onClick={() => install.mutate()}>
            {install.isPending ? <Spinner /> : <Plus />} Install on GitHub
          </Button>
        )
      }
    >
      {installations.isPending ? (
        <SettingsLoading rows={1} />
      ) : installations.isError ? (
        <SettingsEmpty>{errorMessage(installations.error)}</SettingsEmpty>
      ) : mine.length === 0 ? (
        <SettingsEmpty>
          {admin ? `Not installed for ${org.name} yet.` : `Not installed for ${org.name} yet. An owner or admin of ${org.name} installs it.`}
        </SettingsEmpty>
      ) : (
        mine.map((i) => (
          <SettingsRow
            key={i.id}
            data-testid={`installation-${i.account}`}
            title={
              <>
                <span className="truncate font-mono">{i.account}</span>
                {i.suspended && (
                  <Badge variant="warning" size="sm">
                    Suspended
                  </Badge>
                )}
              </>
            }
            description={installationFacts(i)}
            control={
              <>
                <Button
                  size="xs"
                  variant="ghost"
                  render={
                    <a
                      href={`https://github.com/${i.account_type === "Organization" ? `organizations/${i.account}/` : ""}settings/installations/${i.id}`}
                      target="_blank"
                      rel="noreferrer"
                    />
                  }
                >
                  <ExternalLink /> Repositories
                </Button>
                {admin && (
                  <Confirm
                    title={`Unlink ${i.account}?`}
                    description={`${org.name}'s projects lose its repositories, and machines' tokens for them are revoked. The app stays installed on GitHub.`}
                    action="Unlink"
                    onConfirm={() => unlink.mutate(i.id)}
                    trigger={
                      <Button size="icon-xs" variant="ghost-destructive" aria-label={`Unlink ${i.account}`}>
                        <Trash2 />
                      </Button>
                    }
                  />
                )}
              </>
            }
          />
        ))
      )}
      {clusterAdmin &&
        unclaimed.map((i) => (
          <SettingsRow
            key={`unclaimed:${i.id}`}
            data-testid={`unclaimed-${i.account}`}
            title={
              <>
                <span className="truncate font-mono">{i.account}</span>
                <Badge variant="outline" size="sm">
                  No org
                </Badge>
              </>
            }
            description={`${installationFacts(i)}. Installed, but no org has it: as a cluster admin, you can link it here.`}
            control={
              <Button size="xs" variant="outline" disabled={link.isPending} onClick={() => link.mutate(i.id)}>
                Link to {org.name}
              </Button>
            }
          />
        ))}
    </SettingsSection>
  );
}

function Repositories({ org }: { org: Org }) {
  const { projects } = useCurrent();
  const inOrg = projects.filter((p) => p.org_id === org.id);
  return (
    <SettingsSection
      title="Repositories"
      icon={<GitBranch className="size-4 text-muted-foreground" />}
      description="What each project's machines can clone, and push to when it's read-write. Project owners choose them from the installations above."
    >
      {inOrg.length === 0 ? <SettingsEmpty>No projects in {org.name} yet.</SettingsEmpty> : inOrg.map((p) => <ProjectRepos key={p.id} project={p} />)}
    </SettingsSection>
  );
}

function ProjectRepos({ project }: { project: Project }) {
  const qc = useQueryClient();
  const repos = useQuery(projectReposQuery(project.id));
  const [repo, setRepo] = useState("");
  const [write, setWrite] = useState(true);
  const key = projectReposQuery(project.id).queryKey;
  const add = useMutation({
    mutationFn: () => call(api.POST("/v1/projects/{project}/repos", { params: { path: { project: project.id } }, body: { repo: repo.trim(), write } })),
    onSuccess: () => {
      setRepo("");
      void qc.invalidateQueries({ queryKey: key });
    },
  });
  const remove = useMutation({
    mutationFn: (full: string) => {
      const [owner, name] = full.split("/");
      return call(api.DELETE("/v1/projects/{project}/repos/{owner}/{name}", { params: { path: { project: project.id, owner: owner!, name: name! } } }));
    },
    onSuccess: () => void qc.invalidateQueries({ queryKey: key }),
    onError: report("Removing the repository"),
  });
  const valid = /^[\w.-]+\/[\w.-]+$/.test(repo.trim());
  return (
    <SettingsRow title={project.name} data-testid={`repos-${project.name}`}>
      <div className="mt-2 space-y-2">
        {repos.isPending ? (
          <Spinner />
        ) : repos.isError ? (
          <p className="text-xs text-muted-foreground">{errorMessage(repos.error)}</p>
        ) : repos.data.length === 0 ? (
          <p className="text-xs text-muted-foreground">No repositories: its machines can't reach GitHub.</p>
        ) : (
          <ul className="space-y-1" aria-label={`${project.name} repositories`}>
            {repos.data.map((r) => (
              <li key={r.repo} className="flex items-center gap-2 text-sm">
                <span className="truncate font-mono">{r.repo}</span>
                <Badge variant={r.write ? "info" : "outline"} size="sm">
                  {r.write ? "Read-write" : "Read-only"}
                </Badge>
                <span className="text-xs text-muted-foreground">added {ago(r.added_at)}</span>
                <Confirm
                  title={`Remove ${r.repo} from ${project.name}?`}
                  description="Machines' next git requests for it fail, and the tokens they hold for it are revoked."
                  action="Remove"
                  onConfirm={() => remove.mutate(r.repo)}
                  trigger={
                    <Button size="icon-xs" variant="ghost-destructive" className="ms-auto" aria-label={`Remove ${r.repo}`}>
                      <Trash2 />
                    </Button>
                  }
                />
              </li>
            ))}
          </ul>
        )}
        <form
          className="flex flex-wrap items-center gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            if (valid) add.mutate();
          }}
        >
          <Input
            aria-label={`Add a repository to ${project.name}`}
            font="mono"
            size="sm"
            className="w-64"
            placeholder="owner/name"
            value={repo}
            onChange={(e) => {
              setRepo(e.target.value);
              add.reset();
            }}
          />
          <label className="flex items-center gap-1.5 text-xs text-muted-foreground">
            <Switch size="sm" aria-label="Read-write" checked={write} onCheckedChange={setWrite} />
            Read-write
          </label>
          <Button size="xs" type="submit" variant="outline" disabled={!valid || add.isPending}>
            {add.isPending && <Spinner />}
            Add
          </Button>
        </form>
        {add.isError && <ErrorOrStepUp error={add.error} retry={() => add.mutate()} />}
      </div>
    </SettingsRow>
  );
}

function Account({ app }: { app: GithubApp }) {
  const qc = useQueryClient();
  const user = useQuery(githubUserQuery);
  const linked = user.data;
  const start = useMutation({
    mutationFn: () =>
      call(api.POST("/v1/integrations/github/user/authorize", { body: { redirect_uri: `${window.location.origin}${PAGE}` } })),
    onSuccess: (r) => leaveFor(r.url, { kind: "user", state: r.state }),
    onError: report("Linking your GitHub account"),
  });
  const unlink = useMutation({
    mutationFn: () => call(api.DELETE("/v1/integrations/github/user")),
    onSuccess: () => void qc.resetQueries({ queryKey: githubUserQuery.queryKey }),
    onError: report("Unlinking your GitHub account"),
  });
  return (
    <SettingsSection
      title="Your GitHub account"
      icon={<UserRound className="size-4 text-muted-foreground" />}
      description="Optional. Threads you start commit as you, and what you do on pull requests from here is done on GitHub as you."
    >
      {user.isPending ? (
        <SettingsLoading rows={1} />
      ) : linked ? (
        <SettingsRow
          data-testid="github-user"
          title={<span className="font-mono">{linked.login}</span>}
          description={`Commits as ${linked.email} · linked ${ago(linked.linked_at)}`}
          control={
            <Button size="xs" variant="ghost" disabled={unlink.isPending} onClick={() => unlink.mutate()}>
              Unlink
            </Button>
          }
        />
      ) : (
        <SettingsRow
          title="Not linked"
          description={
            app.user_authorization
              ? `Without it, threads you start commit as ${app.bot}.`
              : `${app.name} has no client secret, so accounts can't be linked: a cluster admin adds it.`
          }
          control={
            app.user_authorization && (
              <Button size="xs" disabled={start.isPending} onClick={() => start.mutate()}>
                {start.isPending && <Spinner />}
                Link GitHub account
              </Button>
            )
          }
        />
      )}
    </SettingsSection>
  );
}

const authors = [
  ["user", "The person the machine acts for"],
  ["bot", "The app's bot"],
  ["fixed", "A fixed name and email"],
] as const;
const committers = [
  ["bot", "The app's bot"],
  ["author", "The author"],
] as const;
const signings = [
  ["verified", "Verified, for commits made through GitHub"],
  ["unsigned", "Unsigned"],
] as const;

/** The org's git identity and branch policy (§19.2): machines get them as environment variables. */
function GitIdentity({ org, bot }: { org: Org; bot?: string }) {
  const settings = useQuery(gitSettingsQuery(org.id));
  return (
    <SettingsSection
      title="Commit identity and branches"
      icon={<GitCommitHorizontal className="size-4 text-muted-foreground" />}
      description={`Who commits from ${org.name}'s machines appear to come from, and the branch prefix agents use. Machines get them as GIT_AUTHOR_*, GIT_COMMITTER_*, ANASTRO_GIT_BRANCH_PREFIX and ANASTRO_GIT_TRAILERS.`}
    >
      {settings.isPending ? (
        <SettingsLoading rows={2} />
      ) : settings.isError ? (
        <SettingsEmpty>{errorMessage(settings.error)}</SettingsEmpty>
      ) : (
        <GitForm key={JSON.stringify(settings.data)} org={org} saved={settings.data} bot={bot} />
      )}
    </SettingsSection>
  );
}

function GitForm({ org, saved, bot }: { org: Org; saved: Git; bot?: string }) {
  const qc = useQueryClient();
  const admin = manages(org);
  const [g, setG] = useState(saved);
  const [trailers, setTrailers] = useState(saved.trailers.join("\n"));
  const next: Git = {
    ...g,
    author_name: g.author === "fixed" ? g.author_name : null,
    author_email: g.author === "fixed" ? g.author_email : null,
    trailers: trailers
      .split("\n")
      .map((t) => t.trim())
      .filter(Boolean),
  };
  const dirty = JSON.stringify(next) !== JSON.stringify({ ...saved, author_name: saved.author === "fixed" ? saved.author_name : null, author_email: saved.author === "fixed" ? saved.author_email : null });
  const save = useMutation({
    mutationFn: () => call(api.PUT("/v1/orgs/{org}/git", { params: { path: { org: org.id } }, body: next })),
    onSuccess: (s) => qc.setQueryData(gitSettingsQuery(org.id).queryKey, s),
  });
  const set = (p: Partial<Git>) => {
    setG({ ...g, ...p });
    save.reset();
  };
  const bots = bot ?? "the app's bot";
  return (
    <>
      <SettingsRow
        title="Commit author"
        description={g.author === "user" ? `Their linked GitHub name and no-reply email; ${bots} for anyone who hasn't linked.` : undefined}
        control={<Choice label="Commit author" value={g.author} disabled={!admin} onChange={(author) => set({ author })} options={authors} />}
      >
        {g.author === "fixed" && (
          <div className="mt-3 grid gap-3 sm:grid-cols-2">
            <Field label="Author name">
              <Input aria-label="Author name" disabled={!admin} value={g.author_name ?? ""} onChange={(e) => set({ author_name: e.target.value })} />
            </Field>
            <Field label="Author email">
              <Input aria-label="Author email" type="email" disabled={!admin} value={g.author_email ?? ""} onChange={(e) => set({ author_email: e.target.value })} />
            </Field>
          </div>
        )}
      </SettingsRow>
      <SettingsRow
        title="Committer"
        control={<Choice label="Committer" value={g.committer} disabled={!admin} onChange={(committer) => set({ committer })} options={committers} />}
      />
      <SettingsRow
        title="Branch prefix"
        description="Agents name their branches under it. Nothing enforces it yet: protect default branches with a GitHub ruleset."
        control={
          <Input aria-label="Branch prefix" font="mono" size="sm" className="w-40" disabled={!admin} value={g.branch_prefix} onChange={(e) => set({ branch_prefix: e.target.value })} />
        }
      />
      <SettingsRow
        title="Commit signing"
        control={<Choice label="Commit signing" value={g.signing} disabled={!admin} onChange={(signing) => set({ signing })} options={signings} />}
      />
      <SettingsRow title="Trailers" description="One `Key: value` line each, added to commit messages: {user.name}, {user.github_email}, {thread.id}, {machine.name}.">
        <Textarea
          aria-label="Trailers"
          className="mt-3 font-mono"
          rows={2}
          disabled={!admin}
          placeholder="Co-authored-by: {user.name} <{user.github_email}>"
          value={trailers}
          onChange={(e) => {
            setTrailers(e.target.value);
            save.reset();
          }}
        />
      </SettingsRow>
      {admin && (dirty || save.isError) && (
        <div className="space-y-3 px-3 py-3 sm:px-4">
          <ErrorOrStepUp error={save.error} retry={() => save.mutate()} />
          <div className="flex justify-end gap-2">
            <Button
              size="xs"
              variant="ghost"
              onClick={() => {
                setG(saved);
                setTrailers(saved.trailers.join("\n"));
                save.reset();
              }}
            >
              Discard
            </Button>
            <Button size="xs" disabled={save.isPending || !dirty} onClick={() => save.mutate()}>
              {save.isPending && <Spinner />}
              Save
            </Button>
          </div>
        </div>
      )}
    </>
  );
}
