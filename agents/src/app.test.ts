import { expect, test } from "vitest";
import { createApp, openapiDocument } from "./app";

test("healthz", async () => {
  const res = await createApp().request("/healthz");
  expect(res.status).toBe(200);
  expect(await res.json()).toEqual({ status: "ok" });
});

test("every route is in the OpenAPI document", () => {
  expect(Object.keys(openapiDocument().paths ?? {})).toEqual(["/healthz"]);
});
