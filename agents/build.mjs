import { build } from "esbuild";
import { createRequire } from "node:module";
import { copyFile, chmod } from "node:fs/promises";

await build({
  entryPoints: ["src/main.ts"], bundle: true, platform: "node", format: "esm", target: "node22", outfile: "dist/main.js",
  banner: { js: "import { createRequire } from 'node:module'; const require = createRequire(import.meta.url);" },
});
// Ship the SDK's matching Claude Code executable beside the bundled adapter.
const sdkRequire = createRequire(import.meta.resolve("@anthropic-ai/claude-agent-sdk"));
const musl = process.platform === "linux" && !process.report.getReport().header.glibcVersionRuntime;
const platform = `${process.platform}-${process.arch}${musl ? "-musl" : ""}`;
const binary = sdkRequire.resolve(`@anthropic-ai/claude-agent-sdk-${platform}/claude${process.platform === "win32" ? ".exe" : ""}`);
await copyFile(binary, "dist/claude");
await chmod("dist/claude", 0o755);
