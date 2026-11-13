import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, rmdir } from "node:fs/promises";
import http from "node:http";
import net from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { createTunnel, trackConnections } from "./dev-tunnel.mjs";
import { startGuest } from "./dev-machine-guest.mjs";

const [machine, context = "", remoteRoot = "/workspace/anastro"] = process.argv.slice(2);
if (!machine) throw new Error("usage: node web/dev-machine.mjs MACHINE [CONTEXT] [CHECKOUT]");
if (context) process.env.ANASTRO_CONTEXT = context;
const root = fileURLToPath(new URL("../", import.meta.url));
const prefix = "\x1eANASTRODEV ";
const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
const cargo = (...args) => spawn("cargo", ["run", "-q", "-p", "anastroctl", "--", ...args], {
  cwd: root, stdio: ["pipe", "pipe", "inherit"], detached: process.platform !== "win32",
});
const interrupt = (child) => {
  try {
    if (process.platform === "win32") child.kill("SIGINT");
    else process.kill(-child.pid, "SIGINT");
  } catch (error) { if (error.code !== "ESRCH") throw error; }
};
const proxy = cargo("ui", "--no-open", "--listen", "127.0.0.1:0");
let shell;
let gateway;
let gatewayDir;
let gatewayPath;
let closeGateway;
let tunnel;
let heartbeat;
let stopping = false;
async function stop(code = 0) {
  if (stopping) return;
  stopping = true;
  clearInterval(heartbeat);
  if (shell && shell.exitCode === null && shell.signalCode === null) {
    shell.stdin.write(prefix + JSON.stringify({ type: "stop" }) + "\n");
    await Promise.race([once(shell, "exit"), new Promise((resolve) => setTimeout(resolve, 3000).unref())]);
    if (shell.exitCode === null && shell.signalCode === null) interrupt(shell);
  }
  tunnel?.close();
  await closeGateway?.();
  if (gatewayDir) await rmdir(gatewayDir).catch(() => {});
  if (proxy.exitCode === null && proxy.signalCode === null) {
    const exited = once(proxy, "exit");
    interrupt(proxy);
    await exited;
  }
  process.exitCode = code;
}
process.on("SIGINT", () => void stop());
process.on("SIGTERM", () => void stop());
proxy.on("error", (error) => { console.error(error.message); void stop(1); });
proxy.on("exit", () => { if (!stopping) void stop(1); });

