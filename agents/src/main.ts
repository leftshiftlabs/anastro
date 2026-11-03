import { createApp } from "./app";

const port = Number(process.env.ANASTRO_AGENTS_PORT ?? 7445);
const hostname = process.env.ANASTRO_AGENTS_HOST ?? "127.0.0.1";

Bun.serve({ port, hostname, fetch: createApp().fetch });
console.log(`anastro-agents listening on http://${hostname}:${port}`);
