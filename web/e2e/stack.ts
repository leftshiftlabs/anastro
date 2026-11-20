// The real thing, locally, for the browser tests: machined's iroh endpoint
// and apid behind it with a scratch database, serving the built UI (web/dist)
// the way a node does (§15.1), and the agents sidecar beside it (§14.9).
// Browsers reach it the only way they can (§18.2): through `anastroctl ui`,
// as the first admin's device. Playwright runs this before the tests and the
// function it returns after them.
import { type ChildProcess, execFileSync, spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { type BrowserContext, expect, type Page } from "@playwright/test";

const root = resolve(fileURLToPath(new URL(".", import.meta.url)), "../..");
/** apid's plain HTTP listener. */
export const PORT = Number(process.env.E2E_APID_PORT ?? 7543);
export const API = `http://127.0.0.1:${PORT}`;
const IROH_PORT = Number(process.env.E2E_IROH_PORT ?? 7544);
const AGENTS_PORT = Number(process.env.E2E_AGENTS_PORT ?? 7545);
export const DATABASE = "anastro_web_e2e";
// The Postgres `just db-up` runs, or the one `DATABASE_URL` names (as `just test` does).
const pgdir =
  /[?&]host=(\/[^&]*)/.exec(process.env.DATABASE_URL ?? "")?.[1] ?? join(root, ".data/pg");
export const databaseUrl = `postgres:///${DATABASE}?host=${pgdir}&user=anastro`;
const target = process.env.CARGO_TARGET_DIR ?? join(root, "target");
const anastrod = process.env.ANASTROD ?? join(target, "debug/anastrod");
export const anastroctl = process.env.ANASTROCTL ?? join(target, "debug/anastroctl");

/**
 * Sign `page`'s browser in: a fresh `anastroctl ui` for it, as the first
 * admin's device, whose link signs in once. It stops when the browser closes.
 */
export async function signIn(page: Page, welcome = true) {
  if (welcome) await welcomed(page.context());
  const child = spawn(anastroctl, ["--anastroconfig", process.env.E2E_CLIENT_FILE!, "ui", "--no-open"], {
    stdio: ["ignore", "pipe", "pipe"],
  });
  page.context().on("close", () => child.kill("SIGTERM"));
  const link = await new Promise<string>((resolve, reject) => {
    let out = "";
    child.stdout!.on("data", (b: Buffer) => {
      out += b;
      const m = /sign in \(once\) with (\S+)/.exec(out);
      if (m) resolve(m[1]);
    });
    child.stderr!.on("data", (b: Buffer) => process.env.E2E_VERBOSE && process.stderr.write(`[ui] ${b}`));
    child.once("exit", (code) => reject(new Error(`anastroctl ui exited (${code}): ${out}`)));
  });
  await page.goto(link);
  // The browser keeps the link's credential for the origin: go on without it in
  // the URL, which a relative fetch can't be built from.
  const bare = new URL(page.url());
  bare.username = "";
  bare.password = "";
  await page.goto(bare.href);
  await expect(page).toHaveURL(welcome ? /\/$/ : /\/(welcome)?$/, { timeout: 15_000 });
}

/** `path` on the UI `page` is signed in to. */
export function at(page: Page, path: string) {
  return new URL(path, page.url()).href;
}

/**
 * A browser that has seen the Welcome page a first sign-in shows (§15.3), a
 * setting kept in it: for the tests that aren't about it.
 */
export async function welcomed(context: BrowserContext) {
  await context.addInitScript(() =>
    localStorage.setItem("anastro.settings", JSON.stringify({ state: { welcomed: true }, version: 0 })),
  );
}

/** `psql` against the scratch database: the test stands in for the approving device with it. */
export function sql(query: string): string {
  return execFileSync("psql", ["-h", pgdir, "-U", "anastro", "-d", DATABASE, "-tAc", query], { encoding: "utf8" }).trim();
}

async function until(what: string, ok: () => Promise<boolean>, ms = 60_000) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    if (await ok().catch(() => false)) return;
    await new Promise((r) => setTimeout(r, 250));
  }
  throw new Error(`timed out waiting for ${what}`);
}

