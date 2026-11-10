import { useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate } from "@tanstack/react-router";
import { FolderIcon } from "lucide-react";
import { useState } from "react";
import { api, call } from "@/api/client";
import type { Project } from "@/api/types";
import { ChatDropZone, Composer, type Message } from "@/components/chat/composer";
import { useCurrent } from "@/lib/org";

/** No project picked: the current org's projects. */
export function Home() {
  const { org, projects } = useCurrent();
  return (
    <>
      <header className="flex h-(--workspace-topbar-height) shrink-0 items-center border-b px-4">
        <h1 className="text-sm font-medium">{org?.name ?? "Anastro"}</h1>
      </header>
      <div className="flex flex-1 items-center justify-center p-6">
        {projects.length === 0 ? (
          <p className="text-muted-foreground">Create a project on the left (+) to start a thread.</p>
        ) : (
          <div className="w-full max-w-md space-y-3">
            <h2 className="text-center text-lg font-medium">Pick a project to start a thread in</h2>
            <ul className="space-y-1">
              {projects.map((p) => (
                <li key={p.id}>
                  <Link
                    to="/projects/$projectId"
                    params={{ projectId: p.id }}
                    className="flex h-10 items-center gap-2.5 rounded-lg border bg-card px-3 hover:bg-accent"
                  >
                    <FolderIcon className="size-4 text-muted-foreground" />
                    <span className="font-medium">{p.name}</span>
                  </Link>
                </li>
              ))}
            </ul>
          </div>
        )}
      </div>
    </>
  );
}

/** A project with no thread open: start one, like T3 Code's new-thread draft. It has no machines until it makes them (§15.2). */
export function NewThread({ project }: { project: Project }) {
  const qc = useQueryClient();
  const navigate = useNavigate();
  const [model, setModel] = useState<string | null>(null);
  const start = async (m: Message) => {
    const t = await call(
      api.POST("/v1/threads", {
        body: {
          project: project.id,
          title: (m.text.split("\n")[0] || m.attachments[0]?.name || "New thread").slice(0, 80),
          message: m.text,
          ...(m.model ? { model: m.model } : {}),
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
      <ChatDropZone draftKey={`new:${project.id}`}>
        <div className="flex flex-1 flex-col justify-center pb-[12vh]">
          <h2 className="mx-auto mb-6 max-w-(--chat-content-max-width) px-5 text-center text-2xl font-medium tracking-tight">
            What should we build in <span className="text-muted-foreground">{project.name}</span>?
          </h2>
          <Composer
            hero
            draftKey={`new:${project.id}`}
            placeholder="Describe the task. The agent creates machines as it needs them."
            model={model}
            onModel={setModel}
            onSend={start}
          />
        </div>
      </ChatDropZone>
    </>
  );
}
