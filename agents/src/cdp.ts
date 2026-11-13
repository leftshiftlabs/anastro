// A Chrome DevTools Protocol client for a machine's browser (§15.3), over apid's
// `/v1/machines/{id}/browser` socket, and what the browser tools do with it: read
// the page as an accessibility tree with refs, and click, type and scroll as a
// person would (real input events, at the element's center).

import { isNavigationUrl, navigationUrl } from "./browser-url";

/** The part of a WebSocket the client uses: a fake in tests. */
export type Socket = {
  send(data: string): void;
  close(): void;
  addEventListener(type: "message", fn: (e: { data: unknown }) => void): void;
  addEventListener(type: "close" | "error", fn: () => void): void;
};

export type CdpEvent = { method: string; params: Record<string, unknown>; sessionId?: string };

export class CdpError extends Error {}

type Pending = { resolve(v: unknown): void; reject(e: Error): void; timer: ReturnType<typeof setTimeout> };

export class Cdp {
  private nextId = 1;
  private readonly pending = new Map<number, Pending>();
  private readonly listeners = new Set<(e: CdpEvent) => void>();
  closed = false;

  constructor(private readonly socket: Socket) {
    socket.addEventListener("message", (e) => this.receive(String(e.data)));
    const gone = () => this.gone();
    socket.addEventListener("close", gone);
    socket.addEventListener("error", gone);
  }

  send<T = Record<string, unknown>>(method: string, params: object = {}, sessionId?: string, timeoutMs = 30_000): Promise<T> {
    if (this.closed) return Promise.reject(new CdpError("the browser's connection closed"));
    const id = this.nextId++;
    return new Promise<T>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new CdpError(`${method} got no answer in ${Math.round(timeoutMs / 1000)}s`));
      }, timeoutMs);
      this.pending.set(id, { resolve: resolve as (v: unknown) => void, reject, timer });
      this.socket.send(JSON.stringify({ id, method, params, ...(sessionId ? { sessionId } : {}) }));
    });
  }

  on(fn: (e: CdpEvent) => void): () => void {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  }

  /** The next event `match` takes, or `undefined` after `timeoutMs`. */
  wait(match: (e: CdpEvent) => boolean, timeoutMs: number): Promise<CdpEvent | undefined> {
    return new Promise((resolve) => {
      const timer = setTimeout(() => (off(), resolve(undefined)), timeoutMs);
      const off = this.on((e) => {
        if (!match(e)) return;
        clearTimeout(timer);
        off();
        resolve(e);
      });
    });
  }

  close() {
    this.socket.close();
    this.gone();
  }

  private receive(data: string) {
    let msg: { id?: number; result?: unknown; error?: { message: string }; method?: string; params?: Record<string, unknown>; sessionId?: string };
    try {
      msg = JSON.parse(data);
    } catch {
      return;
    }
    if (msg.id !== undefined) {
      const p = this.pending.get(msg.id);
      if (!p) return;
      this.pending.delete(msg.id);
      clearTimeout(p.timer);
      if (msg.error) p.reject(new CdpError(msg.error.message));
      else p.resolve(msg.result ?? {});
    } else if (msg.method) {
      const e: CdpEvent = { method: msg.method, params: msg.params ?? {}, ...(msg.sessionId ? { sessionId: msg.sessionId } : {}) };
      for (const fn of [...this.listeners]) fn(e);
    }
  }

  private gone() {
    if (this.closed) return;
    this.closed = true;
    for (const p of this.pending.values()) {
      clearTimeout(p.timer);
      p.reject(new CdpError("the browser's connection closed"));
    }
    this.pending.clear();
    for (const fn of [...this.listeners]) fn({ method: "anastro.closed", params: {} });
  }
}

/** A console message, uncaught exception or failed request the page had. */
export type LogEntry = { kind: "console" | "exception" | "network"; level: string; text: string };

const MAX_LOG = 100;

/**
 * The machine's page, as the agent's tools see it: the first page target (one is made if there's none), attached
 * with its own session. It keeps what the page logged, and the refs of its last snapshot.
 */
