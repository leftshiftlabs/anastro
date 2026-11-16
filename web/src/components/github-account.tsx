// Your GitHub account, on Settings → Account (§19.1): yours across every org,
// so threads you start commit as you and pull request actions are yours.
// GitHub sends the browser back here, the app's callback, from a link.
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { CircleAlert, CircleCheck, UserRound } from "lucide-react";
import { useNavigate, useSearch } from "@tanstack/react-router";
import { useEffect, useState } from "react";
import { ApiError, api, call, errorMessage } from "@/api/client";
import { githubAppQuery, githubUserEmailsQuery, githubUserQuery } from "@/api/queries";
import type { GithubUserLink } from "@/api/types";
import { desktop } from "@/lib/desktop";
import { ago } from "@/lib/format";
import { leaveFor, type Outcome, takePending } from "@/lib/github-return";
import { report } from "@/routes/settings";
import { Choice } from "./page";
import { SettingsLoading, SettingsRow, SettingsSection } from "./settings-layout";
import { Alert, AlertDescription } from "./ui/alert";
import { Button } from "./ui/button";
import { Input } from "./ui/input";
import { Spinner } from "./ui/spinner";

const PAGE = "/settings";

/**
 * Where GitHub sends the browser back. The desktop and phone apps open GitHub
 * in the system browser, so it comes back to them through a deep link, which
 * they take to PAGE in their window. `anastroctl ui` has a new origin each
 * run, but GitHub takes the app's `http://127.0.0.1/callback` on any port, and
 * the proxy relays it to PAGE.
 */
function returnTo(): string {
  if (desktop) return "anastro://github/callback";
  const { hostname, port, origin } = window.location;
  const local = hostname === "localhost" || hostname.endsWith(".localhost");
  return local && port ? `http://127.0.0.1:${port}/callback` : `${origin}${PAGE}`;
}

/**
 * The apps name themselves, so with the tunnel on the cluster sends GitHub's
 * return to its hooks hostname, which sends the app back (§11.5).
 */
function appClient(): { client?: "desktop" | "ios" } {
  if (!desktop) return {};
  return { client: /iPhone|iPad|iPod/.test(navigator.userAgent) ? "ios" : "desktop" };
}

/** Each return is one-time: StrictMode's second effect mustn't spend its state again. */
const handled = new Set<string>();

function useLinkReturn(): Outcome | undefined {
  const qc = useQueryClient();
  const navigate = useNavigate();
  const search = useSearch({ strict: false }) as { code?: string; state?: string; redirect_state?: string; redirect_verifier?: string };
  // With the tunnel, the app comes back with the state only, and claims the
  // code GitHub sent to the hooks hostname (§11.5).
  const state = search.state ?? search.redirect_state;
  const once = search.code ?? search.redirect_state;
  const [outcome, setOutcome] = useState<Outcome>();
  useEffect(() => {
    if (!state || !once || handled.has(once)) return;
    handled.add(once);
    const pending = takePending();
    const finish = async () => {
      if (pending?.kind !== "user" || pending.state !== state) throw new Error("this browser didn't start that link: start again");
      let code = search.code;
      if (!code && pending.claim) {
        const claimed = await call(
          api.POST("/v1/redirects/claim", { body: { state, claim: pending.claim, verifier: search.redirect_verifier } }),
        );
        if (claimed?.error) throw new Error(claimed.error_description ?? claimed.error);
        code = claimed?.code ?? undefined;
      }
      if (!code) throw new Error("GitHub's return had no code: start again");
      const link = await call(api.POST("/v1/integrations/github/user", { body: { code, state } }));
      return `Linked GitHub account ${link.login}.`;
    };
    finish()
      .then((message) => setOutcome({ ok: true, message }))
      .catch((e: unknown) => setOutcome({ ok: false, message: `GitHub didn't finish: ${errorMessage(e)}` }))
      .finally(() => {
        void qc.invalidateQueries({ queryKey: ["github"] });
        void navigate({ to: PAGE, search: {}, replace: true });
      });
  }, [once, state, search.code, search.redirect_verifier, qc, navigate]);
  return outcome;
}

