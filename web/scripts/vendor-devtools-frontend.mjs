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

const COMPAT = `// Written by scripts/vendor-devtools-frontend.mjs, and run before DevTools.
// DevTools without a host keeps its settings in localStorage, all of it its own: here it gets the keys under
// "devtools:" (which the app clears at sign-out) and leaves the app's alone.
(() => {
  const PREFIX = "devtools:";
  let real;
  try {
    real = window.localStorage;
  } catch {
    return;
  }
  const keys = () => {
    const out = [];
    for (let i = 0; i < real.length; i++) {
      const k = real.key(i);
      if (k && k.startsWith(PREFIX)) out.push(k.slice(PREFIX.length));
    }
    return out;
  };
  const scoped = {
    getItem: (k) => real.getItem(PREFIX + k),
    setItem: (k, v) => real.setItem(PREFIX + k, String(v)),
    removeItem: (k) => real.removeItem(PREFIX + k),
    clear: () => keys().forEach((k) => real.removeItem(PREFIX + k)),
    key: (i) => keys()[i] ?? null,
    get length() {
      return keys().length;
    },
  };
  const proxy = new Proxy(scoped, {
    get: (t, p) => (typeof p === "string" && !(p in t) ? (real.getItem(PREFIX + p) ?? undefined) : Reflect.get(t, p)),
    set: (_, p, v) => (real.setItem(PREFIX + String(p), String(v)), true),
    deleteProperty: (_, p) => (real.removeItem(PREFIX + String(p)), true),
    has: (t, p) => p in t || real.getItem(PREFIX + String(p)) !== null,
    ownKeys: () => keys(),
    getOwnPropertyDescriptor: (_, p) => {
      const value = typeof p === "string" ? real.getItem(PREFIX + p) : null;
      return value === null ? undefined : { value, writable: true, enumerable: true, configurable: true };
    },
  });
  Object.defineProperty(window, "localStorage", { value: proxy, configurable: true });
})();
// WebKit (the Mac and iPhone apps) has no :host-context(): a rule with one is refused whole, and CodeMirror's style
// modules stop at the first refusal. Such a rule goes in without those selectors (or as an empty one, to keep the
// indices CodeMirror counts on).
(() => {
  const insertRule = CSSStyleSheet.prototype.insertRule;
  const withoutHostContext = (rule) => {
    let depth = 0;
    let start = 0;
    const selectors = [];
    for (let i = 0; i < rule.length; i++) {
      const c = rule[i];
      if (c === "(") depth++;
      else if (c === ")") depth--;
      else if (depth === 0 && c === ",") (selectors.push(rule.slice(start, i)), (start = i + 1));
      else if (depth === 0 && c === "{") {
        selectors.push(rule.slice(start, i));
        const kept = selectors.filter((s) => !s.includes(":host-context("));
        return kept.length ? kept.join(",") + rule.slice(i) : null;
      }
    }
    return null;
  };
  CSSStyleSheet.prototype.insertRule = function (rule, index) {
    try {
      return insertRule.call(this, rule, index);
    } catch (e) {
      if (e?.name !== "SyntaxError" || !String(rule).includes(":host-context(")) throw e;
      try {
        return insertRule.call(this, withoutHostContext(String(rule)) ?? "@media not all {}", index);
      } catch {
        return insertRule.call(this, "@media not all {}", index);
      }
    }
  };
})();
// Nor ShadowRoot.getSelection(), which Chromium has.
if (window.ShadowRoot && !ShadowRoot.prototype.getSelection) {
  ShadowRoot.prototype.getSelection = function () {
    return document.getSelection();
  };
}
// Nor requestIdleCallback.
if (!window.requestIdleCallback) {
  window.requestIdleCallback = (fn, opts) => {
    const start = Date.now();
    return setTimeout(() => fn({ didTimeout: false, timeRemaining: () => Math.max(0, 50 - (Date.now() - start)) }), Math.min(opts?.timeout ?? 1, 1));
  };
  window.cancelIdleCallback = (id) => clearTimeout(id);
}
`;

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
  const kept = [...files].filter(([, body]) => body);
  if (!files.get("inspector.html")) throw new Error("the headless shell served no inspector.html");

  const dest = join(out, chrome);
  // Earlier versions go; the licenses beside them stay.
  for (const old of existsSync(out) ? readdirSync(out, { withFileTypes: true }) : []) {
    if (old.isDirectory()) rmSync(join(out, old.name), { recursive: true, force: true });
  }
  for (const [path, body] of kept) {
    const file = normalize(join(dest, path));
    mkdirSync(dirname(file), { recursive: true });
    writeFileSync(file, body);
  }
  // The app's own page: devtools_app.html, without inspector.html's screencast (the Browser tab is one), with the
  // shim first.
  writeFileSync(join(dest, "anastro-compat.js"), COMPAT);
  const app = files.get("devtools_app.html").toString("utf8");
  const entry = '<script type="module" src="./entrypoints/devtools_app/devtools_app.js"></script>';
  if (!app.includes(entry)) throw new Error("devtools_app.html has no entry point script to put the shim before");
  writeFileSync(join(dest, "devtools_app.html"), app.replace(entry, `<script src="./anastro-compat.js"></script>\n${entry}`));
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
