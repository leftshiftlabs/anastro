// The browser tools (§15.3): every machine has a headless Chromium, which the agent drives through the Chrome
// DevTools Protocol over apid's `/v1/machines/{id}/browser` socket, and which the person watches, and uses too, in
// the web UI's browser panel. The UI opens the panel when the agent calls browser_open. Modeled on T3 Code's
// preview tools: read the page as an accessibility tree with refs, then act on refs.
import type { Context, JsonValue } from "@earendil-works/chord";
import { defineExtension, defineTool, type Extension, type ToolExecutionApi, type ToolExecutionResult } from "@earendil-works/pi-durable";
import { arr, bool, int, obj, oneOf, opt, str } from "@earendil-works/pi-schema";
import type { Cluster } from "./anastrod/client";
import { navigationUrl, UnsafeNavigationError } from "./browser-url";
import { Cdp, CdpError, Page, type Socket } from "./cdp";
import { gate, resolve, text, ToolError, unwrap, type ThreadInfo, type ToolDeps } from "./tools";

export const BROWSER_PROMPT =
  "Every machine has a headless browser (Chromium) that the person can watch, and use, in a browser panel beside " +
  "this chat. Its localhost is the machine's. After you start a dev server, or whenever a page shows your work, " +
  "call browser_open with its port or URL: that opens it in their panel. Read a page with browser_snapshot (its " +
  "accessibility tree, each element with a ref) and act on it with browser_act by ref; a ref lasts until the next " +
  "snapshot or navigation. Ask for the snapshot's image only when how the page looks matters. Start dev servers in " +
  "the background (e.g. `nohup npm run dev > /tmp/dev.log 2>&1 &`) so the bash call returns.";

/** How long a machine's browser connection stays open unused. */
const IDLE_MS = 10 * 60_000;

/** Open an authenticated WebSocket (Bun's and Node's both take headers). */
export function openSocket(url: string, headers: Record<string, string>, timeoutMs = 240_000): Promise<Socket> {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(url, { headers } as never);
    const timer = setTimeout(() => (ws.close(), reject(new Error("the browser didn't answer"))), timeoutMs);
    ws.addEventListener("open", () => (clearTimeout(timer), resolve(ws as unknown as Socket)));
    const failed = () => (clearTimeout(timer), reject(new Error("couldn't open the machine's browser")));
    ws.addEventListener("error", failed);
    ws.addEventListener("close", failed);
  });
}

/** Each thread's connections to its machines' pages, kept while they're used. */
export class Browsers {
  private readonly pages = new Map<string, { page: Promise<Page>; timer?: ReturnType<typeof setTimeout> }>();

  constructor(
    private readonly open: (thread: string, machine: string) => Promise<Socket>,
    private readonly idleMs = IDLE_MS,
  ) {}

  async page(thread: string, machine: string): Promise<Page> {
    const key = `${thread}/${machine}`;
    let entry = this.pages.get(key);
    if (entry) {
      const page = await entry.page.catch(() => undefined);
      if (!page?.alive) {
        this.pages.delete(key);
        entry = undefined;
      }
    }
    if (!entry) {
      const page = this.open(thread, machine).then(async (socket) => {
        const cdp = new Cdp(socket);
        try {
          return await Page.attach(cdp);
        } catch (e) {
          cdp.close();
          throw e;
        }
      });
      entry = { page };
      this.pages.set(key, entry);
      page.catch(() => this.pages.delete(key));
    }
    clearTimeout(entry.timer);
    const e = entry;
    e.timer = setTimeout(() => {
      if (this.pages.get(key) !== e) return;
      this.pages.delete(key);
      void e.page.then((p) => p.cdp.close()).catch(() => undefined);
    }, this.idleMs);
    (e.timer as { unref?: () => void }).unref?.();
    return entry.page;
  }

  closeAll() {
    for (const e of this.pages.values()) {
      clearTimeout(e.timer);
      void e.page.then((p) => p.cdp.close()).catch(() => undefined);
    }
    this.pages.clear();
  }
}

