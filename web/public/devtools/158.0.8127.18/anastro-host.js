// The host side of DevTools inside the Browser tab, copied beside Chrome's DevTools frontend as anastro-host.js by
// scripts/vendor-devtools-frontend.mjs. devtools_app.html runs only this; this starts DevTools.
//
// DevTools shows what the machine's page sends it, and the machine is the agent's: it runs sandboxed, in an origin
// of its own (the `sandbox` CSP the server sends with every DevTools page, and the frame's own `sandbox`), so a page
// that broke DevTools would have nothing of the app's. It reaches nothing itself either. The app (its parent, the
// Browser tab, lib/devtools.ts) opens the page's DevTools socket and passes its messages through a MessagePort, and
// keeps DevTools' settings. Loaded any other way (not framed by the app), DevTools never starts.
(() => {
  "use strict";
  // Scripts and workers from DevTools' own directory alone. It's named here, at run time, because a sandboxed page's
  // 'self' is its opaque origin in the workers it starts, which then couldn't import DevTools' modules; the static
  // policy in devtools_app.html bounds scripts to the web, and this one, added to it, to this directory.
  const own = new URL(".", location.href).href;
  const policy = document.createElement("meta");
  policy.httpEquiv = "Content-Security-Policy";
  policy.content = `script-src ${own}; worker-src blob: ${own}`;
  document.head.prepend(policy);

  const parent = window.parent;
  if (parent === window) return;
  const appOrigin = new URL(location.href).origin;
  let control;

  // DevTools without a host keeps its settings in localStorage, which a sandboxed page has none of: these are the
  // app's copy, and a change goes back to it.
  const storage = (initial, persist) => {
    const items = new Map(Object.entries(initial));
    const keys = () => [...items.keys()];
    const target = {
      getItem: (k) => items.get(String(k)) ?? null,
      setItem: (k, v) => {
        items.set(String(k), String(v));
        persist?.({ t: "pref", key: String(k), value: String(v) });
      },
      removeItem: (k) => {
        items.delete(String(k));
        persist?.({ t: "pref", key: String(k), value: null });
      },
      clear: () => {
        items.clear();
        persist?.({ t: "clear" });
      },
      key: (i) => keys()[i] ?? null,
      get length() {
        return items.size;
      },
    };
    return new Proxy(target, {
      get: (t, p) => (typeof p === "string" && !(p in t) ? items.get(p) : Reflect.get(t, p)),
      set: (t, p, v) => (t.setItem(p, v), true),
      deleteProperty: (t, p) => (t.removeItem(p), true),
      has: (t, p) => p in t || items.has(String(p)),
      ownKeys: () => keys(),
      getOwnPropertyDescriptor: (_, p) =>
        items.has(String(p)) ? { value: items.get(String(p)), writable: true, enumerable: true, configurable: true } : undefined,
    });
  };

  // The page's DevTools socket, which the app holds: one MessagePort per socket DevTools opens.
  class BridgedSocket {
    static CONNECTING = 0;
    static OPEN = 1;
    static CLOSING = 2;
    static CLOSED = 3;
    readyState = 0;
    onopen = null;
    onmessage = null;
    onerror = null;
    onclose = null;
    #port;
    constructor() {
      const channel = new MessageChannel();
      this.#port = channel.port1;
      this.#port.onmessage = ({ data }) => {
        if (this.readyState === 3) return;
        if (data?.t === "open") {
          this.readyState = 1;
          this.onopen?.(new Event("open"));
        } else if (data?.t === "message" && typeof data.data === "string") {
          this.onmessage?.(new MessageEvent("message", { data: data.data }));
        } else if (data?.t === "error") {
          this.onerror?.(new Event("error"));
        } else if (data?.t === "close") {
          this.readyState = 3;
          this.#port.close();
          this.onclose?.(new CloseEvent("close", { code: data.code ?? 1006, reason: data.reason ?? "" }));
        }
      };
      control.postMessage({ t: "connect" }, [channel.port2]);
    }
    send(data) {
      if (this.readyState !== 1) throw new DOMException("not open", "InvalidStateError");
      this.#port.postMessage({ t: "send", data: String(data) });
    }
    close() {
      if (this.readyState >= 2) return;
      this.readyState = 3;
      this.#port.postMessage({ t: "close" });
      this.#port.close();
    }
  }

  // A sandboxed page can start workers only from blob: URLs, and Chromium starts no module worker from one there: each
  // of DevTools' module workers is a classic one that imports it.
  const NativeWorker = window.Worker;
  function Worker(url, options) {
    const href = JSON.stringify(new URL(url, location.href).href);
    const source =
      options?.type === "module"
        ? `import(${href}).catch((e) => setTimeout(() => { throw e; }));`
        : `importScripts(${href});`;
    const { type: _, ...rest } = options ?? {};
    return new NativeWorker(URL.createObjectURL(new Blob([source], { type: "text/javascript" })), rest);
  }

  // Links DevTools opens are the page's: web pages only, in a window that can't reach back into this one.
  const open = window.open.bind(window);
  const safeOpen = (url) => {
    try {
      const u = new URL(String(url), location.href);
      if (u.protocol !== "http:" && u.protocol !== "https:") return null;
      open(u.href, "_blank", "noopener,noreferrer");
    } catch {
      // Not a URL.
    }
    return null;
  };

  // Its own files (locales and the like) it reads through the app too: a sandboxed page has no origin to name in a
  // CSP, so its policy lets it connect nowhere.
  const dir = new URL(".", location.href);
  const files = new Map();
  let nextFile = 0;
  const fetchOwn = (input, init) => {
    const url = new URL(input instanceof Request ? input.url : String(input), location.href);
    const method = (init?.method ?? (input instanceof Request ? input.method : "GET")).toUpperCase();
    if (url.origin !== dir.origin || !url.pathname.startsWith(dir.pathname) || method !== "GET")
      return Promise.reject(new TypeError("DevTools reaches nothing but its own files"));
    const id = nextFile++;
    return new Promise((resolve, reject) => {
      files.set(id, { resolve, reject });
      control.postMessage({ t: "file", id, path: url.pathname });
    });
  };
  const answered = ({ data }) => {
    const file = data?.t === "file" ? files.get(data.id) : undefined;
    if (!file) return;
    files.delete(data.id);
    if (data.body instanceof ArrayBuffer)
      file.resolve(new Response(data.body, { status: data.status, headers: { "content-type": String(data.type ?? "") } }));
    else file.reject(new TypeError("not one of DevTools' files"));
  };

  const start = (prefs) => {
    const send = (msg) => control.postMessage(msg);
    control.onmessage = answered;
    window.fetch = fetchOwn;
    Object.defineProperty(window, "localStorage", { value: storage(prefs, send), configurable: true });
    Object.defineProperty(window, "sessionStorage", { value: storage({}), configurable: true });
    // Nor Cache Storage, whose getter throws there: DevTools does without.
    Object.defineProperty(window, "caches", { value: undefined, configurable: true });
    window.WebSocket = BridgedSocket;
    window.Worker = Worker;
    window.open = safeOpen;
    const script = document.createElement("script");
    script.type = "module";
    script.src = "./entrypoints/devtools_app/devtools_app.js";
    document.head.append(script);
  };

  const hello = setInterval(() => parent.postMessage({ anastroDevtools: "hello" }, appOrigin), 250);
  parent.postMessage({ anastroDevtools: "hello" }, appOrigin);
  window.addEventListener("message", (e) => {
    if (control || e.source !== parent || e.origin !== appOrigin || e.data?.anastroDevtools !== "init" || !e.ports[0]) return;
    const prefs = {};
    for (const [k, v] of Object.entries(e.data.prefs ?? {})) if (typeof v === "string") prefs[k] = v;
    clearInterval(hello);
    control = e.ports[0];
    start(prefs);
  });
})();

