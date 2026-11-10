import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate } from "@tanstack/react-router";
import { api, call } from "@/api/client";
import type { Project } from "@/api/types";
import { Composer } from "@/components/composer";
import { notify } from "@/components/notices";
import { useCurrent } from "@/lib/org";

/** No project picked: the current org's projects. */
export function Home() {
  const { org, projects } = useCurrent();
  return (
    <>
      <header className="flex h-11 items-center border-b px-4">
        <h1 className="font-medium">{org?.name ?? "Anastro"}</h1>
      </header>
      <div className="flex flex-1 items-center justify-center text-muted-foreground">
        {projects.length === 0 ? (
          <p>Create a project on the left to start a thread.</p>
        ) : (
          <div className="space-y-2 text-center">
            <p>Pick a project to start a thread in:</p>
            <ul className="flex flex-wrap justify-center gap-2">
              {projects.map((p) => (
                <li key={p.id}>
                  <Link
                    to="/projects/$projectId"
                    params={{ projectId: p.id }}
                    className="rounded-md border px-3 py-1 text-foreground hover:bg-accent"
                  >
                    {p.name}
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

/** A project with no thread open: start one. It has no machines until it makes them (§15.2). */
export function NewThread({ project }: { project: Project }) {
  const qc = useQueryClient();
  const navigate = useNavigate();
  const create = useMutation({
    mutationFn: (message: string) =>
      call(
        api.POST("/v1/threads", {
          body: { project: project.id, title: message.split("\n")[0].slice(0, 80), message },
        }),
      ),
    onSuccess: (t) => {
      void qc.invalidateQueries({ queryKey: ["threads"] });
      void navigate({
        to: "/projects/$projectId/threads/$threadId",
        params: { projectId: project.id, threadId: t.thread.id },
      });
    },
    onError: (e) => notify(`Starting a thread: ${e.message}`),
  });
  return (
    <>
      <header className="flex h-11 items-center border-b px-4">
        <h1 className="font-medium">
          New thread <span className="ml-1 font-normal text-muted-foreground">in {project.name}</span>
        </h1>
      </header>
      <div className="flex flex-1 items-center justify-center text-muted-foreground">
        Start a thread below. It gets machines when the agent, or you, creates or attaches them.
      </div>
      <Composer
        draftKey={`new:${project.id}`}
        placeholder="What should the agent do?"
        disabled={create.isPending}
        onSend={(m) => create.mutateAsync(m)}
      />
    </>
  );
}
