import type { Context } from "@earendil-works/chord";
import type { ToolExecutionApi } from "@earendil-works/pi-durable";
import { expect, test } from "vitest";
import { anastrod } from "./anastrod/client";
import { Browsers } from "./browser";
import { Cdp } from "./cdp";
import { htmlTools, inlineImages, localImages, previewHtml, workspacePath } from "./html";

test("local images are embedded in HTML, CSS and script strings, once per file", async () => {
  const html = `<img src="/workspace/a.png"><script>const image='/workspace/a.png'</script><style>.a{background:url(   a.png  )}.b{background:url(https://x.dev/a.png)}</style>`;
  expect(localImages(html)).toEqual(["/workspace/a.png", "a.png"]);
  const paths: string[] = [];
  const out = await inlineImages(html, async (path) => (paths.push(path), "aGVsbG8="));
  expect(paths).toEqual(["a.png"]);
  expect(out.match(/data:image\/png;base64,aGVsbG8=/g)).toHaveLength(3);
  expect(out).toContain("url(https://x.dev/a.png)");
  for (const path of ["../secret.png", "/etc/secret.png", "/tmp/shot.png", "x/../secret.png", ""]) expect(() => workspacePath(path)).toThrow();
  expect(workspacePath("./images/a.png")).toBe("images/a.png");
  await expect(inlineImages(`<img src="a.png">`.repeat(5), async () => "x".repeat(2 << 20))).rejects.toThrow("8 MiB");
});

test("publishing stores a self-contained document in UI details and keeps HTML out of model output", async () => {
  const calls: string[] = [];
  const cluster = anastrod({ baseUrl: "http://cluster.test", token: async () => "test", fetch: (async (request: Request) => {
    const url = new URL(request.url);
    calls.push(`${request.method} ${url.pathname}`);
    if (url.pathname.endsWith("checkpoint")) return Response.json({ fs_id: "snap-1" });
    expect(url.searchParams.get("fs_id")).toBe("snap-1");
    expect(url.searchParams.get("path")).toBe("shot.png");
    return Response.json({ kind: "file", content: "aGVsbG8=", truncated: false });
  }) as typeof fetch });
  const browsers = new Browsers(async () => { throw new Error("rendering needs no browser"); });
  const tools = htmlTools({ thread: () => ({ thread: "t", project: "p", access: "full" }), cluster: () => cluster, allowRules: async () => [] }, browsers).tools!;
  const api = { conversationId: 1, taskId: "call" } as unknown as ToolExecutionApi;
  const context = { abortSignal: new AbortController().signal } as Context;
  const render = tools.find((t) => t.name === "html_render")!;
  const html = '<select><option>Board</option><option>Layers</option></select><img src="/workspace/shot.png">';
  const result = await render.execute({ html, machine: "00000000-0000-7000-8000-000000000001", title: "Board", height: 500 }, api, context);
  expect(result.isError).not.toBe(true);
  expect(result.details).toEqual({ html_render: { html: html.replace("/workspace/shot.png", "data:image/png;base64,aGVsbG8="), title: "Board", height: 500 } });
  expect(JSON.stringify(result.output)).not.toContain("<select>");
  expect(calls).toEqual(["POST /v1/machines/00000000-0000-7000-8000-000000000001/checkpoint", "GET /v1/machines/00000000-0000-7000-8000-000000000001/files"]);
  expect((await render.execute({ html: '<img src="shot.png">', title: "Missing machine" }, api, context)).isError).toBe(true);
  expect((await render.execute({ html: "x".repeat((256 << 10) + 1), title: "Too big" }, api, context)).isError).toBe(true);
  expect((await render.execute({ html: "<p>Standalone</p>", title: "Standalone" }, api, context)).details).toMatchObject({ html_render: { html: "<p>Standalone</p>" } });
  const image = await tools.find((t) => t.name === "image_show")!.execute({ machine: "00000000-0000-7000-8000-000000000001", path: "shot.png" }, api, context);
  expect(image.output).toContainEqual({ type: "image", data: "aGVsbG8=", mimeType: "image/png" });
});

test("a failed preview disposes its temporary browser context", async () => {
  const calls: string[] = [];
  const cdp = { send: async (method: string) => { calls.push(method); if (method === "Target.createBrowserContext") return { browserContextId: "temp" }; if (method === "Target.createTarget") throw new Error("browser unavailable"); } } as unknown as Cdp;
  await expect(previewHtml(cdp, "<p>Hi</p>", 728)).rejects.toThrow("browser unavailable");
  expect(calls).toEqual(["Target.createBrowserContext", "Target.createTarget", "Target.disposeBrowserContext"]);
});
