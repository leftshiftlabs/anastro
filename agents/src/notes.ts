// A project's shared notes (§15.3): its people's notes, which the agent
// reads only when one of them has let the project's agents read them (the
// Notes tab's switch; off by default). apid says so when they're off.
import type { Context } from "@earendil-works/chord";
import { defineExtension, defineTool, section, type Extension, type ToolExecutionApi } from "@earendil-works/pi-durable";
import { obj } from "@earendil-works/pi-schema";
import { text, type ToolDeps } from "./tools";

/** Whether a project's agents may read its notes, and whether there are any; undefined until known. */
export type NotesState = "off" | "empty" | "some";

/** The prompt's line on notes there's no point reading; none when there are some, or it isn't known. */
export function notesPrompt(state: NotesState | undefined): string | undefined {
  if (state === "off") return "The project's shared notes are off for agents, so don't call project_notes: a person can turn them on in the Notes tab.";
  if (state === "empty") return "The project's shared notes are empty, so there's no need to call project_notes.";
  return undefined;
}

/** What the notes are for a thread's project, as its token reads them; undefined when apid didn't say. */
export async function notesState(deps: ToolDeps, thread: string, project: string, timeoutMs = 5_000): Promise<NotesState | undefined> {
  try {
    const res = await deps.cluster(thread).GET("/v1/projects/{project}/notes", {
      params: { path: { project } },
      signal: AbortSignal.timeout(timeoutMs),
    });
    if (res.response.status === 403) return "off";
    if (res.data === undefined) return undefined;
    return res.data.text.trim() ? "some" : "empty";
  } catch {
    return undefined;
  }
}

/** The notes tool, and a prompt line from `state(project)`, kept current by the host. */
export function notesTools(deps: ToolDeps, state: (project: string) => NotesState | undefined = () => undefined): Extension {
  const tools = [
    defineTool({
      name: "project_notes",
      description:
        "Read the project's shared notes (what its people keep in the Notes tab: plans, decisions, checklists), as " +
        "Markdown. Only when the project lets agents read them; they may change as people edit them.",
      parameters: obj({}),
      replay: "safe",
      execute: async (_a: Record<string, never>, api: ToolExecutionApi, context: Context) => {
        const info = deps.thread(api.conversationId);
        if (info === undefined) return text("this conversation isn't a thread", true);
        const res = await deps.cluster(info.thread).GET("/v1/projects/{project}/notes", {
          params: { path: { project: info.project } },
          signal: context.abortSignal,
        });
        if (res.response.status === 403) return text("The project's notes are off for agents: a person can turn them on in the Notes tab.", true);
        if (res.error !== undefined || res.data === undefined) return text(`reading the notes: ${res.response.status} ${res.response.statusText}`, true);
        const notes = res.data.text.trim();
        const by = res.data.updated_by ? `, last edited by ${res.data.updated_by}` : "";
        return text(notes ? `The project's notes${by}:\n\n${notes}` : "The project's notes are empty.");
      },
    }),
  ];
  const prompt = section("anastro-notes", (input) => {
    const project = deps.thread(input.conversationId)?.project;
    return project === undefined ? undefined : notesPrompt(state(project));
  }, { tag: false });
  return defineExtension({ name: "anastro-notes", tools: tools as never, sections: [prompt] });
}
