import { expect, test } from "@playwright/test";
import { createServer, type ServerResponse } from "node:http";
import { readFileSync } from "node:fs";
import type { AddressInfo } from "node:net";
import { extname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const dist = resolve(fileURLToPath(new URL("../dist", import.meta.url)));
const SIGNAL_KEY = "anastro.account-change.v1";

function json(response: ServerResponse, value: unknown, status = 200) {
  response.statusCode = status;
  response.setHeader("content-type", "application/json");
  response.end(JSON.stringify(value));
}

function appServer() {
  let threadWrites = 0;
  const server = createServer((request, response) => {
    const path = new URL(request.url ?? "/", `http://${request.headers.host}`)
      .pathname;
    const session = /(?:^|;\s*)anastro_session=([^;]+)/.exec(
      request.headers.cookie ?? "",
    )?.[1];
    const account =
      session === "bob" ? "bob" : session === "alice" ? "alice" : undefined;
    const name = account === "bob" ? "Bob" : "Alice";
    const user = account === "bob" ? "u-bob" : "u-alice";
    const projectName = `${name} private project`;

    if (request.method === "POST" && path === "/v1/auth/oidc/finish") {
      response.setHeader(
        "set-cookie",
        "anastro_session=bob; Path=/; HttpOnly; SameSite=Strict",
      );
      json(response, { user: "u-bob", name: "Bob", return_to: "/" });
      return;
    }
    if (request.method === "POST" && path === "/v1/auth/web-logins") {
      json(
        response,
        {
          secret: "pending",
          code: "ABC-123",
          expires_at: "2030-01-01T00:00:00Z",
        },
        201,
      );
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
      json(response, [
        {
          id: `o-${account}`,
          name,
          personal: true,
          role: "owner",
          created_at: "2026-01-01T00:00:00Z",
        },
      ]);
      return;
    }
    if (request.method === "GET" && path === "/v1/projects") {
      json(response, [
        {
          id: "p1",
          org_id: `o-${account}`,
          name: projectName,
          created_at: "2026-01-01T00:00:00Z",
        },
      ]);
      return;
    }
    if (request.method === "GET" && path === "/v1/version") {
      json(response, { version: "test", git_sha: null });
      return;
    }
    if (
      request.method === "GET" &&
      (path === "/v1/threads" || path === "/v1/machines")
    ) {
      json(response, []);
      return;
    }
    if (request.method === "GET" && path === "/v1/threads/defaults") {
      json(response, { access: "supervised", model: "gpt-5", effort: null });
      return;
    }
    if (path.startsWith("/v1/")) {
      json(
        response,
        {
          title: "Not Found",
          status: 404,
          detail: `no test route for ${path}`,
        },
        404,
      );
      return;
    }

    const asset = path.startsWith("/assets/")
      ? resolve(dist, `.${path}`)
      : resolve(dist, "index.html");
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
  return { server, threadWrites: () => threadWrites };
}

test("an account replacement survives throwing draft removal before stale handlers can run", async ({
  context,
  page,
}) => {
  const app = appServer();
  await new Promise<void>((resolve) =>
    app.server.listen(0, "127.0.0.1", resolve),
  );
  const origin = `http://127.0.0.1:${(app.server.address() as AddressInfo).port}`;
  try {
    await context.addCookies([
      {
        name: "anastro_session",
        value: "alice",
        url: origin,
        httpOnly: true,
        sameSite: "Strict",
      },
    ]);
    const replacement = await context.newPage();
    await Promise.all([
      page.goto(`${origin}/projects/p1`),
      replacement.goto(`${origin}/projects/p1`),
    ]);
    await expect(page.getByText("Alice private project").first()).toBeVisible();
    await expect(
      replacement.getByText("Alice private project").first(),
    ).toBeVisible();
    const composer = page.getByRole("textbox", { name: "Message" });
    await expect(composer).toBeVisible();
    await composer.evaluate((element) => {
      (window as typeof window & { staleComposer?: Element }).staleComposer =
        element;
    });
    await page.evaluate((signalKey) => {
      const state = window as typeof window & { accountSignals?: string[] };
      state.accountSignals = [];
      window.addEventListener("storage", (event) => {
        if (event.key === signalKey && event.newValue)
          state.accountSignals?.push(event.newValue);
      });
    }, SIGNAL_KEY);
    expect(
      await page.evaluate(() =>
        Object.keys(localStorage).filter((key) =>
          key.startsWith("anastro.account-drafts.v1"),
        ),
      ),
    ).toEqual([]);

    await replacement.evaluate(() => {
      const removeItem = Storage.prototype.removeItem;
      Storage.prototype.removeItem = function (key) {
        if (this === localStorage && key.startsWith("anastro.account-drafts.v1:")) {
          const state = window as typeof window & { storageRemoveFailures?: number };
          state.storageRemoveFailures = (state.storageRemoveFailures ?? 0) + 1;
          throw new DOMException("storage disabled", "SecurityError");
        }
        removeItem.call(this, key);
      };
      window.history.pushState({}, "", "/sign-in/finish");
      window.dispatchEvent(new PopStateEvent("popstate"));
    });

    await expect(replacement).toHaveURL(`${origin}/`);
    await expect(
      replacement.getByText("Bob private project").first(),
    ).toBeVisible();
    expect(
      await replacement.evaluate(
        () =>
          (window as typeof window & { storageRemoveFailures?: number })
            .storageRemoveFailures ?? 0,
      ),
    ).toBeGreaterThan(0);
    await expect(page).toHaveURL(`${origin}/sign-in`);
    await expect(page.getByText("Alice private project")).toHaveCount(0);
    await expect(page.getByRole("textbox", { name: "Message" })).toHaveCount(0);

    await expect
      .poll(() =>
        page.evaluate(
          () =>
            (window as typeof window & { accountSignals?: string[] })
              .accountSignals ?? [],
        ),
      )
      .toHaveLength(2);
    const signals = await page.evaluate(
      () =>
        (window as typeof window & { accountSignals?: string[] })
          .accountSignals ?? [],
    );
    expect(new Set(signals).size).toBe(2);
    expect(
      (await context.cookies(origin)).find(
        (cookie) => cookie.name === "anastro_session",
      )?.value,
    ).toBe("bob");

    await page.evaluate(() => {
      const element = (
        window as typeof window & { staleComposer?: HTMLTextAreaElement }
      ).staleComposer;
      if (!element) throw new Error("stale composer was not retained");
      element.value = "act with Bob's cookie";
      element.dispatchEvent(
        new InputEvent("input", {
          bubbles: true,
          inputType: "insertText",
          data: element.value,
        }),
      );
      element.dispatchEvent(
        new KeyboardEvent("keydown", { bubbles: true, key: "Enter" }),
      );
    });
    expect(app.threadWrites()).toBe(0);
    await replacement.close();
  } finally {
    app.server.closeAllConnections();
    await new Promise<void>((resolve) => app.server.close(() => resolve()));
  }
});
