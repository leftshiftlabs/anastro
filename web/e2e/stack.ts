// The real thing, locally, for the smoke test: apid with a scratch database,
// serving the built UI (web/dist) the way a node does (§15.1), and the agents
// sidecar beside it (§14.9). Playwright runs this before the tests and the
// function it returns after them.
import { type ChildProcess, execFileSync, spawn } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import type { BrowserContext } from "@playwright/test";

const root = resolve(fileURLToPath(new URL(".", import.meta.url)), "../..");
export const PORT = Number(process.env.E2E_APID_PORT ?? 7543);
const AGENTS_PORT = Number(process.env.E2E_AGENTS_PORT ?? 7545);
export const DATABASE = "anastro_web_e2e";
// The Postgres `just db-up` runs, or the one `DATABASE_URL` names (as `just test` does).
const pgdir =
  /[?&]host=(\/[^&]*)/.exec(process.env.DATABASE_URL ?? "")?.[1] ?? join(root, ".data/pg");
export const databaseUrl = `postgres:///${DATABASE}?host=${pgdir}&user=anastro`;
const anastrod =
  process.env.ANASTROD ?? join(process.env.CARGO_TARGET_DIR ?? join(root, "target"), "debug/anastrod");
// Any valid ed25519 public key: the first admin's device, which never connects (§18.3).
const ADMIN_DEVICE = "5866666666666666666666666666666666666666666666666666666666666666";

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
  const tmp = mkdtempSync(join(tmpdir(), "anastro-web-e2e-"));
  const agentsToken = `${crypto.randomUUID()}${crypto.randomUUID()}`;
  const pg = ["-h", pgdir, "-U", "anastro"];
  execFileSync("dropdb", [...pg, "--if-exists", "--force", DATABASE]);
  execFileSync("createdb", [...pg, DATABASE]);
  writeFileSync(join(tmp, "bootstrap-admin"), ADMIN_DEVICE);

  const children: ChildProcess[] = [];
  const run = (name: string, cmd: string, args: string[], env: Record<string, string> = {}, cwd = root) => {
    const child = spawn(cmd, args, { cwd, env: { ...process.env, ...env }, stdio: ["ignore", "pipe", "pipe"] });
    const log = (b: Buffer) => process.env.E2E_VERBOSE && process.stderr.write(`[${name}] ${b}`);
    child.stdout?.on("data", log);
    child.stderr?.on("data", log);
    children.push(child);
  };
  run("apid", anastrod, [
    "apid",
    "--listen",
    `127.0.0.1:${PORT}`,
    "--database-url",
    databaseUrl,
    "--ui-dir",
    join(root, "web/dist"),
    "--bootstrap-admin-file",
    join(tmp, "bootstrap-admin"),
    "--agents-url",
    `http://127.0.0.1:${AGENTS_PORT}`,
    "--agents-token",
    agentsToken,
    "--agents-socket",
    join(tmp, "apid-agents.sock"),
  ]);
  const apid = `http://127.0.0.1:${PORT}`;
  await until("apid", async () => (await fetch(`${apid}/healthz`)).ok);
  await until("the first admin", async () => sql("select count(*) from auth.users") === "1");
  // Its build (`pnpm build` in agents/), on the Node running this.
  run(
    "agents",
    process.execPath,
    ["dist/main.js"],
    {
      ANASTRO_AGENTS_PORT: String(AGENTS_PORT),
      ANASTRO_AGENTS_TOKEN: agentsToken,
      ANASTRO_APID_URL: apid,
      ANASTRO_APID_AGENTS_SOCKET: join(tmp, "apid-agents.sock"),
      ANASTRO_DATABASE_URL: databaseUrl,
    },
    join(root, "agents"),
  );
  await until("the agents sidecar", async () => (await fetch(`http://127.0.0.1:${AGENTS_PORT}/healthz`)).ok);

  return async () => {
    for (const c of children) c.kill("SIGTERM");
    await Promise.all(children.map((c) => new Promise((r) => (c.exitCode !== null ? r(null) : c.once("exit", r)))));
    execFileSync("dropdb", [...pg, "--if-exists", "--force", DATABASE]);
    rmSync(tmp, { recursive: true, force: true });
  };
}
