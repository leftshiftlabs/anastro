import { defineConfig } from "@playwright/test";

// `just web-e2e`: browser tests against a local machined and apid serving the
// built UI, signed in through `anastroctl ui` (e2e/stack.ts). Uses the
// installed Chrome unless E2E_CHANNEL says otherwise (`chromium` for
// Playwright's own, after `playwright install chromium`).
export default defineConfig({
  testDir: "e2e",
  globalSetup: "./e2e/stack.ts",
  timeout: 60_000,
  workers: 1,
  reporter: "list",
  use: {
    channel: process.env.E2E_CHANNEL ?? "chrome",
    trace: "retain-on-failure",
    screenshot: "only-on-failure",
  },
});