/** A URL from what the agent gave: a port on the machine, a bare host, or a URL. */
export function target(a: { url?: string; port?: number }): string | undefined {
  if (a.port !== undefined) {
    const path = a.url?.startsWith("/") ? a.url : "/";
    return navigationUrl(`http://localhost:${a.port}${path}`);
  }
  const url = a.url?.trim();
  if (!url) return undefined;
  const scheme = url.replace(/[\t\n\r]/g, "").match(/^[a-z][a-z0-9+.-]*:/i);
  const hostWithPort = /^(?:localhost|127(?:\.\d{1,3}){3}|0\.0\.0\.0|\[::1\]|[^\s/:]+\.[^\s/:]+):\d+(?:[/?#]|$)/i.test(url);
  if (scheme && !hostWithPort) return navigationUrl(url);
  if (/^[\\/]/.test(url)) return navigationUrl(url);
  const local = /^(localhost|127(?:\.\d{1,3}){3}|0\.0\.0\.0|\[::1\])(?::\d+|[/?#]|$)/i.test(url);
  return navigationUrl(`${local ? "http" : "https"}://${url}`);
}

const describe = (s: { url: string; title: string }) => (s.title && s.title !== s.url ? `${s.url} ("${s.title}")` : s.url);

const hint = (error: string, url: string) =>
  /ERR_CONNECTION_REFUSED|ERR_EMPTY_RESPONSE/.test(error)
    ? `couldn't load ${url}: ${error}. Is the server running and listening on that port? (Check its log.)`
    : `couldn't load ${url}: ${error}`;

export function browserTools(deps: ToolDeps, browsers: Browsers): Extension {
  const run = <A extends { machine: string }>(
    body: (a: A, page: Page, info: ThreadInfo, api: ToolExecutionApi, context: Context, id: string) => Promise<ToolExecutionResult>,
  ) => {
    return async (args: A, api: ToolExecutionApi, context: Context): Promise<ToolExecutionResult> => {
      const info = deps.thread(api.conversationId);
      if (info === undefined) return text("this conversation isn't a thread", true);
      try {
        const cluster = deps.cluster(info.thread);
        const id = await resolve(cluster, info, args.machine, context);
        const page = await reach(cluster, browsers, info.thread, id, args.machine, context);
        return await body(args, page, info, api, context, id);
      } catch (error) {
        if (error instanceof ToolError || error instanceof CdpError || error instanceof UnsafeNavigationError) return text(error.message, true);
        throw error;
      }
    };
  };

  const machine = str({ description: "machine ID or name" });

  const tools = [
    defineTool({
      name: "browser_open",
      description:
        "Open a page in a machine's browser and show it to the person: it opens in their browser panel beside this " +
        "chat, where they see what you do in it. Give the port of a server on the machine (http://localhost:<port>, " +
        "with url as the path if you like), or a URL. Without either, it shows the page the browser is on.",
      parameters: obj({
        machine,
        port: opt(int({ description: "a port on the machine, e.g. 5173 for Vite", minimum: 1, maximum: 65535 })),
        url: opt(str({ description: "a URL, a bare host such as localhost:3000, or with port a path such as /login" })),
      }),
      execute: run(async (a, page, _info, api, context, id) => {
        const url = target(a);
        await api.details({ machine: id, url: url ?? null }, context);
        if (url !== undefined) {
          const r = await page.navigate(url);
          if (r.error) return text(hint(r.error, url), true);
        }
        const s = await page.status();
        return text(`opened ${describe(s)} in the person's browser panel. Read it with browser_snapshot.`);
      }),
    }),
    defineTool({
      name: "browser_navigate",
      description: "Go to a URL (or a port on the machine) in a machine's browser, or back, forward or reload.",
      parameters: obj({
        machine,
        port: opt(int({ minimum: 1, maximum: 65535 })),
        url: opt(str()),
        action: opt(oneOf(["back", "forward", "reload"] as const)),
      }),
      execute: run(async (a, page) => {
        const url = target(a);
        if (a.action === "back" || a.action === "forward") {
          const r = await page.history(a.action === "back" ? -1 : 1);
          if (!r.moved) return text(`there's no page to go ${a.action} to`, true);
          if (r.error) return text(r.error, true);
        } else if (a.action === "reload") {
          const r = await page.reload();
          if (r.error) return text(r.error, true);
        } else if (url !== undefined) {
          const r = await page.navigate(url);
          if (r.error) return text(hint(r.error, url), true);
        } else {
          return text("give a url, a port or an action", true);
        }
        return text(`at ${describe(await page.status())}`);
      }),
    }),
    defineTool({
      name: "browser_snapshot",
      description:
        "Read the page in a machine's browser: its URL and title, what it logged (console messages, exceptions, " +
        "failed requests) since the last snapshot, and its accessibility tree, each element with a ref for " +
        "browser_act. Set image to see a screenshot too.",
      parameters: obj({ machine, image: opt(bool({ description: "a screenshot too (default false)" })) }),
      replay: "safe",
      execute: run(async (a, page) => {
        const [s, tree] = await Promise.all([page.status(), page.snapshot()]);
        const fresh = page.log.slice(page.logShown);
        page.logShown = page.log.length;
        const lines = [`url: ${s.url}`, `title: ${s.title}`];
        if (page.dialog) lines.push(`the page waits on a ${page.dialog.type} dialog: ${JSON.stringify(page.dialog.message)} (answer it with browser_act)`);
        if (fresh.length) {
          lines.push("logged since the last snapshot:");
          for (const e of fresh.slice(-30)) lines.push(`  ${e.kind === "console" ? e.level : e.kind}: ${e.text}`);
        }
        lines.push("", tree);
        const output: ToolExecutionResult["output"] = [{ type: "text", text: lines.join("\n") }];
        if (a.image) {
          const shot = await page.send<{ data: string }>("Page.captureScreenshot", { format: "jpeg", quality: 75 });
          output.push({ type: "image", data: shot.data, mimeType: "image/jpeg" } as never);
        }
        return { output, isError: false };
      }),
    }),
    defineTool({
      name: "browser_act",
      description:
        "Act on the page in a machine's browser as a person would: click, hover, type into a field, press a key " +
        "(Enter, Escape, ArrowDown, Control+A), choose a <select>'s options, scroll, or answer a dialog the page opened " +
        "(alert, confirm, prompt). Target an element by its ref from browser_snapshot, or a point by x and y (CSS " +
        "pixels in the viewport).",
      parameters: obj({
        machine,
        action: oneOf(["click", "hover", "type", "press", "select", "scroll", "accept_dialog", "dismiss_dialog"] as const),
        ref: opt(str({ description: "an element's ref from the last browser_snapshot, e.g. e12" })),
        x: opt(int()),
        y: opt(int()),
        button: opt(oneOf(["left", "right", "middle"] as const)),
        double: opt(bool({ description: "double-click" })),
        text: opt(str({ description: "for type: what to type; for accept_dialog: a prompt's answer" })),
        clear: opt(bool({ description: "for type: replace what the field holds (default true)" })),
        submit: opt(bool({ description: "for type: press Enter after" })),
        key: opt(str({ description: "for press: a key or chord, e.g. Enter or Meta+K" })),
        values: opt(arr(str(), { description: "for select: the options' values or labels" })),
        delta_x: opt(int({ description: "for scroll, in pixels" })),
        delta_y: opt(int({ description: "for scroll, in pixels; positive scrolls down" })),
      }),
      execute: run(async (a, page) => {
        const point = async () => {
          if (a.ref) return page.center(a.ref);
          if (a.x !== undefined && a.y !== undefined) return { x: a.x, y: a.y };
          throw new ToolError(`${a.action} needs a ref, or x and y`);
        };
        if (a.action === "accept_dialog" || a.action === "dismiss_dialog") {
          if (!page.dialog) return text("no dialog is open", true);
          const accept = a.action === "accept_dialog";
          await page.send("Page.handleJavaScriptDialog", { accept, ...(a.text !== undefined ? { promptText: a.text } : {}) });
          return text(`${accept ? "accepted" : "dismissed"} the ${page.dialog?.type ?? "dialog"}; at ${describe(await page.status())}`);
        }
        if (page.dialog)
          return text(`the page waits on a ${page.dialog.type} dialog (${JSON.stringify(page.dialog.message)}): accept_dialog or dismiss_dialog first`, true);
        const navigated = page.cdp.wait(
          (e) => e.sessionId === page.sessionId && e.method === "Page.frameStartedLoading" && e.params.frameId === page.targetId,
          600,
        );
        let done: string;
        switch (a.action) {
          case "click": {
            const p = await point();
            await page.cursor(p.x, p.y, "move");
            await page.cursor(p.x, p.y, "click");
            await page.click(p.x, p.y, { button: a.button, count: a.double ? 2 : 1 });
            done = `${a.double ? "double-clicked" : "clicked"} ${a.ref ?? `${p.x},${p.y}`}`;
            break;
          }
          case "hover": {
            const p = await point();
            await page.cursor(p.x, p.y, "move");
            await page.hover(p.x, p.y);
            done = `hovered over ${a.ref ?? `${p.x},${p.y}`}`;
            break;
          }
          case "type": {
            if (!a.ref) throw new ToolError("type needs the field's ref");
            if (a.text === undefined) throw new ToolError("type needs text");
            const p = await page.center(a.ref);
            await page.cursor(p.x, p.y, "move");
            await page.type(a.ref, a.text, a.clear ?? true);
            if (a.submit) await page.press("Enter");
            done = `typed into ${a.ref}${a.submit ? " and pressed Enter" : ""}`;
            break;
          }
          case "press": {
            if (!a.key) throw new ToolError("press needs a key");
            if (a.ref) await page.send("DOM.focus", { backendNodeId: page.node(a.ref) });
            await page.press(a.key);
            done = `pressed ${a.key}`;
            break;
          }
          case "select": {
            if (!a.ref || !a.values) throw new ToolError("select needs the <select>'s ref and values");
            const chosen = await page.select(a.ref, a.values);
            done = chosen.length ? `chose ${chosen.join(", ")} in ${a.ref}` : `no option of ${a.ref} matched`;
            break;
          }
          case "scroll": {
            const p = a.ref || a.x !== undefined ? await point() : await viewportCenter(page);
            await page.scroll(p.x, p.y, a.delta_x ?? 0, a.delta_y ?? 0);
            done = `scrolled by ${a.delta_x ?? 0},${a.delta_y ?? 0}`;
            break;
          }
        }
        // A click that follows a link: wait for the page it goes to.
        if (await navigated) {
          await page.cdp.wait((e) => e.sessionId === page.sessionId && e.method === "Page.loadEventFired", 10_000);
        }
        return text(`${done}; at ${describe(await page.status())}`);
      }),
    }),
    defineTool({
      name: "browser_wait_for",
      description: "Wait until the page in a machine's browser shows some text, stops showing it, or its URL has a part.",
      parameters: obj({
        machine,
        text: opt(str()),
        text_gone: opt(str()),
        url_includes: opt(str()),
        timeout_ms: opt(int({ description: "default 10000, at most 60000", minimum: 0, maximum: 60_000 })),
      }),
      replay: "safe",
      execute: run(async (a, page, _info, _api, context) => {
        if (a.text === undefined && a.text_gone === undefined && a.url_includes === undefined)
          return text("give text, text_gone or url_includes", true);
        const check = `(() => {
          const body = document.body ? document.body.innerText : "";
          return ${JSON.stringify(a.text ?? null)} === null || body.includes(${JSON.stringify(a.text ?? "")})
            ? (${JSON.stringify(a.text_gone ?? null)} === null || !body.includes(${JSON.stringify(a.text_gone ?? "")}))
              && location.href.includes(${JSON.stringify(a.url_includes ?? "")})
            : false;
        })()`;
        const deadline = Date.now() + (a.timeout_ms ?? 10_000);
        for (;;) {
          const r = await page.evaluate(check).catch(() => ({ value: false }));
          if (r.value === true) return text(`done; at ${describe(await page.status())}`);
          if (Date.now() > deadline || context.abortSignal?.aborted)
            return text(`still not so after ${a.timeout_ms ?? 10_000}ms; at ${describe(await page.status())}`, true);
          await new Promise((r) => setTimeout(r, 250));
        }
      }),
    }),
    defineTool({
      name: "browser_evaluate",
      description: "Evaluate a JavaScript expression in the page in a machine's browser (awaiting a promise): its value as JSON.",
      parameters: obj({ machine, expression: str() }),
      execute: run(async (a, page, info, api, context, id) => {
        const denied = await gate(deps, info, api, context, {
          tool: "browser_evaluate",
          summary: `${a.machine} browser: ${a.expression.slice(0, 200)}`,
          args: a,
          subject: id,
        });
        if (denied) return denied;
        const r = await page.evaluate(a.expression);
        if (r.error) return text(r.error, true);
        const json = r.value === undefined ? "undefined" : JSON.stringify(r.value as JsonValue, null, 1);
        return text(json.length > 20_000 ? `${json.slice(0, 20_000)}\n[cut at 20 KB]` : json);
      }),
    }),
  ];

  return defineExtension({ name: "anastro-browser", tools: tools as never });
}

async function viewportCenter(page: Page): Promise<{ x: number; y: number }> {
  const m = await page.send<{ cssLayoutViewport: { clientWidth: number; clientHeight: number } }>("Page.getLayoutMetrics");
  return { x: m.cssLayoutViewport.clientWidth / 2, y: m.cssLayoutViewport.clientHeight / 2 };
}

/** The machine's page, saying why not when its browser can't be reached. */
async function reach(cluster: Cluster, browsers: Browsers, thread: string, id: string, name: string, context: Context): Promise<Page> {
  try {
    return await browsers.page(thread, id);
  } catch (error) {
    const m = await unwrap(await cluster.GET("/v1/machines/{id}", { params: { path: { id } }, signal: context.abortSignal })).catch(() => undefined);
    if (m && m.state !== "running") throw new ToolError(`${name} is ${m.state}: run a command on it (bash) to resume it first`);
    throw new ToolError(`couldn't reach ${name}'s browser: ${(error as Error).message}`);
  }
}
