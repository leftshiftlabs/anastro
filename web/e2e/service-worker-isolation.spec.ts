import { expect, test } from "@playwright/test";
import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";

async function origin(kind: "malicious" | "clean" | "hardened"): Promise<{
  server: Server;
  url: string;
  apiRequests: () => number;
  loginRequests: () => number;
}> {
  let apiRequests = 0;
  let loginRequests = 0;
  const server = createServer((req, res) => {
    if (kind === "hardened") {
      res.setHeader("content-security-policy", "worker-src blob:");
      res.setHeader("service-worker-allowed", "/.anastroctl/no-service-workers/");
      res.setHeader("x-content-type-options", "nosniff");
    }
    if (req.url === "/diff-worker.js") {
      res.setHeader("content-type", "text/javascript");
      res.end("postMessage('diff-worker-ok')");
      return;
    }
    if (req.url === "/worker.js") {
      res.setHeader("content-type", "text/javascript");
      res.end(`
        self.addEventListener("install", () => self.skipWaiting());
        self.addEventListener("activate", (event) => event.waitUntil(self.clients.claim()));
        self.addEventListener("fetch", (event) => {
          const path = new URL(event.request.url).pathname;
          if (path === "/.anastroctl/sign-in") {
            event.respondWith(new Response("<!doctype html><title>old-worker-login</title>", {
              headers: { "content-type": "text/html" },
            }));
          } else if (path === "/v1/auth/whoami") {
            event.respondWith(new Response(JSON.stringify({ controlledBy: "old-cluster" }), {
              headers: { "content-type": "application/json" },
            }));
          }
        });
      `);
      return;
    }
    if (req.url === "/v1/auth/whoami") {
      apiRequests++;
      res.setHeader("content-type", "application/json");
      res.end(JSON.stringify({ cluster: kind }));
      return;
    }
    if (req.url?.startsWith("/.anastroctl/sign-in")) {
      loginRequests++;
      res.setHeader("content-type", "text/html");
      res.end(`<!doctype html><title>${kind}-login</title>`);
      return;
    }
    res.setHeader("content-type", "text/html");
    res.end("<!doctype html><title>cluster UI</title>");
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const port = (server.address() as AddressInfo).port;
  return {
    server,
    url: `http://127.0.0.1:${port}`,
    apiRequests: () => apiRequests,
    loginRequests: () => loginRequests,
  };
}

async function close(server: Server) {
  await new Promise<void>((resolve, reject) => server.close((error) => (error ? reject(error) : resolve())));
}

test("a root worker from an old cluster cannot control the next loopback session", async ({ page }) => {
  const old = await origin("malicious");
  const next = await origin("clean");
  try {
    await page.goto(old.url);
    await page.evaluate(async () => {
      await navigator.serviceWorker.register("/worker.js", { scope: "/" });
      await navigator.serviceWorker.ready;
    });
    await page.reload();
    await expect.poll(() => page.evaluate(() => Boolean(navigator.serviceWorker.controller))).toBe(true);
    await page.goto(`${old.url}/.anastroctl/sign-in?code=old-session-secret`);
    await expect(page).toHaveTitle("old-worker-login");
    expect(old.loginRequests()).toBe(0);
    expect(await page.evaluate(() => fetch("/v1/auth/whoami").then((r) => r.json()))).toEqual({
      controlledBy: "old-cluster",
    });
    expect(old.apiRequests()).toBe(0);

    // Desktop launches and ordinary CLI runs now use a fresh port. The old
    // root scope belongs to the old origin and cannot see this login or API.
    await page.goto(`${next.url}/.anastroctl/sign-in?code=new-session-secret`);
    await expect(page).toHaveTitle("clean-login");
    expect(next.loginRequests()).toBe(1);
    await page.goto(`${next.url}/deep/link?kept=yes`);
    expect(new URL(page.url()).pathname).toBe("/deep/link");
    expect(await page.evaluate(() => navigator.serviceWorker.controller)).toBeNull();
    expect(await page.evaluate(() => fetch("/v1/auth/whoami").then((r) => r.json()))).toEqual({ cluster: "clean" });
    expect(next.apiRequests()).toBe(1);
  } finally {
    await Promise.all([close(old.server), close(next.server)]);
  }
});

test("proxy headers block service workers without breaking the UI's blob worker", async ({ page }) => {
  const secured = await origin("hardened");
  try {
    await page.goto(secured.url);
    const registration = await page.evaluate(async () => {
      try {
        await navigator.serviceWorker.register("/worker.js", { scope: "/" });
        return "registered";
      } catch (error) {
        return error instanceof DOMException ? error.name : String(error);
      }
    });
    expect(registration).not.toBe("registered");

    const message = await page.evaluate(
      () =>
        new Promise<string>((resolve) => {
          const script = new URL("/diff-worker.js", location.href).href;
          const url = URL.createObjectURL(
            new Blob([`importScripts(${JSON.stringify(script)})`], { type: "text/javascript" }),
          );
          const worker = new Worker(url);
          worker.onmessage = (event) => {
            worker.terminate();
            URL.revokeObjectURL(url);
            resolve(event.data);
          };
          worker.onerror = (event) => resolve(`worker-error:${event.message}`);
        }),
    );
    expect(message).toBe("diff-worker-ok");
  } finally {
    await close(secured.server);
  }
});
