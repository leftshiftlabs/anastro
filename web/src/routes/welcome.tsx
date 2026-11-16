// The first-run Welcome page and the no-projects hero, after T3 Code's
// WelcomePage and NoProjectsHero (MIT; see THIRD_PARTY_NOTICES.md), with what
// applies here: an inference account to call models on, a project to start
// threads in, and connectors (remote MCP servers) for their tools.
import { useQuery } from "@tanstack/react-query";
import { Link, useNavigate } from "@tanstack/react-router";
import { CircleCheckIcon, CircleDashedIcon, PlugIcon, PlusIcon } from "lucide-react";
import type { ReactNode } from "react";
import { errorMessage } from "@/api/client";
import { inferenceAccountsQuery, mcpServersQuery } from "@/api/queries";
import { openAddProject } from "@/components/add-project";
import { Button } from "@/components/ui/button";
import { Empty, EmptyDescription, EmptyHeader, EmptyTitle } from "@/components/ui/empty";
import { useCurrent } from "@/lib/org";
import { Mark } from "@/components/mark";
import { updateSettings } from "@/lib/settings";

/** With no project yet: what to do first (T3 Code's NoProjectsHero). */
export function NoProjectsHero() {
  return (
    <Empty className="flex-1">
      <div className="w-full max-w-lg px-8 py-12">
        <EmptyHeader className="max-w-none">
          <EmptyTitle>What should we work on?</EmptyTitle>
          <EmptyDescription>Start a one-off thread, or add a project to keep related work together.</EmptyDescription>
          <div className="mt-6 flex justify-center gap-2">
            <Button size="sm" render={<Link to="/one-off" />}>Start one-off thread</Button>
            <Button size="sm" onClick={openAddProject}>
              <PlusIcon className="size-4" />
              Add project
            </Button>
            <Button size="sm" variant="outline" render={<Link to="/welcome" />}>
              Getting started
            </Button>
          </div>
        </EmptyHeader>
      </div>
    </Empty>
  );
}

// Each part of the page is one band: its label on the left, its rows on the right.
function WelcomeSection({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section aria-label={title} className="grid gap-x-10 border-b border-border/60 py-4 sm:grid-cols-[6rem_minmax(0,1fr)]">
      <h2 className="text-sm leading-10 text-muted-foreground">{title}</h2>
      <div className="min-w-0">{children}</div>
    </section>
  );
}

// Rows share one icon column, so names and steps line up down the page.
function Row({ done, children, action }: { done?: boolean; children: ReactNode; action?: ReactNode }) {
  return (
    <div className="flex min-h-10 items-center gap-3">
      <span className="flex size-5 shrink-0 items-center justify-center text-muted-foreground">
        {done ? <CircleCheckIcon className="size-4 text-success" aria-label="Done" /> : <CircleDashedIcon className="size-4" aria-hidden />}
      </span>
      <span className="min-w-0 flex-1 text-sm">{children}</span>
      {action}
    </div>
  );
}

/** Welcome (T3 Code's onboarding): link an inference account, create a project, add connectors. */
export function Welcome() {
  const navigate = useNavigate();
  const { org, projects } = useCurrent();
  const accounts = useQuery({ ...inferenceAccountsQuery(org?.id ?? ""), enabled: !!org });
  const servers = useQuery({ ...mcpServersQuery(org?.id ?? ""), enabled: !!org });
  const linked = (accounts.data ?? []).filter((a) => a.status !== "revoked");
  const start = () => {
    updateSettings({ welcomed: true });
    void navigate(projects[0] ? { to: "/projects/$projectId", params: { projectId: projects[0].id } } : { to: "/" });
  };
  return (
    <div className="min-h-0 flex-1 overflow-y-auto">
      <div className="mx-auto flex min-h-full w-full max-w-3xl flex-col px-6 pt-12 pb-8 sm:pt-20">
        <h1 className="flex items-center gap-3 font-display text-3xl font-bold text-foreground">
          <Mark className="size-8" />
          Welcome to Anastro
        </h1>
        <p className="mt-1.5 text-sm text-muted-foreground">
          Setting up <span className="text-foreground">{org?.name ?? "your organization"}</span>.
        </p>
        <div className="mt-10 border-t border-border/60">
          <WelcomeSection title="Models">
            {accounts.isError ? (
              <p className="text-sm leading-10 text-muted-foreground">{errorMessage(accounts.error)}</p>
            ) : accounts.isPending ? (
              <p className="text-sm leading-10 text-muted-foreground">Checking inference accounts…</p>
            ) : linked.length ? (
              linked.map((a) => (
                <Row key={a.id} done>
                  {a.label} <span className="text-muted-foreground">{a.default ? "· default" : ""}</span>
                </Row>
              ))
            ) : (
              <Row
                action={
                  <Button size="sm" variant="outline" render={<Link to="/settings/inference" />}>
                    Link an account
                  </Button>
                }
              >
                <span className="text-muted-foreground">Link an OpenAI, Anthropic or ChatGPT account for threads to call models on.</span>
              </Row>
            )}
          </WelcomeSection>
          <WelcomeSection title="Projects">
            {projects.map((p) => (
              <Row key={p.id} done>
                {p.display_name}
              </Row>
            ))}
            <Row
              action={
                <Button size="sm" variant="outline" onClick={openAddProject}>
                  <PlusIcon className="size-4" />
                  Add project
                </Button>
              }
            >
              <span className="text-muted-foreground">{projects.length ? "Another project for other work." : "A project holds threads and the machines they make."}</span>
            </Row>
          </WelcomeSection>
          <WelcomeSection title="Tools">
            {(servers.data ?? []).map((s) => (
              <Row key={s.id} done>
                {s.name}
              </Row>
            ))}
            <Row
              action={
                <Button size="sm" variant="outline" render={<Link to="/settings/mcp" />}>
                  <PlugIcon className="size-4" />
                  Connectors
                </Button>
              }
            >
              <span className="text-muted-foreground">Optional: add connectors, remote MCP servers whose tools threads can call.</span>
            </Row>
          </WelcomeSection>
        </div>
        <div className="mt-6 flex flex-wrap items-center justify-end gap-3">
          {projects.length === 0 && <Button variant="outline" render={<Link to="/one-off" />}>Start one-off thread</Button>}
          <Button onClick={start}>{projects.length ? "Start" : "Skip for now"}</Button>
        </div>
      </div>
    </div>
  );
}
