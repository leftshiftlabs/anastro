/** The server and tool of an MCP tool's name, `mcp__<server>__<tool>` (§19.9). */
export function mcpTool(name: string): { server: string; tool: string } | undefined {
  const m = /^mcp__([a-z0-9-]+)__(.+)$/.exec(name);
  return m ? { server: m[1], tool: m[2] } : undefined;
}
