import assert from "node:assert/strict";
import { once } from "node:events";
import net from "node:net";
import { randomBytes } from "node:crypto";
import { spawn } from "node:child_process";
import http from "node:http";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { createTunnel, trackConnections } from "./dev-tunnel.mjs";
import { startGuest } from "./dev-machine-guest.mjs";

test("multiplexes binary streams with bounded frames and preserves half-close", { timeout: 15000 }, async () => {
  const echo = net.createServer({ allowHalfOpen: true }, (socket) => socket.pipe(socket));
  await new Promise((resolve) => echo.listen(0, "127.0.0.1", resolve));
  const connect = async () => {
    const socket = net.connect({ port: echo.address().port, host: "127.0.0.1", allowHalfOpen: true });
    await once(socket, "connect");
    return socket;
  };
  let a;
  let b;
  let frames = 0;
  const deliver = (peer, message) => {
    if (message.type === "data") {
      frames++;
      assert.ok(Buffer.from(message.data, "base64").length <= 16384);
    }
    setImmediate(() => void peer.receive(JSON.parse(JSON.stringify(message))));
  };
  a = createTunnel((message) => deliver(b, message), connect);
  b = createTunnel((message) => deliver(a, message), connect);
  let next = 0;
  const gateway = net.createServer({ allowHalfOpen: true }, (socket) => a.open(socket, String(++next)));
  await new Promise((resolve) => gateway.listen(0, "127.0.0.1", resolve));
  try {
    await Promise.all([1, 2, 3].map(async (size) => {
      const data = randomBytes(size * 256 * 1024);
      const socket = net.connect(gateway.address().port, "127.0.0.1");
      await once(socket, "connect");
      socket.end(data);
      const parts = [];
      for await (const chunk of socket) parts.push(chunk);
      const result = Buffer.concat(parts);
      assert.equal(result.length, data.length);
      assert.ok(result.equals(data), "binary contents changed");
    }));
    assert.ok(frames > 90);
  } finally {
    a.close(); b.close();
    await Promise.all([new Promise((resolve) => echo.close(resolve)), new Promise((resolve) => gateway.close(resolve))]);
  }
});

test("refuses a connection when the other end cannot dial", { timeout: 3000 }, async () => {
  let a;
  let b;
  a = createTunnel((message) => setImmediate(() => void b.receive(message)), () => {});
  b = createTunnel((message) => setImmediate(() => void a.receive(message)), () => { throw new Error("unavailable"); });
  const server = net.createServer((socket) => a.open(socket, "one"));
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  try {
    const socket = net.connect(server.address().port, "127.0.0.1");
    socket.resume();
    await once(socket, "close");
  } finally {
    a.close(); b.close();
    await new Promise((resolve) => server.close(resolve));
  }
});

test("guest API checks HTTP and WebSocket origins and stops with its companion", { timeout: 30000 }, async () => {
  let requests = 0;
  const upstream = http.createServer((req, res) => {
    requests++;
    res.setHeader("content-type", "application/json");
    res.end(JSON.stringify({ name: "test-user" }));
  });
  await new Promise((resolve) => upstream.listen(0, "127.0.0.1", resolve));
  const root = fileURLToPath(new URL("../", import.meta.url));
  const program = `(${startGuest.toString()})(${createTunnel.toString()}, ${JSON.stringify(root)})`;
  const child = spawn(process.execPath, ["--input-type=module", "-e", program], { stdio: ["pipe", "pipe", "pipe"] });
  const prefix = "\x1eANASTRODEV ";
  const send = (message) => child.stdin.write(prefix + JSON.stringify(message) + "\n");
  const tunnel = createTunnel(send, async () => {
    const socket = net.connect(upstream.address().port, "127.0.0.1");
    await once(socket, "connect");
    return socket;
  });
  const heartbeat = setInterval(() => send({ type: "ping" }), 5000);
  let buffer = "";
  let errors = "";
  child.stderr.on("data", (bytes) => { errors += bytes; });
  const ready = new Promise((resolve, reject) => {
    child.once("error", reject);
    child.once("exit", () => reject(new Error("guest exited: " + errors)));
    child.stdout.on("data", (bytes) => {
      buffer += bytes;
      let newline;
      while ((newline = buffer.indexOf("\n")) !== -1) {
        const line = buffer.slice(0, newline);
        buffer = buffer.slice(newline + 1);
        if (!line.startsWith(prefix)) continue;
        const message = JSON.parse(line.slice(prefix.length));
        if (message.type === "ready") resolve(message.url);
        else if (message.type === "failed") reject(new Error(message.message));
        else void tunnel.receive(message);
      }
    });
  });
  try {
    const url = await ready;
    const who = await fetch(url + "/v1/auth/whoami", { headers: { origin: url } });
    assert.equal(who.status, 200);
    assert.deepEqual(await who.json(), { name: "test-user" });
    const count = requests;
    for (const headers of [{ origin: "http://evil.example" }, { "sec-fetch-site": "same-site" }]) {
      const refused = await fetch(url + "/v1/auth/whoami", { headers });
      assert.equal(refused.status, 403);
      await refused.text();
    }
    const status = await new Promise((resolve, reject) => {
      const req = http.get(url + "/v1/terminal", { headers: {
        origin: "http://evil.example", connection: "upgrade", upgrade: "websocket",
        "sec-websocket-key": "dGhlIHNhbXBsZSBub25jZQ==", "sec-websocket-version": "13",
      } }, (res) => { res.resume(); resolve(res.statusCode); });
      req.on("error", reject);
    });
    assert.equal(status, 404);
    assert.equal(requests, count, "a refused request reached the cluster");
    const exited = once(child, "exit");
    send({ type: "stop" });
    const [code] = await exited;
    assert.equal(code, 0);
    await assert.rejects(fetch(url + "/v1/auth/whoami"));
  } finally {
    clearInterval(heartbeat);
    tunnel.close();
    if (child.exitCode === null) child.kill("SIGTERM");
    upstream.closeAllConnections();
    await new Promise((resolve) => upstream.close(resolve));
  }
});

test("companion shutdown closes upgraded sockets", { timeout: 3000 }, async () => {
  const server = http.createServer();
  const close = trackConnections(server);
  server.on("upgrade", (_req, socket) => {
    socket.write("HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n");
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const socket = await new Promise((resolve, reject) => {
    const req = http.get(`http://127.0.0.1:${server.address().port}`, { headers: { connection: "upgrade", upgrade: "websocket" } });
    req.on("upgrade", (_res, upgraded) => resolve(upgraded));
    req.on("error", reject);
  });
  try {
    const ended = once(socket, "close");
    await close();
    await ended;
    assert.equal(server.listening, false);
  } finally {
    socket.destroy();
    await close();
  }
});
