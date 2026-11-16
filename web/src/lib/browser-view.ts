// The browser panel's side of a machine's browser (§15.3): a DevTools client over apid's
// `/v1/machines/{id}/browser` socket that shows the machine's page as a screencast, sends it your mouse and keys,
// and follows its URL, title and loading, as T3 Code's server browser stream does (MIT; see
// THIRD_PARTY_NOTICES.md). The agent's browser tools drive the same page; they tell this view where they're about
// to act through a binding it adds, `__anastroAgentCursor`, so it can draw their cursor.

import { bindSensitiveAccountUrl } from "./account-generation";

export type BrowserState = {
  status: "connecting" | "open" | "reconnecting" | "closed";
  url: string;
  title: string;
  loading: boolean;
  canGoBack: boolean;
  canGoForward: boolean;
  /** The page's target ID, which its DevTools connects to. */
  target?: string;
  /** A dialog the page is waiting on. */
  dialog?: { type: string; message: string; defaultPrompt?: string };
  error?: string;
};

export type Frame = { image: ImageBitmap; width: number; height: number };
export type AgentCursor = { x: number; y: number; action: "move" | "click"; at: number };

type Msg = { id?: number; result?: Record<string, unknown>; error?: { message: string }; method?: string; params?: Record<string, unknown>; sessionId?: string };

export const CURSOR_BINDING = "__anastroAgentCursor";

export function browserUrl(machine: string, loc: Location = window.location): string {
  const proto = loc.protocol === "https:" ? "wss:" : "ws:";
  return bindSensitiveAccountUrl(`${proto}//${loc.host}/v1/machines/${machine}/browser`);
}

/** What you typed in the address bar, as a URL: a host gets a scheme (http for this machine's own), words a search. */
export function addressUrl(input: string): string | undefined {
  const s = input.trim();
  if (!s) return undefined;
  if (/[\u0000-\u001f\u007f]/.test(s)) return undefined;
  if (/^(localhost|127\.\d+\.\d+\.\d+|0\.0\.0\.0|\[::1\])(:\d+)?(\/.*)?$/i.test(s)) return safeNavigationUrl(`http://${s}`);
  if (/^:\d+/.test(s)) return safeNavigationUrl(`http://localhost${s}`);
  if (!/\s/.test(s) && /^[^/:]+\.[a-z]{2,}:\d+(?:\/.*)?$/i.test(s)) return safeNavigationUrl(`https://${s}`);
  if (/^[a-z][a-z0-9+.-]*:/i.test(s)) return safeNavigationUrl(s);
  if (!/\s/.test(s) && /^[^/]+\.[a-z]{2,}(:\d+)?(\/.*)?$/i.test(s)) return safeNavigationUrl(`https://${s}`);
  return safeNavigationUrl(`https://duckduckgo.com/?q=${encodeURIComponent(s)}`);
}

function safeNavigationUrl(value: string): string | undefined {
  if (/[\u0000-\u001f\u007f]/.test(value)) return undefined;
  try {
    const url = new URL(value);
    return url.protocol === "http:" || url.protocol === "https:" ? url.href : undefined;
  } catch {
    return undefined;
  }
}

/** CDP's modifier bits from an event's. */
export function modifiers(e: { altKey: boolean; ctrlKey: boolean; metaKey: boolean; shiftKey: boolean }): number {
  return (e.altKey ? 1 : 0) | (e.ctrlKey ? 2 : 0) | (e.metaKey ? 4 : 0) | (e.shiftKey ? 8 : 0);
}

/** The editing commands a Mac's ⌘ shortcuts are; the machine's Chromium (on Linux) expects Ctrl for them. */
export function macCommand(e: { key: string; metaKey: boolean; ctrlKey: boolean; shiftKey: boolean }): string | undefined {
  if (!e.metaKey || e.ctrlKey) return undefined;
  switch (e.key.toLowerCase()) {
    case "a":
      return "selectAll";
    case "z":
      return e.shiftKey ? "redo" : "undo";
    case "x":
      return "cut";
    case "c":
      return "copy";
    default:
      return undefined;
  }
}

/** Where a point on the surface (CSS pixels from its corner) is in a frame shown in it as `object-contain` shows it. */
export function toPage(px: number, py: number, box: { width: number; height: number }, page: { width: number; height: number }) {
  const scale = Math.min(box.width / page.width, box.height / page.height) || 1;
  const left = (box.width - page.width * scale) / 2;
  const top = (box.height - page.height * scale) / 2;
  return { x: Math.round((px - left) / scale), y: Math.round((py - top) / scale) };
}

