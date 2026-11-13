import { afterEach, describe, expect, it, vi } from "vitest";

type Global = { __TAURI_INTERNALS__?: { invoke: (cmd: string, args?: unknown) => Promise<unknown> } };

async function load(invoke?: (cmd: string, args?: unknown) => Promise<unknown>) {
  vi.resetModules();
  (globalThis as Global).__TAURI_INTERNALS__ = invoke && { invoke };
  return (await import("./desktop")).desktop;
}

afterEach(() => {
  delete (globalThis as Global).__TAURI_INTERNALS__;
});

describe("desktop", () => {
  it("is null in a browser", async () => {
    expect(await load()).toBeNull();
  });

  it("sends notifications and the count to the app", async () => {
    const invoke = vi.fn(async (_cmd: string, _args?: unknown): Promise<unknown> => null);
    const app = await load(invoke);
    app?.notify("Approval needed", "Fix flaky auth test", "/projects/p/threads/t");
    app?.setWaiting(2);
    expect(invoke.mock.calls).toEqual([
      ["notify", { title: "Approval needed", body: "Fix flaky auth test", path: "/projects/p/threads/t" }],
      ["set_waiting", { count: 2 }],
    ]);
  });

  it("takes a link waiting at start, and each one the app announces", async () => {
    const links = ["/projects/p/threads/t", null, "/settings"];
    const invoke = vi.fn(async (_cmd: string, _args?: unknown): Promise<unknown> => links.shift() ?? null);
    const app = await load(invoke);
    const go = vi.fn();
    const stop = app?.onLink(go);
    await vi.waitFor(() => expect(go).toHaveBeenCalledWith("/projects/p/threads/t"));
    window.dispatchEvent(new Event("anastro:link"));
    window.dispatchEvent(new Event("anastro:link"));
    await vi.waitFor(() => expect(go).toHaveBeenCalledWith("/settings"));
    expect(go).toHaveBeenCalledTimes(2);
    stop?.();
    window.dispatchEvent(new Event("anastro:link"));
    expect(invoke).toHaveBeenCalledTimes(3);
  });

  it("refreshes after native recovery without navigating or taking a link", async () => {
    const invoke = vi.fn(async (): Promise<unknown> => null);
    const app = await load(invoke);
    const refresh = vi.fn();
    const stop = app?.onReconnect(refresh);
    window.dispatchEvent(new Event("anastro:reconnected"));
    expect(refresh).toHaveBeenCalledTimes(1);
    expect(invoke).not.toHaveBeenCalled();
    stop?.();
    window.dispatchEvent(new Event("anastro:reconnected"));
    expect(refresh).toHaveBeenCalledTimes(1);
  });
});
