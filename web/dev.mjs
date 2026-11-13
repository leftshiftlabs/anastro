// One owner for Vite and the authenticated browser proxy or desktop watcher.
import { spawn } from "node:child_process";
import { once } from "node:events";
import { fileURLToPath } from "node:url";
import { createServer } from "vite";

const root = fileURLToPath(new URL("../", import.meta.url));
const web = fileURLToPath(new URL("./", import.meta.url));
const [mode, context = "", ...rest] = process.argv.slice(2);
const args = context.startsWith("-") ? [context, ...rest] : rest;
if (mode !== "browser" && mode !== "desktop") {
  throw new Error("usage: node web/dev.mjs browser|desktop [context] [arguments...]");
}
if (context && !context.startsWith("-")) process.env.ANASTRO_CONTEXT = context;

let child;
let stopping = false;
const vite = await createServer({
  root: web,
  clearScreen: false,
  configFile: `${web}vite.config.ts`,
  // A fresh port avoids attaching to another checkout's server. HMR discovers
  // the public proxy's port from /@vite/client, not this private Vite port.
  server: { host: "127.0.0.1", port: 0, strictPort: true, open: false },
});

async function stop(code, signal = "SIGTERM") {
  if (stopping) return;
  stopping = true;
  // Cargo/Tauri may own descendants. Signal the process group, then wait for
  // normal exit rather than leaving a dev server or Rust watcher behind.
  if (child?.pid && child.exitCode === null && child.signalCode === null) {
    const exited = once(child, "exit");
    try {
      if (process.platform === "win32") child.kill(signal);
      else process.kill(-child.pid, signal);
    } catch (error) {
      if (error.code !== "ESRCH") throw error;
    }
    await exited;
  }
  await vite.close();
  process.exitCode = code;
}
process.on("SIGINT", () => void stop(130, "SIGINT"));
process.on("SIGTERM", () => void stop(143));

try {
  await vite.listen();
  if (stopping) process.exit(130);
  const { port } = vite.httpServer.address();
  const url = `http://127.0.0.1:${port}`;
  console.log(`\nAnastro dev → ${process.env.ANASTRO_CONTEXT || "current context"}`);
  console.log("UI edits use HMR; API calls go to this cluster as your enrolled device.");
  console.log("These are live cluster operations. Ctrl-C stops development.\n");
  const desktop = mode === "desktop";
  const command = desktop
    ? ["tauri", "dev", "--config", "tauri.dev.conf.json", ...args]
    : ["run", "-p", "anastroctl", "--", "ui", "--dev-url", url, ...args];
  child = spawn("cargo", command, {
    cwd: desktop ? `${root}desktop` : root,
    stdio: "inherit",
    detached: process.platform !== "win32",
    env: { ...process.env, ANASTRO_DESKTOP_DEV_URL: url },
  });
  child.once("error", (error) => {
    console.error(error.message);
    void stop(1);
  });
  child.once("exit", (code, signal) => void stop(code ?? (signal ? 1 : 0)));
} catch (error) {
  console.error(error);
  await stop(1);
}
