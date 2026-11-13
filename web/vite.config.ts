import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vitest/config";

const apid = process.env.ANASTRO_API ?? "http://127.0.0.1:7443";

export default defineConfig({
  assetsInclude: ["**/*.wasm"],
  plugins: [react(), tailwindcss(), {
    name: "terminal-licenses",
    generateBundle() {
      for (const [name, path] of [
        ["t3-code", "LICENSE"],
        ["ghostty", "vendor/LICENSE"],
        ["symbols-nerd-font", "fonts/LICENSE"],
      ]) {
        this.emitFile({ type: "asset", fileName: `licenses/${name}.txt`, source: readFileSync(new URL(`./src/terminal/ghostty/${path}`, import.meta.url), "utf8") });
      }
    },
  }],
  resolve: { alias: { "@": fileURLToPath(new URL("./src", import.meta.url)) } },
  server: {
    proxy: {
      // `ws` for machine terminals (§15.3).
      "/v1": { target: apid, ws: true },
      "/api": apid,
      "/healthz": apid,
      "/.anastroctl": apid,
    },
  },
  test: {
    environment: "jsdom",
    globals: true,
    setupFiles: ["./src/test-setup.ts"],
    include: ["src/**/*.test.{ts,tsx}"],
    testTimeout: 15_000,
  },
});
