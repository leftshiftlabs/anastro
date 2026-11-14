import { expect, test } from "@playwright/test";
import { readFileSync } from "node:fs";
import { createServer, type ServerResponse } from "node:http";
import type { AddressInfo } from "node:net";
import { extname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const dist = resolve(fileURLToPath(new URL("../dist", import.meta.url)));

function json(response: ServerResponse, value: unknown, status = 200) {
  response.statusCode = status;
  response.setHeader("content-type", "application/json");
  response.end(JSON.stringify(value));
}

function appServer() {
  let threadWrites = 0;
  let rejectedBindings = 0;
  const server = createServer((request, response) => {
    const path = new URL(request.url ?? "/", `http://${request.headers.host}`).pathname;
    const session = /(?:^|;\s*)anastro_session=([^;]+)/.exec(request.headers.cookie ?? "")?.[1];
    const account = session === "bob" ? "bob" : session === "alice" ? "alice" : undefined;
    const name = account === "bob" ? "Bob" : "Alice";
    const user = account === "bob" ? "u-bob" : "u-alice";
    const projectName = `${name} private project`;

    const publicPath =
      path === "/v1/auth/oidc/finish" ||
      path === "/v1/auth/web-logins" ||
      path === "/v1/auth/web-logins/complete" ||
      path === "/v1/auth/whoami" ||
      path === "/v1/auth/methods";
    if (account && path.startsWith("/v1/") && !publicPath && request.headers["x-anastro-account-binding"] !== `session:${account}`) {
      rejectedBindings++;
      json(
        response,
        {
          type: "urn:anastro:problem:account-changed",
          title: "Conflict",
          status: 409,
          detail: "the browser session changed; reload before continuing",
        },
        409,
      );
      return;
    }

    if (request.method === "POST" && path === "/v1/auth/oidc/finish") {
      response.setHeader("set-cookie", "anastro_session=bob; Path=/; HttpOnly; SameSite=Strict");
      json(response, { user: "u-bob", name: "Bob", return_to: "/" });
      return;
    }
    if (request.method === "POST" && path === "/v1/auth/web-logins") {
      json(response, { secret: "pending", code: "ABC-123", expires_at: "2030-01-01T00:00:00Z" }, 201);
      return;
    }
    if (request.method === "POST" && path === "/v1/auth/web-logins/complete") {
      json(response, { status: "pending" });
      return;
    }
    if (request.method === "POST" && path === "/v1/threads") {
      threadWrites++;
      json(response, { id: "unexpected" }, 201);
      return;
    }
    if (request.method === "GET" && path === "/v1/auth/whoami") {
      json(
        response,
        account
          ? {
              kind: "user",
              id: user,
              name,
              cluster_role: "cluster:admin",
              device: `session:${account}`,
              cluster_id: "browser-test",
            }
          : { kind: "anonymous" },
      );
      return;
    }
    if (request.method === "GET" && path === "/v1/auth/methods") {
      json(response, { passkeys: false, oidc: [], cloudflare_access: false });
      return;
    }
    if (request.method === "GET" && path === "/v1/orgs") {
      json(response, [{ id: `o-${account}`, name, personal: true, role: "owner", created_at: "2026-01-01T00:00:00Z" }]);
      return;
    }
    if (request.method === "GET" && path === "/v1/projects") {
      json(response, [{ id: "p1", org_id: `o-${account}`, name: projectName, created_at: "2026-01-01T00:00:00Z" }]);
      return;
    }
    if (request.method === "GET" && path === "/v1/version") {
      json(response, { version: "test", git_sha: null });
      return;
    }
    if (request.method === "GET" && (path === "/v1/threads" || path === "/v1/machines")) {
      json(response, []);
      return;
    }
    if (request.method === "GET" && path === "/v1/threads/defaults") {
      json(response, { access: "supervised", model: "gpt-5", effort: null });
      return;
    }
    if (path.startsWith("/v1/")) {
      json(response, { title: "Not Found", status: 404, detail: `no test route for ${path}` }, 404);
      return;
    }

    const asset = path.startsWith("/assets/") ? resolve(dist, `.${path}`) : resolve(dist, "index.html");
    if (!asset.startsWith(dist)) {
      response.statusCode = 404;
      response.end();
      return;
    }
    const types: Record<string, string> = {
      ".css": "text/css",
      ".js": "text/javascript",
      ".svg": "image/svg+xml",
      ".wasm": "application/wasm",
      ".woff2": "font/woff2",
    };
    try {
      response.setHeader("content-type", types[extname(asset)] ?? "text/html");
      response.end(readFileSync(asset));
    } catch {
      response.statusCode = 404;
      response.end();
    }
  });
  return { server, threadWrites: () => threadWrites, rejectedBindings: () => rejectedBindings };
}

type FailureMode =
  | "normal"
  | "security-error"
  | "quota-error"
  | "storage-unavailable"
  | "broadcast-unavailable"
  | "both-unavailable"
  | "lost-messages"
  | "remove-error";

const cases: { name: string; mode: FailureMode; immediate: boolean }[] = [
  { name: "the normal empty-draft path", mode: "normal", immediate: true },
  { name: "SecurityError from account signaling", mode: "security-error", immediate: true },
  { name: "QuotaExceededError from account signaling", mode: "quota-error", immediate: true },
  { name: "absent localStorage", mode: "storage-unavailable", immediate: true },
  { name: "unavailable BroadcastChannel", mode: "broadcast-unavailable", immediate: true },
  { name: "both transports unavailable", mode: "both-unavailable", immediate: false },
  { name: "lost BroadcastChannel and storage messages", mode: "lost-messages", immediate: false },
  { name: "SecurityError while removing the old draft", mode: "remove-error", immediate: true },
];

for (const scenario of cases) {
  test(`account replacement rejects cross-account work with ${scenario.name}`, async ({ context, page }) => {
    const app = appServer();
    await new Promise<void>((resolve) => app.server.listen(0, "127.0.0.1", resolve));
    const origin = `http://127.0.0.1:${(app.server.address() as AddressInfo).port}`;
    try {
      await context.addInitScript((mode: FailureMode) => {
        const signalKey = "anastro.account-change.v1";
        if (mode === "broadcast-unavailable" || mode === "both-unavailable") {
          Object.defineProperty(window, "BroadcastChannel", { configurable: true, value: undefined });
        } else if (mode === "lost-messages") {
          class DropBroadcastChannel extends EventTarget {
            constructor(readonly name: string) {
              super();
            }
            postMessage() {}
            close() {}
          }
          Object.defineProperty(window, "BroadcastChannel", { configurable: true, value: DropBroadcastChannel });
        }
        if (mode === "storage-unavailable" || mode === "both-unavailable") {
          Object.defineProperty(window, "localStorage", { configurable: true, value: undefined });
        } else if (mode === "security-error" || mode === "quota-error" || mode === "lost-messages") {
          const original = Storage.prototype.setItem;
          Object.defineProperty(Storage.prototype, "setItem", {
            configurable: true,
            value(key: string, value: string) {
              if (key === signalKey) {
                const name = mode === "quota-error" ? "QuotaExceededError" : "SecurityError";
                throw new DOMException("account signal blocked", name);
              }
              return original.call(this, key, value);
            },
          });
        }
        if (mode === "remove-error") {
          const original = Storage.prototype.removeItem;
          Object.defineProperty(Storage.prototype, "removeItem", {
            configurable: true,
            value(key: string) {
              if (key.startsWith("anastro.account-drafts.v1:")) {
                const state = window as typeof window & { storageRemoveFailures?: number };
                state.storageRemoveFailures = (state.storageRemoveFailures ?? 0) + 1;
                throw new DOMException("storage disabled", "SecurityError");
              }
              return original.call(this, key);
            },
          });
        }
      }, scenario.mode);
      await context.addCookies([{ name: "anastro_session", value: "alice", url: origin, httpOnly: true, sameSite: "Strict" }]);
      const replacement = await context.newPage();
      await Promise.all([page.goto(`${origin}/projects/p1`), replacement.goto(`${origin}/projects/p1`)]);
      await expect(page.getByText("Alice private project").first()).toBeVisible();
      await expect(replacement.getByText("Alice private project").first()).toBeVisible();
      const composer = page.getByRole("textbox", { name: "Message" });
      await expect(composer).toBeVisible();
      await composer.evaluate((element) => {
        (window as typeof window & { staleComposer?: Element }).staleComposer = element;
      });
      expect(
        await page.evaluate(() => {
          try {
            return Object.keys(localStorage).filter((key) => key.startsWith("anastro.account-drafts.v1"));
          } catch {
            return [];
          }
        }),
      ).toEqual([]);

      if (scenario.mode === "remove-error") {
        await replacement.evaluate(() => {
          window.history.pushState({}, "", "/sign-in/finish");
          window.dispatchEvent(new PopStateEvent("popstate"));
        });
      } else {
        await replacement.goto(`${origin}/sign-in/finish`);
      }
      await expect(replacement).toHaveURL(`${origin}/`);
      await expect(replacement.getByText("Bob private project").first()).toBeVisible();
      expect((await context.cookies(origin)).find((cookie) => cookie.name === "anastro_session")?.value).toBe("bob");
      if (scenario.mode === "remove-error") {
        expect(
          await replacement.evaluate(
            () => (window as typeof window & { storageRemoveFailures?: number }).storageRemoveFailures ?? 0,
          ),
        ).toBeGreaterThan(0);
      }

      if (scenario.immediate) {
        await expect(page).toHaveURL(`${origin}/sign-in`);
        await expect(page.getByText("Alice private project")).toHaveCount(0);
        await expect(page.getByRole("textbox", { name: "Message" })).toHaveCount(0);
      } else {
        await expect(page).toHaveURL(`${origin}/projects/p1`);
        await expect(page.getByText("Alice private project").first()).toBeVisible();
      }

      await page.evaluate(() => {
        const element = (window as typeof window & { staleComposer?: HTMLTextAreaElement }).staleComposer;
        if (!element) throw new Error("stale composer was not retained");
        element.value = "act with Bob's cookie";
        element.dispatchEvent(new InputEvent("input", { bubbles: true, inputType: "insertText", data: element.value }));
        element.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key: "Enter" }));
      });
      expect(app.threadWrites()).toBe(0);
      if (!scenario.immediate) {
        await expect.poll(() => app.rejectedBindings() > 0).toBe(true);
        await expect(page).toHaveURL(`${origin}/sign-in`);
      }
      await expect(page.getByText("Bob private project")).toHaveCount(0);

      // A retained DOM node cannot revive its detached React handler.
      await page.evaluate(() => {
        const element = (window as typeof window & { staleComposer?: HTMLTextAreaElement }).staleComposer;
        element?.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key: "Enter" }));
      });
      expect(app.threadWrites()).toBe(0);
      await replacement.close();
    } finally {
      app.server.closeAllConnections();
      await new Promise<void>((resolve) => app.server.close(() => resolve()));
    }
  });
}