export class Page {
  readonly log: LogEntry[] = [];
  /** Entries of `log` the last snapshot showed. */
  logShown = 0;
  /** The last snapshot's refs, to backend DOM node IDs; cleared when the page navigates. */
  refs = new Map<string, number>();
  /** A dialog the page waits on (alert, confirm, prompt, beforeunload). */
  dialog?: { type: string; message: string };
  private gone = false;
  /** Page targets whose top-level and child-frame navigations this connection guards. */
  private readonly guarded = new Map<string, string>();
  private readonly blockedWaiters = new Map<string, Set<() => void>>();

  private constructor(
    readonly cdp: Cdp,
    readonly sessionId: string,
    readonly targetId: string,
  ) {
    cdp.on((e) => {
      if (e.method === "Target.attachedToTarget") void this.guardAttachedTarget(e.params).catch(() => undefined);
      if (e.sessionId && e.method === "Fetch.requestPaused") void this.guardRequest(e.sessionId, e.params).catch(() => undefined);
      if (e.sessionId && e.method === "Page.frameRequestedNavigation") this.guardRequestedNavigation(e.sessionId, e.params);
      if (e.method === "Target.detachedFromTarget") {
        this.guarded.delete(String(e.params.sessionId));
        this.blockedWaiters.delete(String(e.params.sessionId));
      }
      if (e.method === "Target.targetDestroyed") {
        for (const [guardedSession, guardedTarget] of this.guarded) {
          if (guardedTarget === e.params.targetId) {
            this.guarded.delete(guardedSession);
            this.blockedWaiters.delete(guardedSession);
          }
        }
      }
      if (e.method === "anastro.closed") this.gone = true;
      if (e.method === "Target.detachedFromTarget" && e.params.sessionId === sessionId) this.gone = true;
      if (e.method === "Target.targetDestroyed" && e.params.targetId === targetId) this.gone = true;
      if (e.sessionId !== sessionId) return;
      if (e.method === "Page.frameNavigated" && !(e.params.frame as { parentId?: string }).parentId) this.refs.clear();
      else if (e.method === "Page.javascriptDialogOpening") this.dialog = { type: String(e.params.type), message: String(e.params.message) };
      else if (e.method === "Page.javascriptDialogClosed") this.dialog = undefined;
      else if (e.method === "Runtime.consoleAPICalled") this.push("console", String(e.params.type), consoleText(e.params));
      else if (e.method === "Runtime.exceptionThrown") this.push("exception", "error", exceptionText(e.params));
      else if (e.method === "Network.loadingFailed" && !e.params.canceled)
        this.push("network", "error", `${String(e.params.errorText)} ${this.requests.get(String(e.params.requestId)) ?? ""}`.trim());
      else if (e.method === "Network.requestWillBeSent")
        this.requests.set(String(e.params.requestId), String((e.params.request as { url: string }).url));
      else if (e.method === "Network.responseReceived") {
        const r = e.params.response as { status: number; url: string };
        if (r.status >= 400) this.push("network", "error", `${r.status} ${r.url}`);
        this.requests.delete(String(e.params.requestId));
      }
    });
  }

  private readonly requests = new Map<string, string>();

  get alive() {
    return !this.gone && !this.cdp.closed;
  }

