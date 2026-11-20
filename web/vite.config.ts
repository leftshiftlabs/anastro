import { execSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vitest/config";

const apid = process.env.ANASTRO_API ?? "http://127.0.0.1:7443";

/** The commit this UI is built from: Nix passes it (nix/web.nix); otherwise git, `-dirty` with uncommitted changes. */
function gitSha(): string | null {
  if (process.env.ANASTRO_GIT_SHA) return process.env.ANASTRO_GIT_SHA;
  try {
    const git = (args: string) => execSync(`git ${args}`, { stdio: ["ignore", "pipe", "ignore"] }).toString().trim();
    return git("rev-parse HEAD") + (git("status --porcelain --untracked-files=no") ? "-dirty" : "");
  } catch {
    return null;
  }
}

export default defineConfig({
  define: { __ANASTRO_UI_SHA__: JSON.stringify(gitSha()) },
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
