import { defineConfig } from "@playwright/test";

// Browser-only security checks. Unlike the full e2e configuration, these
// tests bring up their own loopback origins and need no database or services.
export default defineConfig({
  testDir: "e2e",
  testMatch: [
    "account-isolation.spec.ts",
    "passkey-origin-continuity.spec.ts",
    "service-worker-isolation.spec.ts",
  ],
  timeout: 15_000,
  workers: 1,
  reporter: "list",
  use: {
    channel: process.env.E2E_CHANNEL ?? "chrome",
    trace: "retain-on-failure",
  },
});