  static async attach(cdp: Cdp): Promise<Page> {
    await cdp.send("Target.setDiscoverTargets", { discover: true });
    const { targetInfos } = await cdp.send<{ targetInfos: { targetId: string; type: string; url: string }[] }>("Target.getTargets");
    const pages = targetInfos.filter((t) => t.type === "page" && !t.url.startsWith("devtools://"));
    for (const target of pages) {
      if (!isNavigationUrl(target.url, true)) await cdp.send("Target.closeTarget", { targetId: target.targetId });
    }
    let targetId = pages.find((t) => isNavigationUrl(t.url, true))?.targetId;
    targetId ??= (await cdp.send<{ targetId: string }>("Target.createTarget", { url: "about:blank" })).targetId;
    const { sessionId } = await cdp.send<{ sessionId: string }>("Target.attachToTarget", { targetId, flatten: true });
    const page = new Page(cdp, sessionId, targetId);
    page.guarded.set(sessionId, targetId);
    await Promise.all([
      page.send("Page.enable"),
      page.send("Runtime.enable"),
      page.send("Network.enable", { maxTotalBufferSize: 0, maxResourceBufferSize: 0 }),
      page.send("Page.setLifecycleEventsEnabled", { enabled: true }),
      page.enableNavigationGuard(sessionId),
    ]);
    await cdp.send("Target.setAutoAttach", {
      autoAttach: true,
      waitForDebuggerOnStart: true,
      flatten: true,
      filter: [{ type: "page", exclude: false }],
    });
    return page;
  }

  send<T = Record<string, unknown>>(method: string, params: object = {}, timeoutMs?: number) {
    return this.cdp.send<T>(method, params, this.sessionId, timeoutMs);
  }

  private push(kind: LogEntry["kind"], level: string, text: string) {
    this.log.push({ kind, level, text: text.slice(0, 2000) });
    if (this.log.length > MAX_LOG) {
      const over = this.log.length - MAX_LOG;
      this.log.splice(0, over);
      this.logShown = Math.max(0, this.logShown - over);
    }
  }

  /** The page's URL and title. */
  async status(): Promise<{ url: string; title: string }> {
    const { targetInfo } = await this.cdp.send<{ targetInfo: { url: string; title: string } }>("Target.getTargetInfo", {
      targetId: this.targetId,
    });
    return { url: targetInfo.url, title: targetInfo.title };
  }

  /** Navigate and wait for the page to load (up to `timeoutMs`); the network error if it couldn't. */
  async navigate(url: string, timeoutMs = 15_000): Promise<{ error?: string; loading?: boolean }> {
    url = navigationUrl(url);
    const finished = this.navigationFinished(timeoutMs);
    const r = await this.send<{ errorText?: string; loaderId?: string }>("Page.navigate", { url });
    if (r.errorText) {
      finished.cancel();
      return { error: r.errorText === "net::ERR_BLOCKED_BY_CLIENT" ? "blocked an unsafe server redirect" : r.errorText };
    }
    // A navigation within the document (a fragment) loads nothing.
    if (!r.loaderId) {
      finished.cancel();
      return {};
    }
    const done = await finished.wait;
    return done === "loaded" ? {} : done === "blocked" ? { error: "blocked an unsafe server redirect" } : { loading: true };
  }

  async history(step: -1 | 1, timeoutMs = 15_000): Promise<{ moved: boolean; error?: string; loading?: boolean }> {
    const h = await this.send<{ currentIndex: number; entries: { id: number; url: string }[] }>("Page.getNavigationHistory");
    const entry = h.entries[h.currentIndex + step];
    if (!entry) return { moved: false };
    navigationUrl(entry.url);
    const finished = this.navigationFinished(timeoutMs);
    await this.send("Page.navigateToHistoryEntry", { entryId: entry.id });
    const done = await finished.wait;
    return { moved: true, ...(done === "loaded" ? {} : done === "blocked" ? { error: "blocked an unsafe server redirect" } : { loading: true }) };
  }

  async reload(timeoutMs = 15_000): Promise<{ error?: string; loading?: boolean }> {
    navigationUrl((await this.status()).url);
    const finished = this.navigationFinished(timeoutMs);
    await this.send("Page.reload");
    const done = await finished.wait;
    return done === "loaded" ? {} : done === "blocked" ? { error: "blocked an unsafe server redirect" } : { loading: true };
  }

