// The machine API the tools call (§14.3, §15.5), in openapi-typescript's shape.
//
// The machine types come from ./cluster.d.ts, generated from the cluster API.
// Diffs aren't in it yet (they need a worker host with the workspace's key,
// §13.11); their path is written by hand from the spec until they are.

import type { components } from "./cluster";

export type Machine = components["schemas"]["Machine"];
export type BashResult = components["schemas"]["BashResult"];

type Json<T> = { content: { "application/json": T } };
type Op<Path, Query, Body, Res> = {
  parameters: { query?: Query; header?: never; cookie?: never } & ([Path] extends [never] ? { path?: never } : { path: Path });
  responses: { 200: Json<Res>; 201: Json<Res> };
} & ([Body] extends [never] ? { requestBody?: never } : { requestBody: Json<Body> });
type Id = { id: string };

export interface MachinePaths {
  "/v1/machines/{id}/diff": {
    parameters: { query?: never; header?: never; path?: never; cookie?: never };
    get: Op<Id, { from: string; to?: string }, never, { diff: string }>;
  };
}