export default async function stack() {
  // Resolved: key files refuse a symlinked path, and macOS's temp dir is under one.
  const tmp = realpathSync(mkdtempSync(join(tmpdir(), "anastro-web-e2e-")));
  const agentsToken = `${crypto.randomUUID()}${crypto.randomUUID()}`;
  const pg = ["-h", pgdir, "-U", "anastro"];
  execFileSync("dropdb", [...pg, "--if-exists", "--force", DATABASE]);
  execFileSync("createdb", [...pg, DATABASE]);

  const children: ChildProcess[] = [];
  const run = (name: string, cmd: string, args: string[], env: Record<string, string> = {}, cwd = root) => {
    const child = spawn(cmd, args, { cwd, env: { ...process.env, ...env }, stdio: ["ignore", "pipe", "pipe"] });
    const log = (b: Buffer) => process.env.E2E_VERBOSE && process.stderr.write(`[${name}] ${b}`);
    child.stdout?.on("data", log);
    child.stderr?.on("data", log);
    children.push(child);
    return child;
  };
  const file = (name: string) => join(tmp, name);
  writeFileSync(file("inference.key"), randomBytes(32).toString("hex"), { mode: 0o600 });
  writeFileSync(file("tokens.key"), randomBytes(32).toString("hex"), { mode: 0o600 });

  // The node's iroh endpoint, which forwards the cluster API to apid's socket.
  run("machined", anastrod, [
    "machined",
    "--node-name",
    "local",
    "--iroh-listen",
    `127.0.0.1:${IROH_PORT}`,
    "--iroh-key",
    file("node.key"),
    "--identities",
    file("identities.json"),
    "--apid-socket",
    file("apid.sock"),
    "--iroh-allow-any",
    "--apid-agent-socket",
    file("agent.sock"),
    "--host-dial-socket",
    file("host-dial.sock"),
    "--config-state",
    file("config.json"),
  ]);
  await until("machined's key", async () => existsSync(file("node.id")));
  const nodeId = readFileSync(file("node.id"), "utf8").trim();

  // The first admin's device, and the client file `anastroctl ui` reads.
  const client = file("anastro/config.toml");
  mkdirSync(file("anastro"), { mode: 0o700 });
  writeFileSync(
    client,
    `current = "e2e"\n[contexts.e2e]\nnodes = [{ name = "local", node_id = "${nodeId}", addrs = ["127.0.0.1:${IROH_PORT}"] }]\n`,
  );
  const admin = execFileSync(anastroctl, ["--anastroconfig", client, "account", "device", "id"], { encoding: "utf8" }).trim();
  writeFileSync(file("bootstrap-admin"), admin);
  process.env.E2E_CLIENT_FILE = client;

  run("apid", anastrod, [
    "apid",
    "--listen",
    `127.0.0.1:${PORT}`,
    "--socket",
    file("apid.sock"),
    "--agent-socket",
    file("agent.sock"),
    "--host-dial-socket",
    file("host-dial.sock"),
    "--node-name",
    "local",
    "--node-id-file",
    file("node.id"),
    "--identities-file",
    file("identities.json"),
    "--database-url",
    databaseUrl,
    "--ui-dir",
    join(root, "web/dist"),
    "--bootstrap-admin-file",
    file("bootstrap-admin"),
    "--agents-url",
    `http://127.0.0.1:${AGENTS_PORT}`,
    "--agents-token",
    agentsToken,
    "--agents-socket",
    file("apid-agents.sock"),
    "--inference-kek-file",
    file("inference.key"),
    "--token-key-file",
    file("tokens.key"),
    "--inference-allow-http",
  ]);
  await until("apid", async () => (await fetch(`${API}/healthz`)).ok);
  await until("the first admin", async () => sql("select count(*) from auth.users") === "1");

  // Its build (`pnpm build` in agents/), on the Node running this.
  const startAgents = () => run(
    "agents",
    process.execPath,
    ["dist/main.js"],
    {
      ANASTRO_AGENTS_PORT: String(AGENTS_PORT),
      ANASTRO_AGENTS_TOKEN: agentsToken,
      ANASTRO_APID_URL: API,
      ANASTRO_APID_AGENTS_SOCKET: file("apid-agents.sock"),
      ANASTRO_DATABASE_URL: databaseUrl,
    },
    join(root, "agents"),
  );
  let agents = startAgents();
  await until("the agents sidecar", async () => (await fetch(`http://127.0.0.1:${AGENTS_PORT}/healthz`)).ok);
  // The admin's device is admitted once apid has published it.
  await until("the admin's device", async () => readFileSync(file("identities.json"), "utf8").includes(admin));

  const stop = async () => {
    for (const c of children) c.kill("SIGTERM");
    await Promise.all(children.map((c) => new Promise((r) => (c.exitCode !== null ? r(null) : c.once("exit", r)))));
    execFileSync("dropdb", [...pg, "--if-exists", "--force", DATABASE]);
    rmSync(tmp, { recursive: true, force: true });
  };
  return Object.assign(stop, {
    async restartAgents() {
      const exited = new Promise((resolve) => agents.once("exit", resolve));
      agents.kill("SIGTERM");
      await exited;
      agents = startAgents();
      await until("the restarted agents sidecar", async () => (await fetch(`http://127.0.0.1:${AGENTS_PORT}/healthz`)).ok);
    },
  });
}
