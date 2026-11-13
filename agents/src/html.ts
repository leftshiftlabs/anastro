// Inline chat documents, persisted with the tool result so they survive reloads.
import type { Context } from "@earendil-works/chord";
import { defineExtension, defineTool, type Extension, type ToolExecutionApi, type ToolExecutionResult } from "@earendil-works/pi-durable";
import { int, obj, opt, str } from "@earendil-works/pi-schema";
import type { Cluster } from "./anastrod/client";
import { Browsers } from "./browser";
import { CdpError, type Cdp } from "./cdp";
import { headers, resolve, text, ToolError, unwrap, type ToolDeps, type ThreadInfo } from "./tools";

const HTML_LIMIT = 256 << 10;
const DOCUMENT_LIMIT = 8 << 20;
const IMAGE_LIMIT = 4 << 20;
const IMAGE_TYPES: Record<string, string> = { png: "image/png", jpg: "image/jpeg", jpeg: "image/jpeg", gif: "image/gif", webp: "image/webp", svg: "image/svg+xml", avif: "image/avif" };
const LOCAL_IMAGE = /(["'])([^"'<>\n]+\.(?:png|jpe?g|gif|webp|svg|avif))\1|url\(\s*([^\s)'"<>]+\.(?:png|jpe?g|gif|webp|svg|avif))\s*\)/gi;

export const HTML_PROMPT =
  "Use html_preview and html_render for interactive visuals in chat, including image comparisons, dropdowns, tabs, " +
  "charts and diagrams. Write a self-contained HTML document with inline styles and scripts. Preview it first on a " +
  "machine, inspect the screenshot and console, then publish with html_render before your final reply. The person " +
  "sees it inline even with tool output collapsed. Use fluid widths, no outer background, and the theme variables " +
  "--foreground, --background, --muted, --muted-foreground, --card, --border, --primary, --radius, --font-sans and " +
  "--font-mono. Scripts run in an isolated frame without access to Anastro, storage, fetch or WebSocket. HTTPS " +
  "images and script libraries can load. Save local images under /workspace and reference their quoted paths in " +
  "HTML, CSS url(), or JavaScript strings; supply machine to embed those images. Use image_show to inspect and " +
  "show a workspace image on its own. Images and rendered pages are saved with the conversation.";

export function workspacePath(path: string): string {
  const relative = path.replace(/^\/workspace\//, "").replace(/^\.\//, "");
  if (!relative || relative.startsWith("/") || relative.split("/").some((p) => !p || p === ".." || p === "."))
    throw new ToolError("save images under /workspace and use a path relative to it, or /workspace/<path>");
  return relative;
}

export function imageType(path: string): string {
  const mime = IMAGE_TYPES[/\.([a-z]+)$/i.exec(path)?.[1]?.toLowerCase() ?? ""];
  if (!mime) throw new ToolError("use a PNG, JPEG, GIF, WebP, SVG or AVIF image");
  return mime;
}

/** Quoted local image references, including CSS url(/workspace/image.png). */
export function localImages(html: string): string[] {
  const paths = new Set<string>();
  for (const m of html.matchAll(LOCAL_IMAGE)) {
    const path = m[2] ?? m[3]!;
    if (!/^(?:[a-z][a-z\d+.-]*:|\/\/|#)/i.test(path)) paths.add(path);
  }
  if (paths.size > 24) throw new ToolError("embed at most 24 local images in one page");
  return [...paths];
}

export async function inlineImages(html: string, read: (path: string) => Promise<string>): Promise<string> {
  const urls = new Map<string, string>();
  const files = new Map<string, string>();
  let embeddedBytes = Buffer.byteLength(html);
  for (const path of localImages(html)) {
    const relative = workspacePath(path);
    let url = files.get(relative);
    if (!url) {
      url = `data:${imageType(path)};base64,${await read(relative)}`;
      embeddedBytes += url.length;
      if (embeddedBytes > DOCUMENT_LIMIT) throw new ToolError("the page with its embedded images is larger than 8 MiB; resize the images first");
      files.set(relative, url);
    }
    urls.set(path, url);
  }
  let bytes = Buffer.byteLength(html);
  return html.replace(LOCAL_IMAGE, (match, quote: string | undefined, quoted: string | undefined, css: string | undefined) => {
    const url = urls.get(quoted ?? css!);
    if (!url) return match;
    bytes += url.length - match.length;
    if (bytes > DOCUMENT_LIMIT) throw new ToolError("the page with its embedded images is larger than 8 MiB; resize the images first");
    return quote ? `${quote}${url}${quote}` : `url("${url}")`;
  });
}

function validateHtml(html: string) {
  if (!html.trim()) throw new ToolError("give a non-empty HTML document");
  if (Buffer.byteLength(html) > HTML_LIMIT) throw new ToolError("HTML is limited to 256 KiB before images are embedded");
}

async function snapshot(cluster: Cluster, id: string, info: ThreadInfo, api: ToolExecutionApi, context: Context) {
  return unwrap(await cluster.POST("/v1/machines/{id}/checkpoint", { params: { path: { id } }, headers: headers(info, api), signal: context.abortSignal }));
}

async function readImage(cluster: Cluster, id: string, fsId: string, path: string, context: Context): Promise<string> {
  const file = await unwrap(await cluster.GET("/v1/machines/{id}/files", {
    params: { path: { id }, query: { fs_id: fsId, path: workspacePath(path), limit: IMAGE_LIMIT } }, signal: context.abortSignal,
  }));
  if (file.kind !== "file" || file.truncated || !file.content) throw new ToolError(`${path} is not a complete image under 4 MiB`);
  return file.content;
}

/** Preview in a temporary browser context, leaving the person's Browser tab untouched. */
export async function previewHtml(cdp: Cdp, html: string, width: number) {
  const { browserContextId } = await cdp.send<{ browserContextId: string }>("Target.createBrowserContext", { disposeOnDetach: true });
  const logs: string[] = [];
  let off = () => {};
  try {
    const { targetId } = await cdp.send<{ targetId: string }>("Target.createTarget", { url: "about:blank", browserContextId });
    const { sessionId } = await cdp.send<{ sessionId: string }>("Target.attachToTarget", { targetId, flatten: true });
    const send = <T = Record<string, unknown>>(method: string, params: object = {}) => cdp.send<T>(method, params, sessionId);
    off = cdp.on((e) => {
      if (e.sessionId !== sessionId || logs.length >= 50) return;
      if (e.method === "Runtime.consoleAPICalled") logs.push(`${e.params.type}: ${(e.params.args as { value?: unknown; description?: string }[]).map((a) => String(a.value ?? a.description ?? "")).join(" ").slice(0, 2000)}`);
      if (e.method === "Runtime.exceptionThrown") logs.push(`error: ${JSON.stringify(e.params.exceptionDetails).slice(0, 4000)}`);
    });
    await send("Page.enable");
    await send("Runtime.enable");
    await send("Emulation.setDeviceMetricsOverride", { width, height: 600, deviceScaleFactor: 1, mobile: false });
    const loaded = cdp.wait((e) => e.sessionId === sessionId && e.method === "Page.loadEventFired", 10_000);
    const base = `<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline' https:; style-src 'unsafe-inline' https:; img-src data: https:; font-src data: https:; connect-src 'none'; base-uri 'none'; form-action 'none'; frame-src 'none'; object-src 'none'"><style>:root{--background:#141414;--foreground:#eee;--muted:#242424;--muted-foreground:#aaa;--card:#1c1c1c;--border:#383838;--primary:#a78bfa;--radius:12px;--font-sans:system-ui,sans-serif;--font-mono:monospace;color:var(--foreground);font:14px var(--font-sans);color-scheme:dark}html,body{margin:0;background:transparent}body{display:flow-root}*{box-sizing:border-box}</style>`;
    const document = `<!doctype html><html><head><meta charset="utf-8">${base}</head><body>${html}</body></html>`;
    await send("Page.navigate", { url: `data:text/html;base64,${Buffer.from(document).toString("base64")}` });
    const complete = await loaded;
    const measured = await send<{ result: { value: number } }>("Runtime.evaluate", { expression: "document.fonts.ready.then(() => Math.ceil(document.body.getBoundingClientRect().height))", awaitPromise: true, returnByValue: true });
    const contentHeight = Math.max(80, measured.result.value);
    await send("Emulation.setDeviceMetricsOverride", { width, height: Math.min(2000, Math.max(80, contentHeight)), deviceScaleFactor: 1, mobile: false });
    const shot = await send<{ data: string }>("Page.captureScreenshot", { format: "png" });
    return { data: shot.data, contentHeight, logs, loading: !complete };
  } finally {
    off();
    await cdp.send("Target.disposeBrowserContext", { browserContextId }).catch(() => undefined);
  }
}

export function htmlTools(deps: ToolDeps, browsers: Browsers): Extension {
  type Args = { html?: string; machine?: string; title?: string; height?: number; width?: number; path?: string };
  const run = (kind: "render" | "preview" | "image") => async (a: Args, api: ToolExecutionApi, context: Context): Promise<ToolExecutionResult> => {
    const info = deps.thread(api.conversationId);
    if (!info) return text("this conversation isn't a thread", true);
    try {
      const cluster = deps.cluster(info.thread);
      if (kind !== "image") validateHtml(a.html ?? "");
      const paths = kind === "image" ? [a.path!] : localImages(a.html!);
      if (kind === "image" && !["image/png", "image/jpeg", "image/gif", "image/webp"].includes(imageType(a.path!))) throw new ToolError("image_show needs a PNG, JPEG, GIF or WebP; SVG and AVIF can be embedded in html_render");
      if ((paths.length || kind === "preview") && !a.machine) throw new ToolError("give the machine holding the images or running the preview browser");
      const id = a.machine ? await resolve(cluster, info, a.machine, context) : undefined;
      const snap = paths.length ? await snapshot(cluster, id!, info, api, context) : undefined;
      if (kind === "image") {
        const mimeType = imageType(a.path!);
        const data = await readImage(cluster, id!, snap!.fs_id, a.path!, context);
        return { output: [{ type: "text", text: `Image: ${a.path}` }, { type: "image", data, mimeType } as never], details: { image_show: { name: a.path! } } };
      }
      const html = await inlineImages(a.html!, (path) => readImage(cluster, id!, snap!.fs_id, path, context));
      if (kind === "render") return { ...text(`Displayed ${a.title ?? "Visualization"} inline in the chat. The person can interact with it; do not repeat its contents in your final reply.`), details: { html_render: { html, title: a.title ?? "Visualization", height: a.height ?? 480 } } };
      const page = await browsers.page(info.thread, id!);
      const preview = await previewHtml(page.cdp, html, a.width ?? 728);
      return { output: [{ type: "text", text: JSON.stringify({ contentHeight: preview.contentHeight, console: preview.logs, loading: preview.loading }) }, { type: "image", data: preview.data, mimeType: "image/png" } as never] };
    } catch (e) {
      if (e instanceof ToolError || e instanceof CdpError) return text(e.message, true);
      throw e;
    }
  };
  const machine = opt(str({ description: "machine ID or name; required for local images and previews" }));
  return defineExtension({ name: "anastro-html", tools: [
    defineTool({ name: "html_render", description: "Publish a self-contained interactive HTML page inline in the chat. Preview first with html_preview. Local workspace image paths are embedded when machine is supplied. The saved page runs in an isolated frame supporting scripts, dropdowns and tabs.", parameters: obj({ html: str(), title: str(), height: opt(int({ minimum: 80, maximum: 2000 })), machine }), execute: run("render") }),
    defineTool({ name: "html_preview", description: "Check a self-contained HTML page in a machine's temporary browser context. Returns a screenshot, contentHeight and console output. Does not navigate the person's Browser tab. Publish the finished page with html_render.", parameters: obj({ html: str(), machine: str(), width: opt(int({ minimum: 320, maximum: 1920 })) }), replay: "safe", execute: run("preview") }),
    defineTool({ name: "image_show", description: "Read and show a PNG, JPEG, GIF or WebP from a machine's workspace, up to 4 MiB. Returns the image for you to inspect and displays it inline for the person. Use a relative path or /workspace/<path>.", parameters: obj({ machine: str(), path: str() }), execute: run("image") }),
  ] as never });
}