  private navigationFinished(timeoutMs: number): { wait: Promise<"loaded" | "blocked" | "timeout">; cancel(): void } {
    let cancel: () => void = () => undefined;
    const wait = new Promise<"loaded" | "blocked" | "timeout">((resolve) => {
      let done = false;
      const finish = (result: "loaded" | "blocked" | "timeout") => {
        if (done) return;
        done = true;
        clearTimeout(timer);
        off();
        blocked.delete(block);
        if (!blocked.size) this.blockedWaiters.delete(this.sessionId);
        resolve(result);
      };
      const off = this.cdp.on((event) => {
        if (event.sessionId === this.sessionId && event.method === "Page.loadEventFired") finish("loaded");
      });
      const blocked = this.blockedWaiters.get(this.sessionId) ?? new Set<() => void>();
      this.blockedWaiters.set(this.sessionId, blocked);
      const block = () => finish("blocked");
      blocked.add(block);
      const timer = setTimeout(() => finish("timeout"), timeoutMs);
      cancel = () => finish("timeout");
    });
    return { wait, cancel: () => cancel() };
  }

  private async enableNavigationGuard(sessionId: string): Promise<void> {
    await Promise.all([
      this.cdp.send(
        "Fetch.enable",
        {
          patterns: [
            { urlPattern: "*", resourceType: "Document", requestStage: "Request" },
            { urlPattern: "*", resourceType: "Document", requestStage: "Response" },
          ],
        },
        sessionId,
      ),
      this.cdp.send("Page.addScriptToEvaluateOnNewDocument", { source: SAFE_WINDOW_OPEN }, sessionId),
    ]);
    await this.cdp.send("Runtime.evaluate", { expression: SAFE_WINDOW_OPEN }, sessionId);
  }

  /** Guard a popup before Chromium lets its renderer run. */
  private async guardAttachedTarget(params: Record<string, unknown>): Promise<void> {
    const sessionId = String(params.sessionId);
    const info = params.targetInfo as { targetId: string; type: string; url: string };
    if (info.type !== "page" || this.guarded.has(sessionId)) return;
    if (info.url && !isNavigationUrl(info.url, true)) {
      await this.cdp.send("Target.closeTarget", { targetId: info.targetId });
      return;
    }
    this.guarded.set(sessionId, info.targetId);
    try {
      await Promise.all([this.cdp.send("Page.enable", {}, sessionId), this.enableNavigationGuard(sessionId)]);
      await this.cdp.send("Runtime.runIfWaitingForDebugger", {}, sessionId);
    } catch (error) {
      this.guarded.delete(sessionId);
      await this.cdp.send("Target.closeTarget", { targetId: info.targetId }).catch(() => undefined);
      throw error;
    }
  }

  /** Fail direct document loads and the target of each redirect before Chromium follows it. */
  private async guardRequest(sessionId: string, params: Record<string, unknown>): Promise<void> {
    if (!this.guarded.has(sessionId)) return;
    const requestId = String(params.requestId);
    const request = params.request as { url: string };
    let url = request.url;
    const status = Number(params.responseStatusCode ?? 0);
    if (status >= 300 && status < 400) {
      const headers = (params.responseHeaders ?? []) as { name: string; value: string }[];
      const location = headers.find((h) => h.name.toLowerCase() === "location")?.value;
      if (location !== undefined) {
        try {
          url = new URL(location, request.url).href;
        } catch {
          this.navigationBlocked(sessionId);
          await this.cdp.send("Fetch.failRequest", { requestId, errorReason: "BlockedByClient" }, sessionId).catch(() => undefined);
          return;
        }
      }
    }
    const method = isNavigationUrl(url) ? "Fetch.continueRequest" : "Fetch.failRequest";
    const args = method === "Fetch.continueRequest" ? { requestId } : { requestId, errorReason: "BlockedByClient" };
    if (method === "Fetch.failRequest") this.navigationBlocked(sessionId);
    await this.cdp.send(method, args, sessionId).catch(() => undefined);
  }

  private navigationBlocked(sessionId: string) {
    for (const notify of [...(this.blockedWaiters.get(sessionId) ?? [])]) notify();
  }

  /** Stop non-network navigations such as javascript:, data: and blob:. */
  private guardRequestedNavigation(sessionId: string, params: Record<string, unknown>) {
    if (!this.guarded.has(sessionId) || isNavigationUrl(String(params.url))) return;
    void this.cdp.send("Page.stopLoading", {}, sessionId).catch(() => undefined);
  }

