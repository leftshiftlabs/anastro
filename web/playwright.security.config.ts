import { defineConfig } from "@playwright/test";

// Browser-only proxy security checks. Unlike the full e2e configuration,
// these tests bring up their own loopback origins and need no database or
// Anastro services.
export default defineConfig({
  testDir: "e2e",
  testMatch: "service-worker-isolation.spec.ts",
  timeout: 15_000,
  workers: 1,
  reporter: "list",
  use: {
    channel: process.env.E2E_CHANNEL ?? "chrome",
    trace: "retain-on-failure",
  },
});
