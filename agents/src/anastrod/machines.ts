// The machine API the tools call (§14.3, §15.5), in openapi-typescript's shape.
//
// The machine types come from ./cluster.d.ts, generated from the cluster API.
// Moves aren't in it yet; their path is written by hand from the spec until
// it is.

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
  "/v1/machines/{id}/move": {
    parameters: { query?: never; header?: never; path?: never; cookie?: never };
    post: Op<Id, never, { selector: string }, Machine>;
  };
}