  /** Evaluate in the page: its value, or the exception's text. */
  async evaluate(expression: string, timeoutMs = 30_000): Promise<{ value?: unknown; error?: string }> {
    const r = await this.send<{ result: { value?: unknown; type: string; description?: string }; exceptionDetails?: Record<string, unknown> }>(
      "Runtime.evaluate",
      { expression, awaitPromise: true, returnByValue: true, userGesture: true, timeout: timeoutMs },
      timeoutMs + 5_000,
    );
    if (r.exceptionDetails) return { error: exceptionText({ exceptionDetails: r.exceptionDetails }) };
    return { value: r.result.type === "undefined" ? undefined : (r.result.value ?? r.result.description) };
  }

  /** The page as an accessibility tree, each element with a ref for the tools; the refs replace the last snapshot's. */
  async snapshot(): Promise<string> {
    const { nodes } = await this.send<{ nodes: AxNode[] }>("Accessibility.getFullAXTree");
    const { text, refs } = renderTree(nodes);
    this.refs = refs;
    return text;
  }

  /** A ref's backend node, or why not. */
  node(ref: string): number {
    const id = this.refs.get(ref);
    if (id === undefined)
      throw new CdpError(`no element ${ref}: take a new browser_snapshot (refs last until the next snapshot or navigation)`);
    return id;
  }

  /** Where to click a ref: its center, scrolled into view. */
  async center(ref: string): Promise<{ x: number; y: number }> {
    const backendNodeId = this.node(ref);
    try {
      await this.send("DOM.scrollIntoViewIfNeeded", { backendNodeId });
      const { quads } = await this.send<{ quads: number[][] }>("DOM.getContentQuads", { backendNodeId });
      const q = quads[0];
      if (!q) throw new CdpError(`${ref} isn't visible`);
      return { x: (q[0]! + q[2]! + q[4]! + q[6]!) / 4, y: (q[1]! + q[3]! + q[5]! + q[7]!) / 4 };
    } catch (e) {
      if (e instanceof CdpError && /No node|not found|Could not compute/i.test(e.message))
        throw new CdpError(`${ref} is gone from the page: take a new browser_snapshot`);
      throw e;
    }
  }

  /**
   * Show a person watching (the web UI's view, through the binding it adds) where the agent is about to act, and give
   * them a moment to see it.
   */
  async cursor(x: number, y: number, action: "move" | "click"): Promise<void> {
    const payload = JSON.stringify({ x, y, action });
    const r = await this.evaluate(
      `typeof globalThis.__anastroAgentCursor === "function" ? (globalThis.__anastroAgentCursor(${JSON.stringify(payload)}), true) : false`,
    ).catch(() => ({ value: false }));
    if (r.value === true) await new Promise((resolve) => setTimeout(resolve, action === "move" ? 160 : 40));
  }

  async click(x: number, y: number, opts: { button?: "left" | "right" | "middle"; count?: number; modifiers?: number } = {}) {
    await this.checkNavigation(
      `(() => {
        const e = document.elementFromPoint(${JSON.stringify(x)}, ${JSON.stringify(y)})?.closest("a[href],area[href],form[action],button[formaction],input[formaction]");
        if (e instanceof HTMLAnchorElement || e instanceof HTMLAreaElement) return e.href;
        if (e instanceof HTMLFormElement) return e.action;
        if (e instanceof HTMLButtonElement || e instanceof HTMLInputElement) return e.formAction;
      })()`,
    );
    const button = opts.button ?? "left";
    const modifiers = opts.modifiers ?? 0;
    await this.send("Input.dispatchMouseEvent", { type: "mouseMoved", x, y, modifiers });
    for (let n = 1; n <= (opts.count ?? 1); n++) {
      await this.send("Input.dispatchMouseEvent", { type: "mousePressed", x, y, button, clickCount: n, modifiers });
      await this.send("Input.dispatchMouseEvent", { type: "mouseReleased", x, y, button, clickCount: n, modifiers });
    }
  }

