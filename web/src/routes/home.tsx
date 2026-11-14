import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useLocation, useNavigate } from "@tanstack/react-router";
import { useEffect, useMemo, useRef, useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { projectsQuery, threadDefaultsQuery, whoamiQuery } from "@/api/queries";
import type { Project } from "@/api/types";
import { type Access, AccessPicker } from "@/components/chat/access-picker";
import { ChatDropZone, Composer, type Message } from "@/components/chat/composer";
import { RightPanelReopen } from "@/components/inspector";
import { NavToggle } from "@/components/nav-toggle";
import { Button, InlineButton } from "@/components/ui/button";
import {
  Combobox,
  ComboboxEmpty,
  ComboboxItem,
  ComboboxList,
  ComboboxPopup,
  ComboboxSearchInput,
  ComboboxTrigger,
  useComboboxFilter,
} from "@/components/ui/combobox";
import { Empty, EmptyDescription, EmptyHeader, EmptyTitle } from "@/components/ui/empty";
import { Tooltip, TooltipPopup, TooltipTrigger } from "@/components/ui/tooltip";
import { useDrafts } from "@/lib/drafts";
import { notify } from "@/components/notices";
import { useCurrent } from "@/lib/org";
import { parsePromptLink } from "@/lib/prompt-links";
import { useSettings } from "@/lib/settings";
import { NoProjectsHero } from "./welcome";
import { useUi } from "@/lib/store";
import type { Traits } from "@/lib/traits";

/** No thread open: T3 Code's NoActiveThreadState. */
export function Home() {
  const { org, projects, oneOffProject } = useCurrent();
  const loaded = useQuery(projectsQuery).isSuccess;
  const welcomed = useSettings((s) => s.welcomed);
  const navigate = useNavigate();
  // The first time, with nothing set up yet, the Welcome page (T3 Code's onboarding).
  const first = !!org && loaded && projects.length === 0 && !oneOffProject && !welcomed;
  useEffect(() => {
    if (first) void navigate({ to: "/welcome", replace: true });
  }, [first, navigate]);
  return (
    <>
      <header className="flex h-(--workspace-topbar-height) shrink-0 items-center gap-2 border-b px-4">
        <NavToggle />
        <span className="text-sm font-medium text-foreground md:text-muted-foreground/60">No active thread</span>
        <RightPanelReopen className="ms-auto" />
      </header>
      {projects.length === 0 ? (
        <NoProjectsHero />
      ) : (
        <Empty className="flex-1">
          <div className="w-full max-w-lg px-8 py-12">
            <EmptyHeader className="max-w-none">
              <EmptyTitle>Pick a thread to continue</EmptyTitle>
              <EmptyDescription>Select an existing thread or create a new one to get started.</EmptyDescription>
            </EmptyHeader>
          </div>
        </Empty>
      )}
    </>
  );
}

const draftKey = (project: string) => `new:${project}`;
const oneOffDraftScope = (org: string, user: string) => `one-off:${org}:${user}`;
const draftScope = (project: Project) => project.one_off_for ? oneOffDraftScope(project.org_id, project.one_off_for) : project.id;

/** The scope is created only when someone opens a one-off draft. */
export function OneOffThread() {
  const { org } = useCurrent();
  const me = useQuery(whoamiQuery).data;
  const qc = useQueryClient();
  const scope = useQuery({
    queryKey: ["one-off-project", org?.id, me?.kind === "user" ? me.id : undefined],
    enabled: !!org && me?.kind === "user",
    staleTime: Infinity,
    queryFn: async () => {
      const project = await call(api.POST("/v1/orgs/{org}/one-off-project", { params: { path: { org: org!.id } } }));
      qc.setQueryData(projectsQuery.queryKey, (all: Project[] | undefined) => [...(all ?? []).filter((p) => p.id !== project.id), project]);
      return project;
    },
  });
  if (scope.data) return <NewThread key={scope.data.id} project={scope.data} />;
  return (
    <Empty className="flex-1">
      <EmptyHeader>
        <EmptyTitle>{scope.isError ? "Could not start a one-off thread" : "Opening a one-off thread…"}</EmptyTitle>
        {scope.isError && (
          <>
            <EmptyDescription>{errorMessage(scope.error)}</EmptyDescription>
            <Button onClick={() => void scope.refetch()}>Try again</Button>
          </>
        )}
      </EmptyHeader>
    </Empty>
  );
}

/**
 * A prompt link (`/new?prompt=…&project=…`, T3 Code's): a new thread in the
 * project it names, else a one-off thread, with the prompt in its
 * composer, after a draft already there.
 */
export function NewThreadLink() {
  const navigate = useNavigate();
  // Read raw: the router's search parsing would turn `prompt=123` into a number.
  const search = useLocation({ select: (l) => l.searchStr });
  const { projects, org } = useCurrent();
  const me = useQuery(whoamiQuery).data;
  const all = useQuery(projectsQuery);
  const parsed = useMemo(() => parsePromptLink(search), [search]);
  const project = parsed.ok && all.isSuccess && parsed.link.project ? (projects.find((p) => p.id === parsed.link.project) ?? all.data.find((p) => p.id === parsed.link.project)) : undefined;
  const opened = useRef(false);
  useEffect(() => {
    if (!parsed.ok || !all.isSuccess || !org || me?.kind !== "user" || opened.current) return;
    opened.current = true;
    const ui = useUi.getState();
    const key = draftKey(project ? draftScope(project) : oneOffDraftScope(org.id, me.id));
    const draft = ui.drafts[key] ?? "";
    ui.setDraft(key, draft.trim() ? `${draft.replace(/\s+$/, "")}\n\n${parsed.link.prompt}` : parsed.link.prompt);
    if (parsed.link.hidden > 0)
      notify(`Removed ${parsed.link.hidden} hidden character${parsed.link.hidden === 1 ? "" : "s"} from the linked prompt.`);
    void navigate(project ? { to: "/projects/$projectId", params: { projectId: project.id }, replace: true } : { to: "/one-off", replace: true });
  }, [parsed, project, org, me, all.isSuccess, navigate]);
  if (parsed.ok) return null;
  return (
    <Empty className="flex-1">
      <EmptyHeader className="max-w-md">
        <EmptyTitle>Could not open the link</EmptyTitle>
        <EmptyDescription>{parsed.error}</EmptyDescription>
      </EmptyHeader>
    </Empty>
  );
}

/** A new thread's draft goes with you to another project; one of its own there is kept, after it. */
export function moveDraft(from: string, to: string) {
  const ui = useUi.getState();
  const text = ui.drafts[draftKey(from)] ?? "";
  const there = ui.drafts[draftKey(to)] ?? "";
  if (text) ui.setDraft(draftKey(to), there.trim() ? `${there.replace(/\s+$/, "")}\n\n${text}` : text);
  ui.setDraft(draftKey(from), "");
  const drafts = useDrafts.getState();
  const files = drafts.files[draftKey(from)] ?? [];
  if (files.length) drafts.setFiles(draftKey(to), (have) => [...have, ...files]);
  drafts.setFiles(draftKey(from), []);
}

/** The headline's project, a picker for another (T3 Code's DraftHeroHeadline). */
function ProjectPicker({ project }: { project: Project }) {
  const navigate = useNavigate();
  const { projects } = useCurrent();
  const me = useQuery(whoamiQuery).data;
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const filter = useComboboxFilter();
  const label = project.one_off_for ? "No project" : project.display_name;
  const items = [{ value: "one-off", label: "No project (one-off)" }, ...projects.map((p) => ({ value: p.id, label: p.display_name }))];
  const search = query.trim();
  const shown = search ? items.filter((item) => filter.contains(item, search, (i) => i.label)) : items;
  return (
    <Combobox
      items={items}
      filteredItems={shown}
      autoHighlight
      itemToStringLabel={(item) => item.label}
      isItemEqualToValue={(a, b) => a.value === b.value}
      open={open}
      onOpenChange={(o) => {
        setOpen(o);
        setQuery("");
      }}
      value={items.find((i) => i.value === (project.one_off_for ? "one-off" : project.id)) ?? null}
      onValueChange={(item) => {
        if (!item) return;
        setOpen(false);
        if (item.value === "one-off") {
          if (project.one_off_for || me?.kind !== "user") return;
          moveDraft(draftScope(project), oneOffDraftScope(project.org_id, me.id));
          void navigate({ to: "/one-off" });
          return;
        }
        if (item.value === project.id) return;
        moveDraft(draftScope(project), item.value);
        void navigate({ to: "/projects/$projectId", params: { projectId: item.value } });
      }}
    >
      <Tooltip>
        <TooltipTrigger
          render={<ComboboxTrigger render={<InlineButton tone="picker" />} aria-label={`Project: ${label}`} className="pointer-events-auto max-w-64 align-baseline" />}
        >
          <span className="min-w-0 truncate">{label}</span>
        </TooltipTrigger>
        <TooltipPopup side="top">{label}</TooltipPopup>
      </Tooltip>
      <ComboboxPopup align="center" className="w-72 overflow-hidden">
        <ComboboxSearchInput aria-label="Search projects" placeholder="Search projects..." value={query} onChange={(e) => setQuery(e.target.value)} />
        <ComboboxEmpty>No matching projects.</ComboboxEmpty>
        <ComboboxList>
          {(item: (typeof items)[number]) => (
            <ComboboxItem key={item.value} value={item}>
              <span className="min-w-0 flex-1 truncate text-sm">{item.label}</span>
            </ComboboxItem>
          )}
        </ComboboxList>
      </ComboboxPopup>
    </Combobox>
  );
}

/** A project with no thread open: start one, like T3 Code's new-thread draft. It has no machines until it makes them (§15.2). */
export function NewThread({ project }: { project: Project }) {
  const qc = useQueryClient();
  const navigate = useNavigate();
  // Settings → Defaults, until you pick otherwise (T3 Code's default model and mode for new threads).
  const [model, setModel] = useState<string | null>(() => useSettings.getState().defaultModel);
  const [traits, setTraits] = useState<Traits>({ effort: null, fast: false });
  // Until you pick one, the cluster's default, which a new thread gets without asking.
  const defaults = useQuery(threadDefaultsQuery);
  const [access, setAccess] = useState<Access | null>(() => useSettings.getState().defaultAccess);
  const start = async (m: Message) => {
    const t = await call(
      api.POST("/v1/threads", {
        body: {
          project: project.id,
          title: (m.text.split("\n")[0] || m.attachments[0]?.name || "New thread").slice(0, 80),
          message: m.text,
          ...(m.model ? { model: m.model } : {}),
          ...(m.effort ? { effort: m.effort } : {}),
          ...(m.fast ? { fast: true } : {}),
          ...(access ? { access } : {}),
          ...(m.attachments.length ? { attachments: m.attachments.map(({ name, media_type, data }) => ({ name, media_type, data })) } : {}),
        },
      }),
    );
    void qc.invalidateQueries({ queryKey: ["threads"] });
    // In the background, the draft stays for the next one (T3 Code's background send).
    if (m.background) notify(`Started “${t.thread.title || "New thread"}” in the background.`);
    else await navigate({ to: "/projects/$projectId/threads/$threadId", params: { projectId: project.id, threadId: t.thread.id } });
  };
  return (
    <>
      <header className="flex h-(--workspace-topbar-height) shrink-0 items-center gap-2 border-b px-4">
        <NavToggle />
        <h1 className="truncate text-sm font-medium">
          {project.one_off_for ? "New one-off thread" : (
            <>New thread <span className="ml-1 font-normal text-muted-foreground">in {project.display_name}</span></>
          )}
        </h1>
        <RightPanelReopen className="ms-auto" />
      </header>
      <ChatDropZone draftKey={draftKey(draftScope(project))}>
        <div className="flex flex-1 flex-col justify-center pb-[12vh]">
          <h2
            aria-label={project.one_off_for ? "What should we work on?" : `What should we build in ${project.display_name}?`}
            className="mx-auto mb-6 w-full max-w-(--chat-content-max-width) px-5 text-center text-2xl font-normal tracking-tight text-foreground sm:text-3xl"
          >
            {project.one_off_for ? (
              <>What should we work on? <span className="mt-3 block text-sm text-muted-foreground"><ProjectPicker project={project} /></span></>
            ) : (
              <>What should we build in <ProjectPicker project={project} />?</>
            )}
          </h2>
          <Composer
            hero
            draftKey={draftKey(draftScope(project))}
            placeholder="Describe the task. The agent creates machines as it needs them."
            model={model}
            onModel={setModel}
            traits={traits}
            onTraits={setTraits}
            onSend={start}
            footer={<AccessPicker access={access ?? defaults.data?.access ?? "supervised"} onAccess={setAccess} />}
            mentions={{ project: project.id }}
          />
        </div>
      </ChatDropZone>
    </>
  );
}
