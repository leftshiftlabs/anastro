import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { clearSensitiveAccountBinding, resetSensitiveUiState, setSensitiveAccountBinding } from "./account-generation";
import { clearDevtoolsStorage, devtoolsFile, devtoolsSocketUrl, hostDevtools, setDevtoolsTheme } from "./devtools";
import { DEVTOOLS_FRONTEND } from "./devtools-frontend";

const at = (href: string) => new URL(href) as unknown as Location;
const tick = () => new Promise((r) => setTimeout(r, 10));

class FakeSocket {
  static all: FakeSocket[] = [];
  readyState = 0;
  sent: string[] = [];
  onopen?: () => void;
  onmessage?: (e: { data: unknown }) => void;
  onerror?: () => void;
  onclose?: (e: { code: number; reason: string }) => void;
  constructor(readonly url: string) {
    FakeSocket.all.push(this);
  }
  send(d: string) {
    this.sent.push(d);
  }
  close() {
    if (this.readyState === 3) return;
    this.readyState = 3;
    this.onclose?.({ code: 1000, reason: "" });
  }
  open() {
    this.readyState = 1;
    this.onopen?.();
  }
}

/** A frame whose window records what the app posts it, and can say things to the app. */
function fakeFrame() {
  const posted: { msg: { anastroDevtools: string; prefs: Record<string, string> }; origin: string; port: MessagePort }[] = [];
  const win = { postMessage: (msg: never, origin: string, transfer: MessagePort[]) => posted.push({ msg, origin, port: transfer[0]! }) };
  const frame = { contentWindow: win } as unknown as HTMLIFrameElement;
  const say = (data: unknown, source: unknown = win) => {
    const e = new MessageEvent("message", { data });
    Object.defineProperty(e, "source", { value: source });
    window.dispatchEvent(e);
  };
  return { frame, posted, say };
}

beforeEach(() => {
  FakeSocket.all = [];
  vi.stubGlobal("WebSocket", Object.assign(FakeSocket, { OPEN: 1 }));
});
afterEach(() => {
  vi.unstubAllGlobals();
  clearSensitiveAccountBinding();
  clearDevtoolsStorage();
  localStorage.clear();
});

test("the page's own socket, wss behind https, with the account binding", () => {
  expect(devtoolsSocketUrl("m1", "0B1C2D3E4F5A6B7C8D9E0F1A2B3C4D5E", at("https://anastro.example:8443/x"))).toBe(
    "wss://anastro.example:8443/v1/machines/m1/browser/pages/0B1C2D3E4F5A6B7C8D9E0F1A2B3C4D5E",
  );
  setSensitiveAccountBinding("session:abc");
  const url = new URL(devtoolsSocketUrl("m1", "AB", at("http://127.0.0.1:7480/")));
  expect(url.protocol).toBe("ws:");
  expect(url.searchParams.get("anastro_account_binding")).toBe("session:abc");
});

test("DevTools gets its settings and the page's socket, through a port, and nothing else", async () => {
  localStorage.setItem("anastro.ui", "{}");
  setDevtoolsTheme("dark");
  const { frame, posted, say } = fakeFrame();
  const stop = hostDevtools(frame, () => "wss://a.example/v1/machines/m1/browser/pages/AB");

  say({ anastroDevtools: "hello" }, {});
  expect(posted).toHaveLength(0);
  say({ anastroDevtools: "hello" });
  expect(posted).toHaveLength(1);
  expect(posted[0]!.msg).toEqual({ anastroDevtools: "init", prefs: { "ui-theme": '"dark"' } });
  const control = posted[0]!.port;

  const channel = new MessageChannel();
  const received: unknown[] = [];
  channel.port1.onmessage = (e) => received.push(e.data);
  control.postMessage({ t: "connect" }, [channel.port2]);
  await tick();
  const ws = FakeSocket.all[0]!;
  expect(ws.url).toBe("wss://a.example/v1/machines/m1/browser/pages/AB");
  ws.open();
  ws.onmessage?.({ data: '{"method":"Runtime.consoleAPICalled"}' });
  ws.onmessage?.({ data: new ArrayBuffer(4) });
  channel.port1.postMessage({ t: "send", data: '{"id":1,"method":"Runtime.enable"}' });
  await tick();
  expect(received).toEqual([{ t: "open" }, { t: "message", data: '{"method":"Runtime.consoleAPICalled"}' }]);
  expect(ws.sent).toEqual(['{"id":1,"method":"Runtime.enable"}']);

  channel.port1.postMessage({ t: "close" });
  await tick();
  expect(ws.readyState).toBe(3);

  // A few sockets at once, no more.
  for (let i = 0; i < 6; i++) control.postMessage({ t: "connect" }, [new MessageChannel().port2]);
  await tick();
  expect(FakeSocket.all.filter((s) => s.readyState !== 3)).toHaveLength(4);

  stop();
  expect(FakeSocket.all.every((s) => s.readyState === 3)).toBe(true);
  channel.port1.close();
});