export function GithubAccount() {
  const qc = useQueryClient();
  const app = useQuery(githubAppQuery);
  const user = useQuery({ ...githubUserQuery, enabled: !!app.data });
  const linked = user.data;
  const outcome = useLinkReturn();
  const start = useMutation({
    mutationFn: () =>
      call(api.POST("/v1/integrations/github/user/authorize", { body: { redirect_uri: returnTo(), ...appClient() } })),
    onSuccess: (r) => leaveFor(r.url, { kind: "user", state: r.state, ...(r.claim ? { claim: r.claim } : {}) }),
    onError: report("Linking your GitHub account"),
  });
  const unlink = useMutation({
    mutationFn: () => call(api.DELETE("/v1/integrations/github/user")),
    onSuccess: () => void qc.resetQueries({ queryKey: githubUserQuery.queryKey }),
    onError: report("Unlinking your GitHub account"),
  });
  // GitHub turned off on this cluster: nothing to link.
  if (app.error instanceof ApiError && app.error.status === 503) return null;
  const noApp = app.error instanceof ApiError && app.error.status === 409;
  return (
    <SettingsSection
      title="GitHub account"
      icon={<UserRound className="size-4 text-muted-foreground" />}
      description="Optional, and yours in every org. Threads you start commit as you, and what you do on pull requests from here is done on GitHub as you."
    >
      {outcome && (
        <Alert variant={outcome.ok ? "success" : "error"} role={outcome.ok ? "status" : "alert"} data-testid="github-link-outcome">
          {outcome.ok ? <CircleCheck /> : <CircleAlert />}
          <AlertDescription>{outcome.message}</AlertDescription>
        </Alert>
      )}
      {app.isPending || (app.data && user.isPending) ? (
        <SettingsLoading rows={1} />
      ) : noApp ? (
        <SettingsRow title="Not linked" description="This cluster has no GitHub App yet. A cluster admin creates it in an org's Settings → GitHub." />
      ) : app.isError ? (
        <SettingsRow title="Not linked" description={errorMessage(app.error)} />
      ) : linked ? (
        <>
          <SettingsRow
            data-testid="github-user"
            title={<span className="font-mono">{linked.login}</span>}
            description={`Linked ${ago(linked.linked_at)}`}
            control={
              <Button size="xs" variant="ghost" disabled={unlink.isPending} onClick={() => unlink.mutate()}>
                Unlink
              </Button>
            }
          />
          <CommitName linked={linked} />
          <CommitEmail linked={linked} />
        </>
      ) : (
        <SettingsRow
          title="Not linked"
          description={
            app.data.user_authorization
              ? `Without it, threads you start commit as ${app.data.bot}.`
              : `${app.data.name} has no client secret, so accounts can't be linked: a cluster admin adds it.`
          }
          control={
            app.data.user_authorization && (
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

/** The name your commits use: your GitHub profile's, or one you choose. */
function CommitName({ linked }: { linked: GithubUserLink }) {
  const qc = useQueryClient();
  const chosen = linked.name === linked.profile_name ? "" : linked.name;
  const [name, setName] = useState(chosen);
  const set = useMutation({
    mutationFn: (commit_name: string) => call(api.PATCH("/v1/integrations/github/user", { body: { commit_name: commit_name.trim() || null } })),
    onSuccess: (link) => {
      qc.setQueryData(githubUserQuery.queryKey, link);
      setName(link.name === link.profile_name ? "" : link.name);
    },
    onError: report("Changing your commit name"),
  });
  const dirty = name.trim() !== chosen;
  return (
    <SettingsRow
      title="Commit name"
      description="Who your commits are by. Empty: your GitHub profile's name."
      control={
        <form
          className="flex items-center gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            if (dirty) set.mutate(name);
          }}
        >
          <Input aria-label="Commit name" className="w-56" placeholder={linked.profile_name} value={name} disabled={set.isPending} onChange={(e) => setName(e.target.value)} />
          {dirty && (
            <Button size="xs" type="submit" disabled={set.isPending}>
              {set.isPending && <Spinner />}
              Save
            </Button>
          )}
        </form>
      }
    />
  );
}

/** The address your commits use: the no-reply one, or one of your verified GitHub emails. */
function CommitEmail({ linked }: { linked: GithubUserLink }) {
  const qc = useQueryClient();
  const emails = useQuery(githubUserEmailsQuery);
  const set = useMutation({
    mutationFn: (email: string) => call(api.PATCH("/v1/integrations/github/user", { body: { commit_email: email } })),
    onSuccess: (link) => qc.setQueryData(githubUserQuery.queryKey, link),
    onError: report("Changing your commit email"),
  });
  const options = (emails.data ?? [{ email: linked.noreply_email, noreply: true, primary: false }]).map(
    (e) => [e.email, e.noreply ? `${e.email} (no-reply)` : e.primary ? `${e.email} (primary)` : e.email] as const,
  );
  // What's chosen stays in the list while the rest load, or if GitHub won't list them.
  if (!options.some(([e]) => e === linked.email)) options.push([linked.email, linked.email]);
  return (
    <SettingsRow
      title="Commit email"
      description={
        emails.isError
          ? errorMessage(emails.error)
          : "Where your commits are attributed on GitHub. The no-reply address keeps your own email private."
      }
      control={
        <Choice
          label="Commit email"
          className="max-w-80"
          value={linked.email}
          options={options}
          disabled={set.isPending || emails.isPending}
          onChange={(email) => set.mutate(email)}
        />
      }
    />
  );
}
