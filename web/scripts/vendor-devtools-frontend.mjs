#!/usr/bin/env node
// Vendors Chrome's DevTools frontend into public/devtools/<version>/, the one the Browser tab's DevTools runs.
// It comes from the headless shell the workspace's Playwright pins (`pnpm exec playwright install
// chromium-headless-shell`), which serves it at /devtools/ on its DevTools port but has no index of it: the paths
// are strings in its binary. Every string shaped like one is asked for, and what's served is kept; then every
// relative import in what was kept is checked to be there too.
//
//   node scripts/vendor-devtools-frontend.mjs [path/to/chrome-headless-shell]

import { spawn } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { homedir, tmpdir } from "node:os";
import { dirname, join, normalize, posix } from "node:path";
import { fileURLToPath } from "node:url";

// DevTools' own, but with nothing from elsewhere: no scripts from Google's hosted frontend, no connections at all
// (its socket and its files' reads are the app's, through devtools-host.js), and workers only as that starts them.
const CSP = [
  "default-src 'none'",
  // Narrowed to DevTools' own directory by devtools-host.js, which can name it.
  "script-src 'self' http: https:",
  "worker-src blob: http: https:",
  "style-src 'self' 'unsafe-inline'",
  "img-src 'self' data: blob:",
  "font-src 'self' data:",
  "connect-src 'none'",
  "frame-src 'self' data: blob:",
  "object-src 'none'",
  "base-uri 'none'",
  "form-action 'none'",
].join("; ");

const web = join(dirname(fileURLToPath(import.meta.url)), "..");
const out = join(web, "public", "devtools");

function headlessShell() {
  if (process.argv[2]) return process.argv[2];
  // @playwright/test's playwright's playwright-core: pnpm links only the first here.
  let require = createRequire(join(web, "package.json"));
  for (const pkg of ["@playwright/test", "playwright"]) require = createRequire(require.resolve(`${pkg}/package.json`));
  const core = dirname(require.resolve("playwright-core/package.json"));
  const browsers = JSON.parse(readFileSync(join(core, "browsers.json"), "utf8"));
  const { revision } = browsers.browsers.find((b) => b.name === "chromium-headless-shell");
  const caches = [process.env.PLAYWRIGHT_BROWSERS_PATH, join(homedir(), "Library/Caches/ms-playwright"), join(homedir(), ".cache/ms-playwright")];
  for (const cache of caches.filter(Boolean)) {
    const dir = join(cache, `chromium_headless_shell-${revision}`);
    if (!existsSync(dir)) continue;
    for (const sub of readdirSync(dir)) {
      for (const name of ["chrome-headless-shell", "chrome-headless-shell.exe"]) {
        if (existsSync(join(dir, sub, name))) return join(dir, sub, name);
      }
    }
  }
  throw new Error(`no chromium-headless-shell-${revision}: run pnpm exec playwright install chromium-headless-shell`);
}

/** The binary's printable runs that look like a frontend file's path. */
function candidates(binary) {
  const bytes = readFileSync(binary);
  const found = new Set();
  const shape = /^[A-Za-z0-9_@][A-Za-z0-9_./@-]*\.(js|json|css|svg|html|png|avif|wasm|woff2)$/;
  let start = -1;
  for (let i = 0; i <= bytes.length; i++) {
    const b = bytes[i];
    if (b !== undefined && b >= 0x20 && b < 0x7f) {
      if (start < 0) start = i;
      continue;
    }
    if (start >= 0 && i - start >= 5 && i - start < 256) {
      const s = bytes.toString("latin1", start, i);
      if (shape.test(s) && !s.includes("..")) found.add(s);
    }
    start = -1;
  }
  return found;
}

async function start(binary) {
  const profile = mkdtempSync(join(tmpdir(), "devtools-vendor-"));
  const child = spawn(binary, ["--headless=new", "--no-sandbox", "--remote-debugging-port=0", `--user-data-dir=${profile}`, "about:blank"], {
    stdio: "ignore",
  });
  for (let i = 0; i < 300; i++) {
    const file = join(profile, "DevToolsActivePort");
    if (existsSync(file)) {
      const port = readFileSync(file, "utf8").split("\n")[0];
      if (port) {
        const stop = async () => {
          const exited = new Promise((r) => child.once("exit", r));
          child.kill();
          await exited;
          rmSync(profile, { recursive: true, force: true });
        };
        return { port, stop };
      }
    }
    await new Promise((r) => setTimeout(r, 100));
  }
  child.kill();
  throw new Error("the headless shell didn't open its DevTools port");
}

