import { defineConfig } from "@playwright/test";

const UI_HOST = process.env.E2E_UI_HOST ?? "ui.anastro.test";
const UI_TLS_PORT = process.env.E2E_UI_TLS_PORT ?? "7544";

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
    baseURL: `https://${UI_HOST}`,
    channel: process.env.E2E_CHANNEL ?? "chrome",
    ignoreHTTPSErrors: true,
    launchOptions: {
      args: [`--host-resolver-rules=MAP ${UI_HOST} 127.0.0.1:${UI_TLS_PORT}`],
    },
    trace: "retain-on-failure",
    screenshot: "only-on-failure",
  },
});