  async hover(x: number, y: number) {
    await this.send("Input.dispatchMouseEvent", { type: "mouseMoved", x, y });
  }

  async scroll(x: number, y: number, deltaX: number, deltaY: number) {
    await this.send("Input.dispatchMouseEvent", { type: "mouseWheel", x, y, deltaX, deltaY });
  }

  /** Focus a ref, select what it holds if `clear`, and type `text` over it. */
  async type(ref: string, text: string, clear: boolean) {
    const backendNodeId = this.node(ref);
    await this.send("DOM.focus", { backendNodeId });
    if (clear) {
      const { object } = await this.send<{ object: { objectId: string } }>("DOM.resolveNode", { backendNodeId });
      await this.send("Runtime.callFunctionOn", {
        objectId: object.objectId,
        functionDeclaration: SELECT_ALL,
      });
      if (text === "") await this.press("Backspace");
    }
    if (text !== "") await this.send("Input.insertText", { text });
  }

  /** Choose a `<select>`'s options by value or label: the values chosen. */
  async select(ref: string, values: string[]): Promise<string[]> {
    const backendNodeId = this.node(ref);
    const { object } = await this.send<{ object: { objectId: string } }>("DOM.resolveNode", { backendNodeId });
    const r = await this.send<{ result: { value?: unknown }; exceptionDetails?: Record<string, unknown> }>("Runtime.callFunctionOn", {
      objectId: object.objectId,
      functionDeclaration: SELECT_OPTIONS,
      arguments: [{ value: values }],
      returnByValue: true,
    });
    if (r.exceptionDetails) throw new CdpError(exceptionText({ exceptionDetails: r.exceptionDetails }));
    return r.result.value as string[];
  }

  /** A key or chord such as `Enter`, `a` or `Control+A`. */
  async press(chord: string) {
    const parts = chord.split("+");
    const name = parts.pop() || "+";
    if (name.toLowerCase() === "enter") {
      await this.checkNavigation(`(() => {
        const e = document.activeElement?.closest("a[href],area[href],form[action],button[formaction],input[formaction]");
        if (e instanceof HTMLAnchorElement || e instanceof HTMLAreaElement) return e.href;
        if (e instanceof HTMLFormElement) return e.action;
        if (e instanceof HTMLButtonElement || e instanceof HTMLInputElement) return e.formAction;
      })()`);
    }
    let modifiers = 0;
    for (const m of parts) {
      const bit = MODIFIERS[m.toLowerCase()];
      if (bit === undefined) throw new CdpError(`unknown modifier ${m} (Alt, Control, Meta, Shift)`);
      modifiers |= bit;
    }
    const k = keyOf(name);
    if (!k) throw new CdpError(`unknown key ${name}`);
    // A chord types nothing, except with Shift alone.
    const text = modifiers & ~MODIFIERS.shift! ? undefined : k.text;
    const base = { key: k.key, code: k.code, windowsVirtualKeyCode: k.keyCode, modifiers };
    await this.send("Input.dispatchKeyEvent", { ...base, type: text ? "keyDown" : "rawKeyDown", ...(text ? { text, unmodifiedText: text } : {}) });
    await this.send("Input.dispatchKeyEvent", { ...base, type: "keyUp" });
  }

  private async checkNavigation(expression: string): Promise<void> {
    const destination = (await this.evaluate(expression)).value;
    if (typeof destination === "string" && destination) navigationUrl(destination);
  }
}

const SELECT_ALL = `function () {
  if (typeof this.select === "function" && "value" in this) { this.select(); return; }
  const range = document.createRange();
  range.selectNodeContents(this);
  const selection = getSelection();
  selection.removeAllRanges();
  selection.addRange(range);
}`;

