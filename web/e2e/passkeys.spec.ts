import { expect, test } from "@playwright/test";
import { PORT, sql } from "./stack";

// Passkeys are for a hostname, so this runs at localhost rather than 127.0.0.1.
const UI = `http://localhost:${PORT}`;

test("register a passkey, confirm it's you with it, and sign in with it", async ({ page }) => {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));

  // A platform authenticator that holds discoverable credentials and verifies the user.
  const cdp = await page.context().newCDPSession(page);
  await cdp.send("WebAuthn.enable");
  await cdp.send("WebAuthn.addVirtualAuthenticator", {
    options: {
      protocol: "ctap2",
      transport: "internal",
      hasResidentKey: true,
      hasUserVerification: true,
      isUserVerified: true,
      automaticPresenceSimulation: true,
    },
  });

  // Signed in by a device's code (what `anastroctl sessions approve` does).
  await page.goto(`${UI}/`);
  await expect(page).toHaveURL(/\/sign-in$/);
  await expect(page.getByRole("button", { name: /Sign in with a passkey/ })).toBeVisible();
  const code = (await page.getByTestId("login-code").textContent())!.trim().replace("-", "");
  sql(
    `update auth.web_logins set approved_by = (select id from auth.users where name = 'admin'), ` +
      `approved_via = 'e2e', approved_at = now() where code = '${code}'`,
  );
  await expect(page).toHaveURL(`${UI}/`, { timeout: 10_000 });

  // A passkey, from Settings.
  const nav = page.getByRole("complementary", { name: "Navigation" });
  await nav.getByRole("link", { name: "Settings" }).click();
  await page.getByRole("textbox", { name: "Passkey name" }).fill("Virtual key");
  await page.getByRole("button", { name: "Add a passkey" }).click();
  await expect(page.getByTestId("passkey-Virtual key")).toContainText("localhost");
  expect(sql("select count(*) from auth.passkeys")).toBe("1");

  // Minutes later, approving another browser wants a fresh sign-in: the
  // passkey confirms it, and the approval goes through.
  const login = await (
    await fetch(`${UI}/v1/auth/web-logins`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ name: "Firefox on e2e" }),
    })
  ).json();
  sql("update auth.web_sessions set auth_at = now() - interval '10 minutes' where revoked_at is null");
  await page.getByRole("textbox", { name: "Code" }).fill(login.code);
  await page.getByRole("button", { name: "Approve browser" }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("Confirm it's you");
  await dialog.getByRole("button", { name: /Use a passkey/ }).click();
  await expect(dialog).toContainText("Confirmed");
  await dialog.getByRole("button", { name: "OK" }).click();
  await page.getByRole("button", { name: "Approve browser" }).click();
  await expect(page.getByText("Approved browser Firefox on e2e.")).toBeVisible();
  expect(sql("select auth_method from auth.web_sessions where revoked_at is null and name like 'Chrome%'")).toBe(
    "passkey",
  );

  // Signed out, the passkey alone signs back in: no username.
  await nav.getByRole("button", { name: /Sign out/ }).click();
  await expect(page).toHaveURL(/\/sign-in$/);
  await page.getByRole("button", { name: /Sign in with a passkey/ }).click();
  await expect(page).toHaveURL(`${UI}/`, { timeout: 10_000 });
  await expect(nav.getByRole("button", { name: /Sign out/ })).toBeVisible();
  expect(sql("select approved_by from auth.web_sessions where revoked_at is null")).toBe("passkey:Virtual key");

  await nav.getByRole("button", { name: /Sign out/ }).click();
  await expect(page).toHaveURL(/\/sign-in$/);
  sql("update auth.web_sessions set revoked_at = now() where revoked_at is null");
  expect(errors).toEqual([]);
});