/** And back: where a point on the page shows on the surface. */
export function toSurface(x: number, y: number, box: { width: number; height: number }, page: { width: number; height: number }) {
  const scale = Math.min(box.width / page.width, box.height / page.height) || 1;
  return { x: (box.width - page.width * scale) / 2 + x * scale, y: (box.height - page.height * scale) / 2 + y * scale };
}

const RETRY_MS = [500, 1000, 2000, 4000, 8000];

export class BrowserView {
  state: BrowserState = { status: "connecting", url: "", title: "", loading: false, canGoBack: false, canGoForward: false };
  /** The page's size in CSS pixels, as the last frame said. */
  page = { width: 0, height: 0 };
  private ws?: WebSocket;
  private nextId = 1;
  private readonly pending = new Map<number, { resolve(v: Record<string, unknown>): void; reject(e: Error): void }>();
  private session?: string;
  private target?: string;
  private size?: { width: number; height: number; dpr: number };
  private attempt = 0;
  private retry?: ReturnType<typeof setTimeout>;
  private disposed = false;
  private decoding = false;
  private queued?: { data: string; ack: number; width: number; height: number };
  private colorScheme: "light" | "dark" | undefined;

  constructor(
    private readonly url: string,
    private readonly on: {
      state(s: BrowserState): void;
      frame(f: Frame): void;
      cursor(c: AgentCursor): void;
    },
  ) {
    this.connect();
  }

  dispose() {
    this.disposed = true;
    clearTimeout(this.retry);
    this.ws?.close();
  }

  private set(patch: Partial<BrowserState>) {
    this.state = { ...this.state, ...patch };
    this.on.state(this.state);
  }

  private connect() {
    if (this.disposed) return;
    const ws = new WebSocket(this.url);
    this.ws = ws;
    ws.onmessage = (e) => this.receive(e.data as string);
    ws.onopen = () => {
      this.attempt = 0;
      void this.attach().catch((e: Error) => this.set({ error: e.message }));
    };
    ws.onclose = () => {
      for (const p of this.pending.values()) p.reject(new Error("the browser's connection closed"));
      this.pending.clear();
      this.session = undefined;
      if (this.disposed || this.ws !== ws) return;
      // A restart of apid, or a move, takes a while: past the first tries it says so, and goes on trying.
      const wait = RETRY_MS[Math.min(this.attempt++, RETRY_MS.length - 1)]!;
      this.set({ status: this.attempt > RETRY_MS.length ? "closed" : "reconnecting" });
      this.retry = setTimeout(() => this.connect(), wait);
    };
  }

  /** Connect again now (after it gave up). */
  reconnect() {
    clearTimeout(this.retry);
    this.attempt = 0;
    this.ws?.close();
    this.set({ status: "connecting", error: undefined });
    this.connect();
  }

