// Internal API of the Pi Durable sidecar (§14.9), described by api/openapi/agents.json.
// Only apid calls it. Submit, steer, rollback, fork, abort, retry and the event stream come next.
import { OpenAPIHono, createRoute, z } from "@hono/zod-openapi";

const Health = z.object({ status: z.enum(["ok"]) }).openapi("Health");

const health = createRoute({
  method: "get",
  path: "/healthz",
  operationId: "health",
  tags: ["system"],
  responses: {
    200: { description: "Healthy", content: { "application/json": { schema: Health } } },
  },
});

export function createApp() {
  const app = new OpenAPIHono();
  app.openapi(health, (c) => c.json({ status: "ok" as const }, 200));
  return app;
}

export function openapiDocument() {
  return createApp().getOpenAPI31Document({
    openapi: "3.1.0",
    info: { title: "Anastro agents (internal)", version: "0.1.0" },
  });
}
