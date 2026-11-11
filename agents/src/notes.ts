// A project's shared notes (§15.3): its people's notes, which the agent
// reads only when one of them has let the project's agents read them (the
// Notes tab's switch; off by default). apid says so when they're off.
import type { Context } from "@earendil-works/chord";
import { defineExtension, defineTool, type Extension, type ToolExecutionApi } from "@earendil-works/pi-durable";
import { obj } from "@earendil-works/pi-schema";
import { text, type ToolDeps } from "./tools";

export function notesTools(deps: ToolDeps): Extension {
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
  return defineExtension({ name: "anastro-notes", tools: tools as never });
}
