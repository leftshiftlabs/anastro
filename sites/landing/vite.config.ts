import { readdirSync, readFileSync } from "node:fs";
import { cloudflare } from "@cloudflare/vite-plugin";
import tailwindcss from "@tailwindcss/vite";
import { tanstackRouter } from "@tanstack/router-plugin/vite";
import react from "@vitejs/plugin-react";
import { defineConfig, type Plugin } from "vite";

// The config JSON Schemas (`just codegen` writes them to schema/), served at
// anastro.dev/schema/<name>.json for editors.
function schemas(): Plugin {
  const dir = new URL("../../schema/", import.meta.url);
  const names = () => readdirSync(dir).filter((n) => n.endsWith(".json"));
  return {
    name: "anastro-schemas",
    configureServer(server) {
      server.middlewares.use("/schema", (req, res, next) => {
        const name = req.url?.slice(1);
        if (!name || !names().includes(name)) return next();
        res.setHeader("Content-Type", "application/json");
        res.end(readFileSync(new URL(name, dir)));
      });
    },
    applyToEnvironment: (env) => env.name === "client",
    generateBundle() {
      for (const name of names()) {
        this.emitFile({
          type: "asset",
          fileName: `schema/${name}`,
          source: readFileSync(new URL(name, dir)),
        });
      }
    },
  };
}

export default defineConfig({
  plugins: [
    tanstackRouter({ target: "react", autoCodeSplitting: true }),
    react(),
    tailwindcss(),
    cloudflare(),
    schemas(),
  ],
  // web/ (the product UI) has 5173.
  server: { port: 5174 },
});
