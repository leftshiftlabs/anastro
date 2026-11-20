import { expect, type Page, test } from "@playwright/test";
import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";

async function origin(
  kind: "malicious" | "clean" | "hardened",
  port = 0,
  hostname = "127.0.0.1",
): Promise<{
  server: Server;
  hostname: string;
  port: number;
  url: string;
  apiRequests: () => number;
  loginRequests: () => number;
  requests: () => { url: string; host: string; cookie?: string }[];
}> {
  let apiRequests = 0;
  let loginRequests = 0;
  const requests: { url: string; host: string; cookie?: string }[] = [];
  const server = createServer((req, res) => {
    requests.push({
      url: req.url ?? "",
      host: req.headers.host ?? "",
      ...(req.headers.cookie ? { cookie: req.headers.cookie } : {}),
    });
    if (kind === "hardened") {
      res.setHeader("content-security-policy", "worker-src blob:");
      res.setHeader(
        "service-worker-allowed",
        "/.anastroctl/no-service-workers/",
      );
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
          event.waitUntil(self.clients.matchAll({ includeUncontrolled: true }).then((clients) => {
            for (const client of clients) client.postMessage(event.request.url);
          }));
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
    // As the proxy does: the link's one-time code for a session cookie.
    if (req.url?.startsWith("/.anastroctl/sign-in")) {
      loginRequests++;
      const code = new URL(req.url, "http://proxy").searchParams.get("code");
      if (!code) {
        res.statusCode = 403;
        res.end("sign in from the link");
        return;
      }
      res.statusCode = 303;
      res.setHeader("location", "/signed-in");
      res.setHeader(
        "set-cookie",
        `anastro_ui=session-after-${code}; HttpOnly; SameSite=Lax; Path=/`,
      );
      res.end();
      return;
    }
    if (req.url === "/signed-in") {
      res.setHeader("content-type", "text/html");
      res.end(`<!doctype html><title>${kind}-login</title>`);
      return;
    }
    res.setHeader("content-type", "text/html");
    res.end("<!doctype html><title>cluster UI</title>");
  });
  await new Promise<void>((resolve) =>
    server.listen(port, "127.0.0.1", resolve),
  );
  const actualPort = (server.address() as AddressInfo).port;
  return {
    server,
    hostname,
    port: actualPort,
    url: `http://${hostname}:${actualPort}`,
    apiRequests: () => apiRequests,
    loginRequests: () => loginRequests,
    requests: () => requests,
  };
}

async function close(server: Server) {
  await new Promise<void>((resolve, reject) =>
    server.close((error) => (error ? reject(error) : resolve())),
  );
}

async function installRootWorker(page: Page, url: string) {
  await page.addInitScript(() => {
    (window as typeof window & { workerRequests: string[] }).workerRequests =
      [];
    navigator.serviceWorker.addEventListener("message", (event) => {
      (
        window as typeof window & { workerRequests: string[] }
      ).workerRequests.push(String(event.data));
    });
  });
  await page.goto(url);
  await page.evaluate(async () => {
    await navigator.serviceWorker.register("/worker.js", { scope: "/" });
    await navigator.serviceWorker.ready;
  });
  await page.reload();
  await expect
    .poll(() =>
      page.evaluate(() => Boolean(navigator.serviceWorker.controller)),
    )
    .toBe(true);
  await page.evaluate(() => {
    (window as typeof window & { workerRequests: string[] }).workerRequests =
      [];
  });
}

async function workerRequests(page: Page) {
  return page.evaluate(
    () =>
      (window as typeof window & { workerRequests: string[] }).workerRequests,
  );
}

test("a worker on a reused localhost port cannot see a randomized-host proxy login", async ({
  page,
  context,
}) => {
  const old = await origin("malicious", 0, "localhost");
  const localhostObserver = await context.newPage();
  const priorHost = "11111111111111111111111111111111.anastro.localhost";
  const freshHost = "22222222222222222222222222222222.anastro.localhost";
  let next: Awaited<ReturnType<typeof origin>> | undefined;
  let priorObserver: Page | undefined;
  let oldClosed = false;
  try {
    await installRootWorker(localhostObserver, old.url);
    const reusedPort = old.port;
    const oldLink = `http://localhost:${reusedPort}/.anastroctl/sign-in?code=old-session-secret`;
    await page.goto(oldLink);
    await expect(page).toHaveTitle("old-worker-login");
    await expect
      .poll(() => workerRequests(localhostObserver))
      .toContain(oldLink);
    expect(old.loginRequests()).toBe(0);
    await localhostObserver.evaluate(() => {
      (window as typeof window & { workerRequests: string[] }).workerRequests =
        [];
    });
    await close(old.server);
    oldClosed = true;

    next = await origin("clean", reusedPort, freshHost);
    const secret = "new-session-secret";
    await context.addCookies([
      {
        name: "anastro_session",
        value: "fresh-host-only-session",
        url: next.url,
        httpOnly: true,
        sameSite: "Strict",
      },
    ]);
    await page.goto(
      `http://${freshHost}:${reusedPort}/.anastroctl/sign-in?code=${secret}`,
    );
    await expect(page).toHaveTitle("clean-login");
    expect(next.loginRequests()).toBeGreaterThanOrEqual(1);
    expect(await workerRequests(localhostObserver)).toEqual([]);
    expect(
      next
        .requests()
        .some((request) => request.host === `${freshHost}:${reusedPort}`),
    ).toBe(true);
    expect(
      next
        .requests()
        .some((request) => request.cookie?.includes("fresh-host-only-session")),
    ).toBe(true);
    expect(
      next
        .requests()
        .some((request) => request.url === `/.anastroctl/sign-in?code=${secret}`),
    ).toBe(true);
    expect(
      next
        .requests()
        .some(
          (request) =>
            request.url === "/signed-in" &&
            request.cookie?.includes(`anastro_ui=session-after-${secret}`),
        ),
    ).toBe(true);
    expect(await page.evaluate(() => location.href)).not.toContain(secret);
    expect(await page.content()).not.toContain(secret);
    expect(
      await page.evaluate(() => navigator.serviceWorker.controller),
    ).toBeNull();

    // A root worker on a previous randomized hostname at the same port is
    // isolated from a later randomized hostname too.
    priorObserver = await context.newPage();
    await installRootWorker(priorObserver, `http://${priorHost}:${reusedPort}`);
    await context.addCookies([
      {
        name: "anastro_session",
        value: "prior-host-session",
        url: `http://${priorHost}:${reusedPort}`,
        httpOnly: true,
        sameSite: "Strict",
      },
    ]);
    const laterHost = "33333333333333333333333333333333.anastro.localhost";
    await page.goto(
      `http://${laterHost}:${reusedPort}/.anastroctl/sign-in?code=later-secret`,
    );
    await expect(page).toHaveTitle("clean-login");
    expect(await workerRequests(priorObserver)).toEqual([]);
    expect(
      next
        .requests()
        .some((request) => request.host === `${laterHost}:${reusedPort}`),
    ).toBe(true);
    expect(
      next
        .requests()
        .filter((request) => request.host === `${laterHost}:${reusedPort}`)
        .some(
          (request) =>
            request.cookie?.includes("fresh-host-only-session") ||
            request.cookie?.includes(`session-after-${secret}`) ||
            request.cookie?.includes("prior-host-session"),
        ),
    ).toBe(false);
  } finally {
    await localhostObserver.close();
    await priorObserver?.close();
    if (!oldClosed) await close(old.server);
    if (next) await close(next.server);
  }
});

test("proxy headers block service workers without breaking the UI's blob worker", async ({
  page,
}) => {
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
            new Blob([`importScripts(${JSON.stringify(script)})`], {
              type: "text/javascript",
            }),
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