// WebKit (the Mac and iPhone apps) has no :host-context(): a rule with one is refused whole, and CodeMirror's style
// modules stop at the first refusal. Such a rule goes in without those selectors (or as an empty one, to keep the
// indices CodeMirror counts on).
(() => {
  const insertRule = CSSStyleSheet.prototype.insertRule;
  const withoutHostContext = (rule) => {
    let depth = 0;
    let start = 0;
    const selectors = [];
    for (let i = 0; i < rule.length; i++) {
      const c = rule[i];
      if (c === "(") depth++;
      else if (c === ")") depth--;
      else if (depth === 0 && c === ",") (selectors.push(rule.slice(start, i)), (start = i + 1));
      else if (depth === 0 && c === "{") {
        selectors.push(rule.slice(start, i));
        const kept = selectors.filter((s) => !s.includes(":host-context("));
        return kept.length ? kept.join(",") + rule.slice(i) : null;
      }
    }
    return null;
  };
  CSSStyleSheet.prototype.insertRule = function (rule, index) {
    try {
      return insertRule.call(this, rule, index);
    } catch (e) {
      if (e?.name !== "SyntaxError" || !String(rule).includes(":host-context(")) throw e;
      try {
        return insertRule.call(this, withoutHostContext(String(rule)) ?? "@media not all {}", index);
      } catch {
        return insertRule.call(this, "@media not all {}", index);
      }
    }
  };
})();
// Nor ShadowRoot.getSelection(), which Chromium has.
if (window.ShadowRoot && !ShadowRoot.prototype.getSelection) {
  ShadowRoot.prototype.getSelection = function () {
    return document.getSelection();
  };
}
// Nor requestIdleCallback.
if (!window.requestIdleCallback) {
  window.requestIdleCallback = (fn, opts) => {
    const start = Date.now();
    return setTimeout(() => fn({ didTimeout: false, timeRemaining: () => Math.max(0, 50 - (Date.now() - start)) }), Math.min(opts?.timeout ?? 1, 1));
  };
  window.cancelIdleCallback = (id) => clearTimeout(id);
}