  send(method: string, params: object = {}, session = this.session): Promise<Record<string, unknown>> {
    const ws = this.ws;
    if (!ws || ws.readyState !== WebSocket.OPEN) return Promise.reject(new Error("the browser isn't connected"));
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      ws.send(JSON.stringify({ id, method, params, ...(session ? { sessionId: session } : {}) }));
    });
  }

  /** The machine's page, the one the agent's tools use: the first page target, made if there's none. */
  private async attach() {
    await this.send("Target.setDiscoverTargets", { discover: true }, undefined);
    const { targetInfos } = (await this.send("Target.getTargets", {}, undefined)) as {
      targetInfos: { targetId: string; type: string; url: string; title: string }[];
    };
    let info = targetInfos.find((t) => t.type === "page" && !t.url.startsWith("devtools://"));
    if (!info) {
      const { targetId } = (await this.send("Target.createTarget", { url: "about:blank" }, undefined)) as { targetId: string };
      info = { targetId, type: "page", url: "about:blank", title: "" };
    }
    const { sessionId } = (await this.send("Target.attachToTarget", { targetId: info.targetId, flatten: true }, undefined)) as {
      sessionId: string;
    };
    this.session = sessionId;
    this.target = info.targetId;
    this.set({ status: "open", url: info.url, title: info.title, target: info.targetId, error: undefined });
    await Promise.all([this.send("Page.enable"), this.send("Runtime.enable"), this.send("Runtime.addBinding", { name: CURSOR_BINDING })]);
    if (this.colorScheme) await this.applyColorScheme();
    await this.history();
    if (this.size) await this.applySize();
  }

  /** Fit the page to the panel and paint it at the screen's density. */
  resize(width: number, height: number, dpr: number) {
    const size = { width: Math.max(1, Math.floor(width)), height: Math.max(1, Math.floor(height)), dpr: Math.min(2, Math.max(1, dpr)) };
    if (this.size && this.size.width === size.width && this.size.height === size.height && this.size.dpr === size.dpr) return;
    this.size = size;
    if (this.session) void this.applySize().catch(() => undefined);
  }

  private async applySize() {
    const s = this.size!;
    await this.send("Emulation.setDeviceMetricsOverride", { width: s.width, height: s.height, deviceScaleFactor: s.dpr, mobile: false });
    await this.send("Page.stopScreencast").catch(() => undefined);
    await this.send("Page.startScreencast", {
      format: "jpeg",
      quality: 75,
      maxWidth: Math.round(s.width * s.dpr),
      maxHeight: Math.round(s.height * s.dpr),
      everyNthFrame: 1,
    });
  }

  setColorScheme(scheme: "light" | "dark" | undefined) {
    this.colorScheme = scheme;
    if (this.session) void this.applyColorScheme().catch(() => undefined);
  }

  private applyColorScheme() {
    return this.send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: this.colorScheme ?? "" }] });
  }

  async navigate(url: string) {
    const safe = safeNavigationUrl(url);
    if (!safe) {
      this.set({ error: "Only http:// and https:// destinations are allowed" });
      return;
    }
    const r = await this.send("Page.navigate", { url: safe });
    if (r.errorText) this.set({ error: `Couldn't load ${safe}: ${String(r.errorText)}` });
  }

  async go(step: -1 | 1) {
    const h = (await this.send("Page.getNavigationHistory")) as { currentIndex: number; entries: { id: number; url: string }[] };
    const entry = h.entries[h.currentIndex + step];
    if (entry && safeNavigationUrl(entry.url)) await this.send("Page.navigateToHistoryEntry", { entryId: entry.id });
  }

  reload(ignoreCache = false) {
    if (!safeNavigationUrl(this.state.url)) return Promise.resolve({});
    return this.send("Page.reload", { ignoreCache });
  }

  stop() {
    return this.send("Page.stopLoading");
  }

  answerDialog(accept: boolean, promptText?: string) {
    this.set({ dialog: undefined });
    return this.send("Page.handleJavaScriptDialog", { accept, ...(promptText !== undefined ? { promptText } : {}) });
  }

  clearCookies() {
    return this.send("Network.clearBrowserCookies");
  }

  mouse(type: "mousePressed" | "mouseReleased" | "mouseMoved", x: number, y: number, e: MouseEvent) {
    const button = type === "mouseMoved" ? "none" : (["left", "middle", "right"][e.button] ?? "left");
    void this.send("Input.dispatchMouseEvent", {
      type,
      x,
      y,
      button,
      buttons: e.buttons,
      clickCount: type === "mouseMoved" ? 0 : Math.max(1, e.detail),
      modifiers: modifiers(e),
    }).catch(() => undefined);
  }

  wheel(x: number, y: number, e: WheelEvent) {
    const unit = e.deltaMode === 1 ? 40 : e.deltaMode === 2 ? this.page.height : 1;
    void this.send("Input.dispatchMouseEvent", {
      type: "mouseWheel",
      x,
      y,
      deltaX: e.deltaX * unit,
      deltaY: e.deltaY * unit,
      modifiers: modifiers(e),
    }).catch(() => undefined);
  }

  touch(type: "touchStart" | "touchMove" | "touchEnd" | "touchCancel", touchPoints: { id: number; x: number; y: number }[]) {
    void this.send("Input.dispatchTouchEvent", { type, touchPoints }).catch(() => undefined);
  }

  key(type: "keyDown" | "keyUp", e: KeyboardEvent) {
    const command = type === "keyDown" ? macCommand(e) : undefined;
    // A key that types sends its text, unless a modifier other than Shift makes it a shortcut.
    const text = type === "keyDown" && e.key.length === 1 && !e.ctrlKey && !e.metaKey && !e.altKey ? e.key : e.key === "Enter" ? "\r" : undefined;
    void this.send("Input.dispatchKeyEvent", {
      type: type === "keyDown" ? (text ? "keyDown" : "rawKeyDown") : "keyUp",
      key: e.key,
      code: e.code,
      windowsVirtualKeyCode: e.keyCode,
      modifiers: command ? 2 : modifiers(e),
      ...(text && type === "keyDown" ? { text, unmodifiedText: text } : {}),
      ...(command ? { commands: [command] } : {}),
      autoRepeat: e.repeat,
    }).catch(() => undefined);
  }

  insertText(text: string) {
    void this.send("Input.insertText", { text }).catch(() => undefined);
  }

  private async history() {
    const h = (await this.send("Page.getNavigationHistory").catch(() => undefined)) as
      | { currentIndex: number; entries: unknown[] }
      | undefined;
    if (h) this.set({ canGoBack: h.currentIndex > 0, canGoForward: h.currentIndex < h.entries.length - 1 });
  }

  private receive(data: string) {
    let msg: Msg;
    try {
      msg = JSON.parse(data) as Msg;
    } catch {
      return;
    }
    if (msg.id !== undefined) {
      const p = this.pending.get(msg.id);
      if (!p) return;
      this.pending.delete(msg.id);
      if (msg.error) p.reject(new Error(msg.error.message));
      else p.resolve(msg.result ?? {});
      return;
    }
    const params = msg.params ?? {};
    switch (msg.method) {
      case "Target.targetInfoChanged": {
        const t = params.targetInfo as { targetId: string; url: string; title: string };
        if (t.targetId === this.target) this.set({ url: t.url, title: t.title });
        return;
      }
      case "Target.targetDestroyed":
      case "Target.detachedFromTarget":
        // The page closed (window.close()): the first page there is now, or a new one.
        if (params.targetId === this.target || params.sessionId === this.session) {
          this.session = undefined;
          void this.attach().catch((e: Error) => this.set({ error: e.message }));
        }
        return;
    }
    if (msg.sessionId !== this.session) return;
    switch (msg.method) {
      case "Page.screencastFrame": {
        const meta = params.metadata as { deviceWidth: number; deviceHeight: number };
        this.paint({ data: String(params.data), ack: Number(params.sessionId), width: meta.deviceWidth, height: meta.deviceHeight });
        return;
      }
      case "Page.frameStartedLoading":
        if (params.frameId === this.target) this.set({ loading: true, error: undefined });
        return;
      case "Page.frameStoppedLoading":
        if (params.frameId === this.target) this.set({ loading: false });
        return;
      case "Page.frameNavigated":
      case "Page.navigatedWithinDocument":
        void this.history();
        return;
      case "Page.javascriptDialogOpening":
        this.set({ dialog: { type: String(params.type), message: String(params.message), defaultPrompt: params.defaultPrompt as string | undefined } });
        return;
      case "Page.javascriptDialogClosed":
        this.set({ dialog: undefined });
        return;
      case "Runtime.bindingCalled":
        if (params.name !== CURSOR_BINDING) return;
        try {
          const c = JSON.parse(String(params.payload)) as { x: number; y: number; action: "move" | "click" };
          this.on.cursor({ ...c, at: Date.now() });
        } catch {
          // Not the agent's.
        }
        return;
    }
  }

  /** Decode one frame at a time, the latest that came meanwhile next; each is acked once it's shown, which paces them. */
  private paint(f: { data: string; ack: number; width: number; height: number }) {
    if (this.decoding) {
      if (this.queued) void this.send("Page.screencastFrameAck", { sessionId: this.queued.ack }).catch(() => undefined);
      this.queued = f;
      return;
    }
    this.decoding = true;
    const bytes = Uint8Array.from(atob(f.data), (c) => c.charCodeAt(0));
    void createImageBitmap(new Blob([bytes], { type: "image/jpeg" }))
      .then((image) => {
        this.page = { width: f.width, height: f.height };
        this.on.frame({ image, width: f.width, height: f.height });
      })
      .catch(() => undefined)
      .finally(() => {
        void this.send("Page.screencastFrameAck", { sessionId: f.ack }).catch(() => undefined);
        this.decoding = false;
        const next = this.queued;
        this.queued = undefined;
        if (next) this.paint(next);
      });
  }
}
