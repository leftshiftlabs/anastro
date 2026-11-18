// anastro-op-sdk: 1Password's JavaScript SDK on a Unix socket, for opd alone
// (§19.4). opd holds onepassword/kek and runs where nothing may write code;
// the SDK's core is WebAssembly, so it runs here, in a unit of its own with no
// key and no state. A request is `POST /v1/<operation>` with JSON carrying its
// token; the answer is JSON, or opd's `OpError` with a non-2xx status.
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import { chmodSync, mkdirSync, rmSync } from "node:fs";
import { dirname } from "node:path";
import { createClient } from "@1password/sdk";
import { type Connect, handle, OpError } from "./ops";

const socket = process.env.ANASTRO_OP_SDK_SOCKET ?? "/run/anastro-op-sdk/op-sdk.sock";
const version = process.env.ANASTRO_VERSION ?? "dev";
/** opd gives up after 35 s; answer before it does. */
const deadline = 30_000;
const maxBody = 1 << 20;

const connect: Connect = (token) => createClient({ auth: token, integrationName: "Anastro", integrationVersion: version });

async function read(req: IncomingMessage): Promise<unknown> {
  const chunks: Buffer[] = [];
  let size = 0;
  for await (const chunk of req as AsyncIterable<Buffer>) {
    size += chunk.length;
    if (size > maxBody) throw new OpError("invalid", "request too large");
    chunks.push(chunk);
  }
  try {
    return JSON.parse(Buffer.concat(chunks).toString("utf8"));
  } catch {
    throw new OpError("invalid", "the request isn't JSON");
  }
}

function send(res: ServerResponse, status: number, body: unknown) {
  res.writeHead(status, { "content-type": "application/json" }).end(JSON.stringify(body));
}

async function serve(req: IncomingMessage, res: ServerResponse) {
  const started = Date.now();
  const op = req.url?.match(/^\/v1\/([a-z]+)$/)?.[1];
  let status = 200;
  try {
    if (req.method !== "POST" || !op) throw new OpError("not_found", `no ${req.method} ${req.url}`);
    let timer: NodeJS.Timeout | undefined;
    const late = new Promise<never>((_, reject) => {
      timer = setTimeout(() => reject(new OpError("failed", "1Password didn't answer in time")), deadline);
    });
    try {
      send(res, 200, await Promise.race([read(req).then((body) => handle(connect, op, body)), late]));
    } finally {
      clearTimeout(timer);
    }
  } catch (e) {
    const err = e instanceof OpError ? e : new OpError("failed", String(e));
    status = err.status;
    send(res, status, err);
  }
  // Never the token or a value: the operation, its outcome and how long it took.
  console.log(JSON.stringify({ op, status, ms: Date.now() - started }));
}

const server = createServer((req, res) => void serve(req, res));
// Socket-activated in the image: systemd owns the socket (opd's alone) and
// starts this on its first connection. Otherwise (development) bind the path.
if (process.env.LISTEN_FDS === "1" && process.env.LISTEN_PID === String(process.pid)) {
  server.listen({ fd: 3 }, () => console.log(JSON.stringify({ msg: "1Password SDK helper listening", socket: "systemd", version })));
} else {
  mkdirSync(dirname(socket), { recursive: true });
  rmSync(socket, { force: true });
  server.listen(socket, () => {
    chmodSync(socket, 0o600);
    console.log(JSON.stringify({ msg: "1Password SDK helper listening", socket, version }));
  });
}
for (const signal of ["SIGTERM", "SIGINT"] as const) process.on(signal, () => server.close(() => process.exit(0)));