/** A popup can run a javascript: URL before its new target emits a CDP event, so reject it in the opener. */
const SAFE_WINDOW_OPEN = `(() => {
  const original = globalThis.open;
  if (typeof original !== "function" || original.__anastroSafe) return;
  const safe = function (url, ...rest) {
    try {
      const parsed = new URL(String(url), location.href);
      if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return null;
      return Reflect.apply(original, globalThis, [parsed.href, ...rest]);
    } catch {
      return null;
    }
  };
  Object.defineProperty(safe, "__anastroSafe", { value: true });
  let owner = globalThis;
  while (owner && !Object.prototype.hasOwnProperty.call(owner, "open")) owner = Object.getPrototypeOf(owner);
  if (owner && owner !== globalThis) Object.defineProperty(owner, "open", { value: safe, configurable: false, writable: false });
  Object.defineProperty(globalThis, "open", { value: safe, configurable: false, writable: false });
})()`;

const SELECT_OPTIONS = `function (values) {
  if (!(this instanceof HTMLSelectElement)) throw new Error("not a <select>");
  const matches = (o) => values.includes(o.value) || values.includes(o.label.trim());
  const options = [...this.options];
  if (this.multiple) for (const o of options) o.selected = matches(o);
  else {
    // Unselecting a single select's option selects its first again.
    const i = options.findIndex(matches);
    if (i >= 0) this.selectedIndex = i;
  }
  this.dispatchEvent(new Event("input", { bubbles: true }));
  this.dispatchEvent(new Event("change", { bubbles: true }));
  return options.filter((o) => o.selected && matches(o)).map((o) => o.value);
}`;

const MODIFIERS: Record<string, number> = { alt: 1, control: 2, ctrl: 2, meta: 4, cmd: 4, shift: 8 };

type Key = { key: string; code: string; keyCode: number; text?: string };

const KEYS: Record<string, Key> = {
  enter: { key: "Enter", code: "Enter", keyCode: 13, text: "\r" },
  tab: { key: "Tab", code: "Tab", keyCode: 9 },
  escape: { key: "Escape", code: "Escape", keyCode: 27 },
  esc: { key: "Escape", code: "Escape", keyCode: 27 },
  backspace: { key: "Backspace", code: "Backspace", keyCode: 8 },
  delete: { key: "Delete", code: "Delete", keyCode: 46 },
  space: { key: " ", code: "Space", keyCode: 32, text: " " },
  arrowup: { key: "ArrowUp", code: "ArrowUp", keyCode: 38 },
  arrowdown: { key: "ArrowDown", code: "ArrowDown", keyCode: 40 },
  arrowleft: { key: "ArrowLeft", code: "ArrowLeft", keyCode: 37 },
  arrowright: { key: "ArrowRight", code: "ArrowRight", keyCode: 39 },
  home: { key: "Home", code: "Home", keyCode: 36 },
  end: { key: "End", code: "End", keyCode: 35 },
  pageup: { key: "PageUp", code: "PageUp", keyCode: 33 },
  pagedown: { key: "PageDown", code: "PageDown", keyCode: 34 },
};

export function keyOf(name: string): Key | undefined {
  const named = KEYS[name.toLowerCase()];
  if (named) return named;
  if (/^F([1-9]|1[0-2])$/.test(name)) return { key: name, code: name, keyCode: 111 + Number(name.slice(1)) };
  if ([...name].length !== 1) return undefined;
  const upper = name.toUpperCase();
  const code = /[a-z]/i.test(name) ? `Key${upper}` : /[0-9]/.test(name) ? `Digit${name}` : "";
  return { key: name, code, keyCode: upper.charCodeAt(0), text: name };
}

function consoleText(p: Record<string, unknown>): string {
  const args = (p.args as { value?: unknown; description?: string; type: string }[] | undefined) ?? [];
  return args.map((a) => (a.value !== undefined ? (typeof a.value === "string" ? a.value : JSON.stringify(a.value)) : (a.description ?? a.type))).join(" ");
}

function exceptionText(p: Record<string, unknown>): string {
  const d = p.exceptionDetails as { text?: string; exception?: { description?: string }; url?: string; lineNumber?: number } | undefined;
  if (!d) return "an exception";
  const where = d.url ? ` (${d.url}:${(d.lineNumber ?? 0) + 1})` : "";
  return `${d.exception?.description ?? d.text ?? "an exception"}${where}`;
}

