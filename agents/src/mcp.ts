// Tools from the org's remote MCP servers (§19.9). apid is the MCP client: it
// lists a thread's tools and calls them as the thread's acting-as user, with
// credentials the sidecar never sees. Here each becomes a Pi tool named
// `mcp__<server>__<tool>` with the server's schema, gated like the machine
// tools in supervised threads, and not replayed after a crash. The servers a
// thread can't use now (its user hasn't connected them, say) are named in the
// system prompt, so the agent can tell the user to connect them.
import type { Context, JsonValue } from "@earendil-works/chord";
import { defineExtension, defineTool, section, type Extension, type JsonObject, type ToolExecutionApi } from "@earendil-works/pi-durable";
import type { Cluster } from "./anastrod/client";
import type { components } from "./anastrod/cluster";
import { gate, text, ToolError, unwrap, type ToolDeps } from "./tools";

export type McpTool = components["schemas"]["McpTool"];
export type McpUnavailable = components["schemas"]["McpUnavailable"];
/** A session's MCP tools, and by thread the servers it can't use now. */
export type McpTools = { tools: McpTool[]; unavailable: Map<string, McpUnavailable[]> };
type CallResult = components["schemas"]["McpCallResult"];
type Content = ReturnType<typeof text>["output"];

export const MCP_EXTENSION = "anastro-mcp";

/** How long a session's tool list is kept before asking apid again. */
export const MCP_TOOLS_TTL_MS = 60_000;

/**
 * The tools each of a session's threads can use, as one list: the same server's tools have the same name. And the
 * servers each thread can't use now.
 */
export async function listTools(clusters: { thread: string; cluster: Cluster }[], timeoutMs = 5_000): Promise<McpTools> {
  const lists = await Promise.all(
    clusters.map(async ({ thread, cluster }) => {
      const signal = AbortSignal.timeout(timeoutMs);
      try {
        const res = await cluster.GET("/v1/threads/{id}/mcp/tools", { params: { path: { id: thread } }, signal });
        return { thread, tools: res.data?.tools ?? [], unavailable: res.data?.unavailable ?? [] };
      } catch {
        return { thread, tools: [], unavailable: [] };
      }
    }),
  );
  const byName = new Map<string, McpTool>();
  for (const tool of lists.flatMap((l) => l.tools)) if (!byName.has(tool.name)) byName.set(tool.name, tool);
  const unavailable = new Map(lists.filter((l) => l.unavailable.length > 0).map((l) => [l.thread, l.unavailable]));
  return { tools: [...byName.values()].sort((a, b) => a.name.localeCompare(b.name)), unavailable };
}

/** A key that changes when the tools, or the servers a thread can't use, do. */
export function toolsKey(list: McpTools): string {
  return JSON.stringify([
    list.tools.map((t) => [t.name, t.description ?? null, t.input_schema]),
    [...list.unavailable].sort(([a], [b]) => a.localeCompare(b)),
  ]);
}

/** The system prompt's line on the MCP servers a thread can't use, if any. */
export function unavailablePrompt(unavailable: McpUnavailable[] | undefined): string | undefined {
  if (unavailable === undefined || unavailable.length === 0) return undefined;
  const lines = unavailable.map((u) => `- ${u.server}${u.reason ? `: ${u.reason}` : ""}`);
  return [
    "These MCP servers of the project aren't available to you now, so their tools aren't offered:",
    ...lines,
    "When a task needs one, tell the user to connect it in Settings → MCP servers; you can't connect it yourself.",
  ].join("\n");
}

function summary(tool: McpTool, args: JsonObject): string {
  const shown = JSON.stringify(args);
  return `${tool.server}: ${tool.tool} ${shown.length > 200 ? `${shown.slice(0, 199)}…` : shown}`;
}

/** MCP content blocks as the model's content. */
export function toOutput(result: CallResult): Content {
  const out: NonNullable<Content> = [];
  for (const block of result.content as Record<string, unknown>[]) {
    if (block.type === "text" && typeof block.text === "string") out.push({ type: "text", text: block.text });
    else if (block.type === "image" && typeof block.data === "string" && typeof block.mimeType === "string")
      out.push({ type: "image", data: block.data, mimeType: block.mimeType });
    else if (block.type === "resource" && typeof (block.resource as { text?: unknown })?.text === "string")
      out.push({ type: "text", text: (block.resource as { text: string }).text });
    else out.push({ type: "text", text: JSON.stringify(block) });
  }
  if (out.length === 0 && result.structured_content != null) out.push({ type: "text", text: JSON.stringify(result.structured_content) });
  if (out.length === 0) out.push({ type: "text", text: "(no output)" });
  return out;
}

export function mcpTools({ tools, unavailable }: McpTools, deps: ToolDeps): Extension {
  const defined = tools.map((tool) =>
    defineTool({
      name: tool.name,
      description: `[${tool.server}] ${tool.description ?? tool.title ?? tool.tool}`,
      parameters: tool.input_schema as object,
      execute: async (args: JsonObject, api: ToolExecutionApi, context: Context) => {
        const info = deps.thread(api.conversationId);
        if (info === undefined) return text("this conversation isn't a thread", true);
        try {
          const denied = await gate(deps, info, api, context, {
            tool: tool.name,
            summary: summary(tool, args ?? {}),
            args: args ?? {},
            subject: "",
          });
          if (denied) return denied;
          const r = await unwrap(
            await deps.cluster(info.thread).POST("/v1/threads/{id}/mcp/call", {
              params: { path: { id: info.thread } },
              body: { server: tool.server, tool: tool.tool, arguments: (args ?? {}) as Record<string, never> },
              signal: context.abortSignal,
            }),
          );
          return {
            output: toOutput(r),
            isError: r.is_error,
            details: { server: tool.server, tool: tool.tool, is_error: r.is_error } as JsonValue,
          };
        } catch (error) {
          if (error instanceof ToolError) return text(error.message, true);
          throw error;
        }
      },
    }),
  );
  const servers = section(MCP_EXTENSION, (input) => unavailablePrompt(unavailable.get(deps.thread(input.conversationId)?.thread ?? "")), {
    tag: false,
  });
  return defineExtension({ name: MCP_EXTENSION, tools: defined as never, sections: [servers] });
}
