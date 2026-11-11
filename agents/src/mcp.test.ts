import { describe, expect, it } from "vitest";
import { listTools, toOutput, toolsKey, unavailablePrompt } from "./mcp";
import { FakeAnastrod } from "./testing/fake-anastrod";

describe("MCP tools", () => {
  it("turns MCP content into the model's", () => {
    expect(
      toOutput({
        content: [
          { type: "text", text: "a" },
          { type: "image", data: "aGk=", mimeType: "image/png" },
          { type: "resource", resource: { uri: "file:///x", text: "body" } },
          { type: "resource_link", uri: "file:///y", name: "y" },
        ],
        is_error: false,
      }),
    ).toEqual([
      { type: "text", text: "a" },
      { type: "image", data: "aGk=", mimeType: "image/png" },
      { type: "text", text: "body" },
      { type: "text", text: '{"type":"resource_link","uri":"file:///y","name":"y"}' },
    ]);
    expect(toOutput({ content: [], structured_content: { n: 1 }, is_error: false })).toEqual([{ type: "text", text: '{"n":1}' }]);
  });

  it("lists the tools of a session's threads once each", async () => {
    const fake = new FakeAnastrod();
    fake.mcpTools = [
      { name: "mcp__b__x", server: "b", tool: "x", input_schema: { type: "object" } },
      { name: "mcp__a__y", server: "a", tool: "y", input_schema: { type: "object" } },
    ];
    fake.mcpUnavailable = (thread) =>
      thread === "t2" ? [{ server: "linear", reason: "linear needs your authorization: connect it in Settings → MCP servers" }] : [];
    const list = await listTools([
      { thread: "t1", cluster: fake.client("t1") },
      { thread: "t2", cluster: fake.client("t2") },
    ]);
    expect(list.tools.map((t) => t.name)).toEqual(["mcp__a__y", "mcp__b__x"]);
    expect([...list.unavailable.keys()]).toEqual(["t2"]);
    expect(toolsKey(list)).not.toEqual(toolsKey({ tools: list.tools, unavailable: new Map() }));
    expect(unavailablePrompt(list.unavailable.get("t1"))).toBeUndefined();
    expect(unavailablePrompt(list.unavailable.get("t2"))).toContain(
      "- linear: linear needs your authorization: connect it in Settings → MCP servers",
    );
  });
});