/** A node of `Accessibility.getFullAXTree`. */
export type AxNode = {
  nodeId: string;
  ignored?: boolean;
  role?: { value?: string };
  name?: { value?: string };
  value?: { value?: unknown };
  properties?: { name: string; value: { value?: unknown } }[];
  childIds?: string[];
  backendDOMNodeId?: number;
};

/** Roles that only group: their children go in their place. */
const TRANSPARENT = new Set(["generic", "none", "presentation", "GenericContainer", "LayoutTable", "LayoutTableRow", "LayoutTableCell", "Section", "group", "LineBreak"]);
const SKIP = new Set(["InlineTextBox", "ListMarker"]);

/** Past this the tree is cut, saying so. */
export const MAX_TREE = 20_000;

/**
 * The tree as lines in the style of Playwright's aria snapshots: `- button "Save" [ref=e4]`, text as `- text: …`, a
 * field's value after a colon. Refs are for elements, not text.
 */
export function renderTree(nodes: AxNode[]): { text: string; refs: Map<string, number> } {
  const byId = new Map(nodes.map((n) => [n.nodeId, n]));
  const refs = new Map<string, number>();
  const lines: string[] = [];
  let size = 0;
  let cut = false;
  const emit = (line: string) => {
    if (cut) return;
    if (size + line.length > MAX_TREE) {
      cut = true;
      return;
    }
    size += line.length + 1;
    lines.push(line);
  };
  const walk = (id: string, depth: number, context: string) => {
    const n = byId.get(id);
    if (!n || cut) return;
    const role = n.role?.value ?? "";
    const name = clean(String(n.name?.value ?? ""));
    const children = n.childIds ?? [];
    if (SKIP.has(role)) return;
    if (role === "StaticText") {
      // A button's or link's own label, said again.
      if (name && !context.includes(name)) emit(`${"  ".repeat(depth)}- text: ${quoteText(name)}`);
      return;
    }
    if (n.ignored || role === "RootWebArea" || (TRANSPARENT.has(role) && !name) || role === "") {
      for (const c of children) walk(c, depth, context);
      return;
    }
    let line = `${"  ".repeat(depth)}- ${role}`;
    if (name) line += ` ${JSON.stringify(name)}`;
    for (const p of n.properties ?? []) {
      const v = p.value.value;
      if (p.name === "level" && typeof v === "number") line += ` [level=${v}]`;
      else if (["checked", "pressed"].includes(p.name) && (v === "true" || v === true || v === "mixed"))
        line += v === "mixed" ? ` [${p.name}=mixed]` : ` [${p.name}]`;
      else if (["disabled", "selected", "required", "focused", "readonly"].includes(p.name) && v === true) line += ` [${p.name}]`;
      else if (p.name === "expanded" && typeof v === "boolean") line += v ? " [expanded]" : " [collapsed]";
    }
    if (n.backendDOMNodeId !== undefined) {
      const ref = `e${refs.size + 1}`;
      refs.set(ref, n.backendDOMNodeId);
      line += ` [ref=${ref}]`;
    }
    const url = n.properties?.find((p) => p.name === "url")?.value.value;
    if (role === "link" && typeof url === "string" && url) line += ` -> ${url}`;
    const value = n.value?.value;
    if (value !== undefined && value !== "" && String(value) !== name) line += `: ${quoteText(clean(String(value)))}`;
    emit(line);
    for (const c of children) walk(c, depth + 1, name);
  };
  const root = nodes[0];
  if (root) walk(root.nodeId, 0, "");
  if (cut) lines.push(`[the rest of the page is cut: it's over ${MAX_TREE / 1000} KB]`);
  return { text: lines.join("\n") || "(an empty page)", refs };
}

const clean = (s: string) => s.replace(/\s+/g, " ").trim().slice(0, 500);
const quoteText = (s: string) => (/^[\w .,!?'()/-]*$/.test(s) && s.trim() === s ? s : JSON.stringify(s));
