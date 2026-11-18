// dist/main.cjs: the helper and the SDK in one file, and the SDK core's
// WebAssembly beside it, where the core looks for it (its __dirname).
import { build } from "esbuild";
import { copyFile } from "node:fs/promises";
import { createRequire } from "node:module";

await build({ entryPoints: ["src/main.ts"], bundle: true, platform: "node", format: "cjs", target: "node22", outfile: "dist/main.cjs" });
const sdk = createRequire(createRequire(import.meta.url).resolve("@1password/sdk"));
await copyFile(sdk.resolve("@1password/sdk-core/nodejs/core_bg.wasm"), "dist/core_bg.wasm");
