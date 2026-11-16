// The Browser tab's DevTools (§15.3): Chrome's own DevTools frontend (public/devtools, see
// scripts/vendor-devtools-frontend.mjs) beside the page. It shows what the machine's page sends it, so it runs in a
// sandboxed frame, an origin of its own with nothing of the app's, and reaches nothing itself: the app opens the
// page's own DevTools socket for it and passes messages through a MessagePort (scripts/devtools-host.js is the other
// end), and keeps its settings in localStorage under "devtools:", which go at sign-out. Each copy of DevTools, on any
// device, is a session of its own on the page, so they all see the same console and the same pauses.

import { bindSensitiveAccountUrl, registerSensitiveStateCleanup } from "./account-generation";
import { DEVTOOLS_FRONTEND } from "./devtools-frontend";

const PREFIX = "devtools:";
/** What the frame may keep: a key, a value, all of them. Its settings are a few KiB; console history is the most. */
const MAX_KEY = 256;
const MAX_VALUE = 256 << 10;
const MAX_STORED = 2 << 20;
/** Sockets one frame may hold open at once: DevTools uses one, and another as it reconnects. */
const MAX_SOCKETS = 4;
/** CDP commands DevTools sends are small; this is far past any. */
const MAX_COMMAND = 16 << 20;
/** Where DevTools' own files are, the only ones it may ask for. */
const DEVTOOLS_DIR = DEVTOOLS_FRONTEND.slice(0, DEVTOOLS_FRONTEND.lastIndexOf("/") + 1);

/** The frame's `sandbox`: scripts in an origin of their own, links in a window of their own, saving files. */
export const DEVTOOLS_SANDBOX = "allow-scripts allow-popups allow-popups-to-escape-sandbox allow-downloads";

/** The DevTools page. The `ws` it names is a placeholder: its socket is the one the app gives it. */
export const devtoolsPage = () => `${DEVTOOLS_FRONTEND}?ws=anastro`;

/** One of a machine's pages' own DevTools socket. */
export function devtoolsSocketUrl(machine: string, target: string, loc: Location = window.location): string {
  const proto = loc.protocol === "https:" ? "wss:" : "ws:";
  return bindSensitiveAccountUrl(`${proto}//${loc.host}/v1/machines/${machine}/browser/pages/${encodeURIComponent(target)}`);
}

/** DevTools' theme to match the app's, before it loads; it reads it once. */
export function setDevtoolsTheme(theme: "light" | "dark") {
  storePref("ui-theme", JSON.stringify(theme === "dark" ? "dark" : "default"));
}

function storedKeys(): string[] {
  try {
    return Array.from({ length: localStorage.length }, (_, i) => localStorage.key(i)).filter((k): k is string => !!k?.startsWith(PREFIX));
  } catch {
    return [];
  }
}

function prefs(): Record<string, string> {
  const out: Record<string, string> = {};
  for (const k of storedKeys()) {
    const v = localStorage.getItem(k);
    if (v !== null) out[k.slice(PREFIX.length)] = v;
  }
  return out;
}

function storePref(key: string, value: string | null) {
  if (key.length > MAX_KEY || (value !== null && value.length > MAX_VALUE)) return;
  try {
    if (value === null) return localStorage.removeItem(PREFIX + key);
    const others = storedKeys().reduce((n, k) => (k === PREFIX + key ? n : n + k.length + (localStorage.getItem(k)?.length ?? 0)), 0);
    if (others + PREFIX.length + key.length + value.length > MAX_STORED) return;
    localStorage.setItem(PREFIX + key, value);
  } catch {
    // Not kept.
  }
}

/** One of DevTools' own files: under its directory, by a plain path. */
export function devtoolsFile(path: unknown): path is string {
  return (
    typeof path === "string" &&
    path.startsWith(DEVTOOLS_DIR) &&
    /^[A-Za-z0-9_./@-]+$/.test(path) &&
    !path.split("/").some((s, i) => i > 0 && (s === "" || s.startsWith(".")))
  );
}

/** Forget DevTools' settings, its console history among them. */
export function clearDevtoolsStorage() {
  for (const k of storedKeys()) {
    try {
      localStorage.removeItem(k);
    } catch {
      // Nothing to reach.
    }
  }
}

registerSensitiveStateCleanup(clearDevtoolsStorage);

/**
 * Serve the DevTools in `frame`: when it says hello, give it its settings and a port, and for each socket it asks
 * for, open `socket()` and pass messages both ways. Returns what stops it all.
 */
export function hostDevtools(frame: HTMLIFrameElement, socket: () => string): () => void {
  let control: MessagePort | undefined;
  const sockets = new Set<{ ws: WebSocket; port: MessagePort }>();
  const closeAll = () => {
    control?.close();
    control = undefined;
    for (const s of sockets) {
      s.ws.close();
      s.port.close();
    }
    sockets.clear();
  };

  const connect = (port: MessagePort) => {
    if (sockets.size >= MAX_SOCKETS) {
      port.postMessage({ t: "close", code: 1013, reason: "too many DevTools sockets" });
      port.close();
      return;
    }
    const ws = new WebSocket(socket());
    const entry = { ws, port };
    sockets.add(entry);
    const end = (code: number, reason: string) => {
      if (!sockets.delete(entry)) return;
      port.postMessage({ t: "close", code, reason });
      port.close();
      ws.close();
    };
    ws.onopen = () => port.postMessage({ t: "open" });
    ws.onmessage = (e) => typeof e.data === "string" && port.postMessage({ t: "message", data: e.data });
    ws.onerror = () => port.postMessage({ t: "error" });
    ws.onclose = (e) => end(e.code, e.reason);
    port.onmessage = ({ data }) => {
      if (data?.t === "send" && typeof data.data === "string" && data.data.length <= MAX_COMMAND && ws.readyState === WebSocket.OPEN) ws.send(data.data);
      else if (data?.t === "close") end(1000, "");
    };
  };

  const readFile = async (port: MessagePort, id: number, path: unknown) => {
    let answer: { t: "file"; id: number; status?: number; type?: string; body?: ArrayBuffer } = { t: "file", id };
    if (devtoolsFile(path)) {
      try {
        const res = await fetch(path, { credentials: "omit", redirect: "error" });
        answer = { ...answer, status: res.status, type: res.headers.get("content-type") ?? "", body: await res.arrayBuffer() };
      } catch {
        // Not read: it fails there too.
      }
    }
    port.postMessage(answer, answer.body ? [answer.body] : []);
  };

  const onMessage = (e: MessageEvent) => {
    const win = frame.contentWindow;
    if (!win || e.source !== win || e.data?.anastroDevtools !== "hello") return;
    // A new hello is a new DevTools in the frame (it reloaded): it starts over.
    closeAll();
    const channel = new MessageChannel();
    control = channel.port1;
    control.onmessage = ({ data, ports }) => {
      if (data?.t === "connect" && ports[0]) connect(ports[0]);
      else if (data?.t === "pref" && typeof data.key === "string" && (typeof data.value === "string" || data.value === null)) storePref(data.key, data.value);
      else if (data?.t === "clear") clearDevtoolsStorage();
      else if (data?.t === "file" && typeof data.id === "number") void readFile(control!, data.id, data.path);
    };
    // The frame's origin is opaque, so it can't be named; it's the window that just said hello.
    win.postMessage({ anastroDevtools: "init", prefs: prefs() }, "*", [channel.port2]);
  };

  window.addEventListener("message", onMessage);
  return () => {
    window.removeEventListener("message", onMessage);
    closeAll();
  };
}