/** A kept file's relative imports and `new URL(…, import.meta.url)`s, as paths from the frontend's root. */
function references(path, text) {
  const refs = [];
  const dir = posix.dirname(path);
  const spec = String.raw`["'](\.\.?\/[A-Za-z0-9_./@-]+)["']`;
  const forms = [String.raw`\bfrom\s*${spec}`, String.raw`\bimport\s*\(?\s*${spec}`, String.raw`new URL\(\s*${spec}\s*,\s*import\.meta\.url`];
  for (const m of text.matchAll(new RegExp(forms.join("|"), "g"))) {
    const found = m.slice(1).find(Boolean);
    const ref = posix.normalize(posix.join(dir, found));
    if (!ref.startsWith("..")) refs.push(ref);
  }
  return refs;
}

const binary = headlessShell();
const browser = await start(binary);
try {
  const base = `http://127.0.0.1:${browser.port}`;
  const version = await (await fetch(`${base}/json/version`)).json();
  const chrome = String(version.Browser).split("/")[1];
  const files = new Map();
  const get = async (path) => {
    if (files.has(path)) return;
    const res = await fetch(`${base}/devtools/${path}`);
    const body = Buffer.from(await res.arrayBuffer());
    files.set(path, res.ok && body.length ? body : null);
  };
  const queue = [...candidates(binary)];
  for (let i = 0; i < queue.length; i += 32) await Promise.all(queue.slice(i, i + 32).map(get));
  const missing = new Set();
  for (const [path, body] of [...files]) {
    if (!body || !/\.(js|html|css)$/.test(path)) continue;
    for (const ref of references(path, body.toString("utf8"))) {
      await get(ref);
      if (!files.get(ref)) missing.add(ref);
    }
  }
  // Its other pages start DevTools on sockets of their own: only devtools_app.html (and the frame its device mode
  // uses) goes in.
  const pages = new Set(["devtools_app.html", "device_mode_emulation_frame.html"]);
  const kept = [...files].filter(([path, body]) => body && (!path.endsWith(".html") || pages.has(path)));
  if (!files.get("inspector.html")) throw new Error("the headless shell served no inspector.html");

  const dest = join(out, chrome);
  // Earlier versions go; the licenses beside them stay.
  for (const old of existsSync(out) ? readdirSync(out, { withFileTypes: true }) : []) {
    if (old.isDirectory() && old.name !== "licenses") rmSync(join(out, old.name), { recursive: true, force: true });
  }
  for (const [path, body] of kept) {
    const file = normalize(join(dest, path));
    mkdirSync(dirname(file), { recursive: true });
    writeFileSync(file, body);
  }
  // The app's page: devtools_app.html (not inspector.html, whose screencast the Browser tab has), started by
  // devtools-host.js alone and allowed to reach nothing but its own files.
  writeFileSync(join(dest, "anastro-host.js"), readFileSync(join(web, "scripts", "devtools-host.js")));
  const app = files.get("devtools_app.html").toString("utf8");
  const entry = '<script type="module" src="./entrypoints/devtools_app/devtools_app.js"></script>';
  const csp = /<meta\s+http-equiv="Content-Security-Policy"\s+content="[^"]*">/;
  if (!app.includes(entry) || !csp.test(app)) throw new Error("devtools_app.html isn't as expected: check the rewrite");
  writeFileSync(
    join(dest, "devtools_app.html"),
    app.replace(csp, `<meta http-equiv="Content-Security-Policy" content="${CSP}">`).replace(entry, '<script src="./anastro-host.js"></script>'),
  );
  writeFileSync(
    join(web, "src", "lib", "devtools-frontend.ts"),
    `// Written by scripts/vendor-devtools-frontend.mjs: Chrome ${chrome}'s DevTools frontend (${version["WebKit-Version"]}).\n` +
      `export const DEVTOOLS_FRONTEND = "/devtools/${chrome}/devtools_app.html";\n`,
  );
  console.log(`Chrome ${chrome}: ${kept.length} files in public/devtools/${chrome}`);
  if (missing.size) console.log(`referenced but not served (left out):\n  ${[...missing].sort().join("\n  ")}`);
} finally {
  await browser.stop();
}
