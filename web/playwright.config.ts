import { defineConfig } from "@playwright/test";

// `just web-e2e`: the smoke test against a local apid serving the built UI
// (e2e/stack.ts). Uses the installed Chrome unless E2E_CHANNEL says otherwise
// (`chromium` for Playwright's own, after `playwright install chromium`).
export default defineConfig({
  testDir: "e2e",
  globalSetup: "./e2e/stack.ts",
  timeout: 60_000,
  workers: 1,
  reporter: "list",
  use: {
    baseURL: `http://127.0.0.1:${process.env.E2E_APID_PORT ?? 7543}`,
    channel: process.env.E2E_CHANNEL ?? "chrome",
    trace: "retain-on-failure",
    screenshot: "only-on-failure",
  },
});
