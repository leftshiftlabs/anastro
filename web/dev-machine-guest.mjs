// Serialized by dev-machine.mjs and run inside the selected checkout.
export async function startGuest(createTunnel, root) {
  const { createServer } = await import("node:net");
  const { createInterface } = await import("node:readline");
  const { pathToFileURL } = await import("node:url");
  const prefix = "\x1eANASTRODEV ";
  const send = (message) => process.stdout.write(prefix + JSON.stringify(message) + "\n");
  const tunnel = createTunnel(send, () => { throw new Error("guest accepts no reverse connections"); });
  let next = 0;
  let lastPing = Date.now();
  let vite;
  let stopping = false;
  const api = createServer({ allowHalfOpen: true }, (socket) => tunnel.open(socket, String(++next)));
  async function stop() {
    if (stopping) return;
    stopping = true;
    clearInterval(lease);
    tunnel.close();
    api.close();
    await vite?.close();
    process.exit(0);
  }
  // A disconnected terminal can remain as a guest session. End this dev
  // session if its companion disappears, so it never leaves API access open.
  const lease = setInterval(() => { if (Date.now() - lastPing > 20000) void stop(); }, 5000);
  createInterface({ input: process.stdin, terminal: false }).on("line", (line) => {
    if (!line.startsWith(prefix)) return;
    const message = JSON.parse(line.slice(prefix.length));
    if (message.type === "ping") lastPing = Date.now();
    else if (message.type === "stop") void stop();
    else void tunnel.receive(message);
  });
  process.on("SIGTERM", () => void stop());
  process.on("SIGINT", () => void stop());
  try {
    await new Promise((resolve, reject) => {
      api.once("error", reject);
      api.listen(0, "127.0.0.1", resolve);
    });
    process.env.ANASTRO_API = `http://127.0.0.1:${api.address().port}`;
    const { createServer: createVite } = await import(pathToFileURL(`${root}/web/node_modules/vite/dist/node/index.js`).href);
    vite = await createVite({
      root: `${root}/web`, configFile: `${root}/web/vite.config.ts`, clearScreen: false,
      server: { host: "127.0.0.1", port: 0, strictPort: true, open: false },
      plugins: [{
        name: "anastro-dev-api-origin",
        configureServer(server) {
          const foreign = (req) => {
            const path = new URL(req.url, "http://localhost").pathname;
            if (!["/v1", "/api", "/healthz", "/.anastroctl"].some((p) => path === p || path.startsWith(p + "/"))) return false;
            const port = server.httpServer.address().port;
            const hosts = [`127.0.0.1:${port}`, `localhost:${port}`, `[::1]:${port}`];
            const host = req.headers.host;
            const origin = req.headers.origin;
            const site = req.headers["sec-fetch-site"];
            return !hosts.includes(host) || (origin && origin !== `http://${host}`) || (site && site !== "same-origin" && site !== "none");
          };
          server.middlewares.use((req, res, next) => {
            if (foreign(req)) {
              res.writeHead(403);
              return res.end("cross-origin dev API requests are refused");
            }
            next();
          });
          // Vite's bypass runs before opening an upstream WebSocket too.
          for (const key of ["/v1", "/api", "/healthz", "/.anastroctl"]) {
            const configured = server.config.server.proxy?.[key];
            if (!configured) continue;
            const options = typeof configured === "string" ? { target: configured } : configured;
            const bypass = options.bypass;
            options.bypass = (req, res, opts) => foreign(req) ? false : bypass?.(req, res, opts);
            server.config.server.proxy[key] = options;
          }
        },
      }],
    });
    await vite.listen();
    send({ type: "ready", url: `http://127.0.0.1:${vite.httpServer.address().port}` });
  } catch (error) {
    send({ type: "failed", message: error.message });
    await stop();
  }
}
