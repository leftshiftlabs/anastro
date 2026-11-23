// The anastro-agents unit (§14.9): `machined` runs it on control-plane nodes.
import { readFile } from "node:fs/promises";
import type { Server } from "node:http";
import { hostname } from "node:os";
import { serve } from "@hono/node-server";
import { Agent } from "undici";
import { anastrod } from "./anastrod/client";
import { Antigravity } from "./antigravity";
import { openSocket } from "./browser";
import { createApp } from "./app";
import { Commands } from "./commands";
import { connect } from "./db";
import { Host } from "./host";
import { ThreadTokens } from "./tokens";

const env = (name: string, fallback?: string) => {
  const v = process.env[name] ?? fallback;
  if (v === undefined) throw new Error(`${name} is not set`);
  return v;
};

const port = Number(env("ANASTRO_AGENTS_PORT", "7445"));
const listen = env("ANASTRO_AGENTS_HOST", "127.0.0.1");
const credential = env("ANASTRO_AGENTS_TOKEN");
// apid's HTTP listener on this node: the cluster API and the inference gateway.
const apid = env("ANASTRO_APID_URL", "http://127.0.0.1:7443");
// apid's socket for the sidecar: thread tokens are minted there (§17.4).
const apidSocket = env("ANASTRO_APID_AGENTS_SOCKET", "/run/anastro-agents/apid.sock");

const sql = connect(env("ANASTRO_DATABASE_URL"), {
  password: process.env.ANASTRO_DATABASE_PASSWORD_FILE
    ? (await readFile(process.env.ANASTRO_DATABASE_PASSWORD_FILE, "utf8")).trimEnd()
    : undefined,
});
const apidAgents = new Agent({ connect: { socketPath: apidSocket } });
const tokens = new ThreadTokens((thread) =>
  fetch(`http://apid/v1/threads/${thread}/token`, { method: "POST", dispatcher: apidAgents } as RequestInit),
);
const host = new Host({
  sql,
  holder: `${hostname()}:${process.pid}:${crypto.randomUUID().slice(0, 8)}`,
  gateway: `${apid}/v1/inference`,
  rolledBackRetentionMs: Number(env("ANASTRO_ROLLED_BACK_RETENTION_MS", String(30 * 86400_000))),
  defaultModel: env("ANASTRO_AGENTS_DEFAULT_MODEL", "gpt-5"),
  token: (thread, fresh) => tokens.get(thread, fresh),
  cluster: (thread) => anastrod({ baseUrl: apid, token: (fresh) => tokens.get(thread, fresh) }),
  // A refused upgrade says nothing of why: a fresh token once, as the client does after a 401.
  browser: async (thread, machine) => {
    const url = `${apid.replace(/^http/, "ws")}/v1/machines/${machine}/browser`;
    const open = async (fresh: boolean) => openSocket(url, { authorization: `Bearer ${await tokens.get(thread, fresh)}` });
    return open(false).catch(() => open(true));
  },
  onReport: (report) => console.error(`pi-durable ${report.kind}:`, report.error),
});
const commands = new Commands(sql, host);
await commands.start();
host.startRecovery();

const antigravity = new Antigravity();
const server = serve({ port, hostname: listen, fetch: createApp(host, commands, credential, antigravity).fetch }, (info) =>
  console.log(`anastro-agents listening on http://${listen}:${info.port}`),
) as Server;

for (const signal of ["SIGTERM", "SIGINT"] as const) {
  process.on(signal, async () => {
    // Requests in flight get a few seconds; event streams, which never end on their own, are cut then.
    const closed = new Promise((resolve) => server.close(resolve));
    setTimeout(() => server.closeAllConnections(), 5_000).unref();
    await closed;
    await commands.stop();
    await antigravity.stop();
    // Release the leases: another node takes the threads over at once rather than after they expire.
    await host.stop();
    await sql.end({ timeout: 5 });
    process.exit(0);
  });
}