test("its settings stay under devtools:, bounded, and go at sign-out", async () => {
  localStorage.setItem("anastro.ui", "{}");
  const { frame, posted, say } = fakeFrame();
  const stop = hostDevtools(frame, () => "wss://a.example/x");
  say({ anastroDevtools: "hello" });
  const control = posted[0]!.port;
  control.postMessage({ t: "pref", key: "consoleHistory", value: '["secret"]' });
  control.postMessage({ t: "pref", key: "huge", value: "x".repeat(300 << 10) });
  control.postMessage({ t: "pref", key: "k".repeat(300), value: "1" });
  control.postMessage({ t: "pref", key: "anastro.ui", value: "pwned" });
  await tick();
  expect(localStorage.getItem("devtools:consoleHistory")).toBe('["secret"]');
  expect(localStorage.getItem("devtools:huge")).toBeNull();
  expect(localStorage.getItem("anastro.ui")).toBe("{}");
  expect(localStorage.getItem("devtools:anastro.ui")).toBe("pwned");

  control.postMessage({ t: "pref", key: "consoleHistory", value: null });
  await tick();
  expect(localStorage.getItem("devtools:consoleHistory")).toBeNull();

  setDevtoolsTheme("light");
  expect(localStorage.getItem("devtools:ui-theme")).toBe('"default"');
  resetSensitiveUiState();
  expect(localStorage.getItem("devtools:ui-theme")).toBeNull();
  expect(localStorage.getItem("devtools:anastro.ui")).toBeNull();
  expect(localStorage.getItem("anastro.ui")).toBe("{}");
  stop();
});

test("it may read its own files, by plain paths, without credentials, and nothing else", async () => {
  const dir = DEVTOOLS_FRONTEND.slice(0, DEVTOOLS_FRONTEND.lastIndexOf("/") + 1);
  expect(devtoolsFile(`${dir}core/i18n/locales/en-US.json`)).toBe(true);
  for (const path of ["/v1/auth/whoami", `${dir}../../v1/auth/whoami`, `${dir}a/%2e%2e/b`, `${dir}a//b`, `${dir}.x`, `${dir}a?b`, "/devtools/1/x.js", 7])
    expect(devtoolsFile(path), String(path)).toBe(false);

  const fetches: [string, RequestInit][] = [];
  vi.stubGlobal("fetch", async (path: string, init: RequestInit) => {
    fetches.push([path, init]);
    return new Response('{"a":1}', { status: 200, headers: { "content-type": "application/json" } });
  });
  const { frame, posted, say } = fakeFrame();
  const stop = hostDevtools(frame, () => "wss://a.example/x");
  say({ anastroDevtools: "hello" });
  const control = posted[0]!.port;
  const answers: { id: number; status?: number; type?: string; body?: ArrayBuffer }[] = [];
  control.onmessage = (e) => answers.push(e.data);
  control.postMessage({ t: "file", id: 1, path: `${dir}core/i18n/locales/en-US.json` });
  control.postMessage({ t: "file", id: 2, path: "/v1/auth/whoami" });
  await tick();
  await tick();
  expect(fetches).toEqual([[`${dir}core/i18n/locales/en-US.json`, { credentials: "omit", redirect: "error" }]]);
  const one = answers.find((a) => a.id === 1)!;
  expect(one.status).toBe(200);
  expect(new TextDecoder().decode(one.body)).toBe('{"a":1}');
  expect(answers.find((a) => a.id === 2)).toEqual({ t: "file", id: 2 });
  stop();
  control.close();
});
