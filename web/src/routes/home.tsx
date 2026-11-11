import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useState } from "react";
import { api, call } from "@/api/client";
import { threadDefaultsQuery } from "@/api/queries";
import type { Project } from "@/api/types";
import { type Access, AccessPicker } from "@/components/chat/access-picker";
import { ChatDropZone, Composer, type Message } from "@/components/chat/composer";
import { InteractionModeToggle } from "@/components/chat/plan";
import type { InteractionMode } from "@/lib/plans";
import { InlineButton } from "@/components/ui/button";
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
import { useCurrent } from "@/lib/org";
import { useUi } from "@/lib/store";
import type { Traits } from "@/lib/traits";

/** No thread open: T3 Code's NoActiveThreadState. */
export function Home() {
  const { projects } = useCurrent();
  return (
    <>
      <header className="flex h-(--workspace-topbar-height) shrink-0 items-center border-b px-4">
        <span className="text-sm font-medium text-foreground md:text-muted-foreground/60">No active thread</span>
      </header>
      <Empty className="flex-1">
        <div className="w-full max-w-lg px-8 py-12">
          <EmptyHeader className="max-w-none">
            {projects.length === 0 ? (
              <>
                <EmptyTitle>Add a project to start</EmptyTitle>
                <EmptyDescription>Create a project on the left (+) to start a thread.</EmptyDescription>
              </>
            ) : (
              <>
                <EmptyTitle>Pick a thread to continue</EmptyTitle>
                <EmptyDescription>Select an existing thread or create a new one to get started.</EmptyDescription>
              </>
            )}
          </EmptyHeader>
        </div>
      </Empty>
    </>
  );
}

const draftKey = (project: string) => `new:${project}`;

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
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const filter = useComboboxFilter();
  const items = projects.map((p) => ({ value: p.id, label: p.name }));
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
      value={items.find((i) => i.value === project.id) ?? null}
      onValueChange={(item) => {
        if (!item) return;
        setOpen(false);
        if (item.value === project.id) return;
        moveDraft(project.id, item.value);
        void navigate({ to: "/projects/$projectId", params: { projectId: item.value } });
      }}
    >
      <Tooltip>
        <TooltipTrigger
          render={<ComboboxTrigger render={<InlineButton tone="picker" />} aria-label={`Project: ${project.name}`} className="pointer-events-auto max-w-64 align-baseline" />}
        >
          <span className="min-w-0 truncate">{project.name}</span>
        </TooltipTrigger>
        <TooltipPopup side="top">{project.name}</TooltipPopup>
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
  const [model, setModel] = useState<string | null>(null);
  const [traits, setTraits] = useState<Traits>({ effort: null, fast: false });
  // Until you pick one, the cluster's default, which a new thread gets without asking.
  const defaults = useQuery(threadDefaultsQuery);
  const [access, setAccess] = useState<Access | null>(null);
  const [mode, setMode] = useState<InteractionMode>("build");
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
          interaction_mode: mode,
          ...(m.attachments.length ? { attachments: m.attachments.map(({ name, media_type, data }) => ({ name, media_type, data })) } : {}),
        },
      }),
    );
    void qc.invalidateQueries({ queryKey: ["threads"] });
    await navigate({ to: "/projects/$projectId/threads/$threadId", params: { projectId: project.id, threadId: t.thread.id } });
  };
  return (
    <>
      <header className="flex h-(--workspace-topbar-height) shrink-0 items-center border-b px-4">
        <h1 className="text-sm font-medium">
          New thread <span className="ml-1 font-normal text-muted-foreground">in {project.name}</span>
        </h1>
      </header>
      <ChatDropZone draftKey={draftKey(project.id)}>
        <div className="flex flex-1 flex-col justify-center pb-[12vh]">
          <h2
            aria-label={`What should we build in ${project.name}?`}
            className="mx-auto mb-6 w-full max-w-(--chat-content-max-width) px-5 text-center text-2xl font-normal tracking-tight text-foreground sm:text-3xl"
          >
            What should we build in <ProjectPicker project={project} />?
          </h2>
          <Composer
            hero
            draftKey={draftKey(project.id)}
            placeholder="Describe the task. The agent creates machines as it needs them."
            model={model}
            onModel={setModel}
            traits={traits}
            onTraits={setTraits}
            onSend={start}
            footer={
              <>
                <InteractionModeToggle mode={mode} onMode={setMode} />
                <AccessPicker access={access ?? defaults.data?.access ?? "supervised"} onAccess={setAccess} />
              </>
            }
            mentions={{ project: project.id }}
            interactionMode={mode}
            onInteractionMode={setMode}
          />
        </div>
      </ChatDropZone>
    </>
  );
}
