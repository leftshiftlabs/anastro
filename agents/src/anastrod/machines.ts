// The machine API the tools call (§14.3, §15.5), in openapi-typescript's shape.
//
// The machine types come from ./cluster.d.ts. The paths below aren't in the
// cluster API yet (checkpoints, diffs, restores and moves come with DWFS on
// machines); they're written by hand from the spec until they are.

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
  "/v1/machines/{id}/checkpoint": {
    parameters: { query?: never; header?: never; path?: never; cookie?: never };
    post: Op<Id, never, never, { fs_id: string }>;
  };
  "/v1/machines/{id}/diff": {
    parameters: { query?: never; header?: never; path?: never; cookie?: never };
    get: Op<Id, { from: string; to?: string }, never, { diff: string }>;
  };
  "/v1/machines/{id}/restore": {
    parameters: { query?: never; header?: never; path?: never; cookie?: never };
    post: Op<Id, never, { fs_id: string }, Machine>;
  };
}