try {
  let output = "";
  const link = await new Promise((resolve, reject) => {
    proxy.stdout.on("data", (bytes) => {
      output += bytes;
      const found = output.match(/http:\/\/localhost:\d+\/\.anastroctl\/sign-in\?code=[a-f0-9]+/);
      if (found) resolve(found[0]);
    });
    proxy.once("error", reject);
    proxy.once("exit", () => reject(new Error("cluster proxy exited before sign-in")));
  });
  if (stopping) throw new Error("development stopped");
  const base = new URL(link).origin;
  const signedIn = await fetch(link, { redirect: "manual" });
  if (signedIn.status !== 303) throw new Error("couldn't sign in to the cluster proxy");
  const cookie = signedIn.headers.get("set-cookie").split(";")[0];
  // This gate runs on the companion. No cookie or device key goes to the guest.
  const headers = (incoming) => {
    const result = { ...incoming, host: new URL(base).host, cookie };
    delete result.authorization;
    delete result.origin;
    delete result["sec-fetch-site"];
    return result;
  };
  gateway = http.createServer((req, res) => {
    const upstream = http.request(base + req.url, { method: req.method, headers: headers(req.headers) }, (back) => {
      delete back.headers["set-cookie"];
      res.writeHead(back.statusCode, back.headers);
      back.pipe(res);
    });
    upstream.on("error", () => { if (!res.headersSent) res.writeHead(502); res.end("cluster connection lost"); });
    req.on("aborted", () => upstream.destroy());
    res.on("close", () => upstream.destroy());
    req.pipe(upstream);
  });
  closeGateway = trackConnections(gateway);
  gateway.on("upgrade", (req, socket, head) => {
    const upstream = http.request(base + req.url, { headers: headers(req.headers) });
    upstream.on("upgrade", (back, remote, remoteHead) => {
      socket.write(`HTTP/1.1 ${back.statusCode} Switching Protocols\r\n` +
        Object.entries(back.headers).filter(([key]) => key !== "set-cookie").map(([key, value]) => `${key}: ${value}\r\n`).join("") + "\r\n");
      if (remoteHead.length) socket.write(remoteHead);
      if (head.length) remote.write(head);
      socket.pipe(remote).pipe(socket);
      socket.on("close", () => remote.destroy());
      remote.on("error", () => socket.destroy());
      socket.on("error", () => remote.destroy());
    });
    upstream.on("response", (back) => { back.resume(); socket.end(`HTTP/1.1 ${back.statusCode} Refused\r\nConnection: close\r\n\r\n`); });
    upstream.on("error", () => socket.destroy());
    upstream.end();
  });
  // A private Unix socket keeps other local web pages away from this gate.
  if (process.platform === "win32") gatewayPath = `\\\\.\\pipe\\anastro-dev-${crypto.randomUUID()}`;
  else {
    gatewayDir = await mkdtemp(join(tmpdir(), "anastro-dev-"));
    gatewayPath = join(gatewayDir, "api.sock");
  }
  await new Promise((resolve, reject) => { gateway.once("error", reject); gateway.listen(gatewayPath, resolve); });
  console.log(`Connecting ${machine} to ${context || process.env.ANASTRO_CONTEXT || "current context"} as your local device.`);
  console.log("The machine can use your cluster API while this command runs. Ctrl-C disconnects it.");
  shell = cargo("machine", "shell", machine);
  const send = (message) => { if (!shell.stdin.destroyed) shell.stdin.write(prefix + JSON.stringify(message) + "\n"); };
  tunnel = createTunnel(send, async () => {
    const socket = net.connect({ path: gatewayPath, allowHalfOpen: true });
    await once(socket, "connect");
    return socket;
  });
  const program = `(${startGuest.toString()})(${createTunnel.toString()}, ${JSON.stringify(remoteRoot)})`;
  const encoded = Buffer.from(program).toString("base64");
  const launch = `cd ${quote(remoteRoot)} && exec nix develop --command node --input-type=module -e "$(printf %s ${quote(encoded)} | base64 -d)"\n`;
  let pending = "";
  shell.stdout.on("data", (bytes) => {
    pending += bytes;
    let newline;
    while ((newline = pending.indexOf("\n")) !== -1) {
      const line = pending.slice(0, newline);
      pending = pending.slice(newline + 1);
      const index = line.indexOf(prefix);
      if (index === -1) { if (line.trim()) console.log(line.trim()); continue; }
      let message;
      try { message = JSON.parse(line.slice(index + prefix.length)); }
      catch { console.error("invalid message from dev session"); void stop(1); return; }
      if (message.type === "boot") {
        shell.stdin.write(launch);
        heartbeat = setInterval(() => send({ type: "ping" }), 5000);
      } else if (message.type === "ready") {
        console.log(`\nOpen ${message.url} in ${machine}'s Browser tab. UI edits now use HMR.\n`);
      } else if (message.type === "failed") {
        console.error(message.message);
        void stop(1);
      } else void tunnel.receive(message);
    }
  });
  shell.on("error", (error) => { console.error(error.message); void stop(1); });
  shell.stdin.on("error", () => { if (!stopping) void stop(1); });
  shell.on("exit", (code) => { if (!stopping) void stop(code ?? 1); });
  shell.stdin.write(`stty raw -echo; printf '\\n\\036ANASTRODEV {"type":"boot"}\\n'\n`);
} catch (error) {
  console.error(error.message);
  await stop(1);
}
