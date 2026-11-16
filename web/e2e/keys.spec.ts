import { execFileSync } from "node:child_process";
import { expect, test } from "@playwright/test";
import { anastroctl, signIn, sql } from "./stack";

/** `anastroctl api get <path>` as the API key `secret`, or null if it's refused. */
function asKey(secret: string, path: string): unknown {
  try {
    const out = execFileSync(anastroctl, ["--anastroconfig", process.env.E2E_CLIENT_FILE!, "api", "get", path], {
      encoding: "utf8",
      env: { ...process.env, ANASTRO_KEY: secret },
      stdio: ["ignore", "pipe", "pipe"],
    });
    return JSON.parse(out);
  } catch {
    return null;
  }
}

test("make an API key in Settings, reach the cluster with it, and revoke it", async ({ page }) => {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await signIn(page);

  const nav = page.getByRole("complementary", { name: "Navigation" });
  await nav.getByRole("link", { name: "Settings" }).click();
  await page.getByRole("link", { name: "API keys" }).click();
  await expect(page.getByText("No API keys.")).toBeVisible();
  await page.getByRole("button", { name: "New key" }).click();
  const make = page.getByRole("dialog");
  await make.getByRole("textbox", { name: "Key name" }).fill("ci");
  await make.getByRole("combobox", { name: "Expires in" }).click();
  await page.getByRole("option", { name: "7 days" }).click();
  await make.getByRole("switch", { name: "Read-only" }).click();
  await make.getByRole("button", { name: "Create key" }).click();
  const secret = (await page.getByTestId("new-key").textContent())!.trim();
  expect(secret).toMatch(/^anastro_sk_[a-z2-7]{52}$/);
  await expect(page.getByTestId("key-ci")).toBeVisible();
  // Only the public key is kept.
  expect(sql(`select count(*) from auth.api_keys where name = 'ci' and length(endpoint_id) = 64`)).toBe("1");

  // The key is the admin, once the nodes have it in their enrolled set.
  await expect.poll(() => asKey(secret, "/v1/auth/whoami"), { timeout: 15_000 }).toMatchObject({ kind: "user", name: "admin" });

  // Shown once: a reload lists it without the secret.
  await page.reload();
  await expect(page.getByTestId("key-ci")).toBeVisible();
  await expect(page.getByTestId("new-key")).toHaveCount(0);

  await page.getByTestId("key-ci").getByRole("button", { name: "Revoke" }).click();
  await page.getByRole("dialog", { name: "Revoke ci?" }).getByRole("button", { name: "Revoke" }).click();
  await expect(page.getByText("No API keys.")).toBeVisible();
  // This stack's node admits any key (`--iroh-allow-any`), so the revoked key
  // still connects, and the gate takes it for nobody.
  await expect.poll(() => asKey(secret, "/v1/auth/whoami"), { timeout: 15_000 }).toMatchObject({ kind: "anonymous" });
  expect(errors).toEqual([]);
});
