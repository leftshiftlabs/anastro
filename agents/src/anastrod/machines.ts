// The machine API the tools call (§14.3, §15.5), in openapi-typescript's shape.
//
// Written by hand from the spec while /v1/machines is built alongside this
// sidecar: once it is in api/openapi/cluster.json, `bun run codegen` puts it
// in ./cluster.d.ts and this file goes away.

export type Machine = {
  id: string;
  name: string;
  project: string;
  state: "running" | "stopped" | "destroyed" | string;
  host?: string | null;
  /** The thread it's attached to, if any. */
  thread?: string | null;
  /** Its head snapshot (`fs_id`). */
  head?: string | null;
  environment?: string | null;
};

export type CreateMachine = {
  project: string;
  name?: string;
  environment?: string;
  capabilities?: string[];
  /** Start from this snapshot instead of an empty workspace. */
  from?: string;
  /** Attach it to this thread as it's created. */
  thread?: string;
};

export type BashResult = {
  exit_code: number | null;
  output: string;
  fs_before?: string | null;
  fs_after?: string | null;
  interrupted?: boolean;
};

type Json<T> = { content: { "application/json": T } };
type Op<Path, Query, Body, Res> = {
  parameters: { query?: Query; header?: never; cookie?: never } & ([Path] extends [never] ? { path?: never } : { path: Path });
  responses: { 200: Json<Res>; 201: Json<Res> };
} & ([Body] extends [never] ? { requestBody?: never } : { requestBody: Json<Body> });
type Id = { id: string };

export interface MachinePaths {
  "/v1/machines": {
    parameters: { query?: never; header?: never; path?: never; cookie?: never };
    get: Op<never, { project?: string; thread?: string; attached?: boolean; state?: string }, never, Machine[]>;
    post: Op<never, never, CreateMachine, Machine>;
  };
  "/v1/machines/{id}": {
    parameters: { query?: never; header?: never; path?: never; cookie?: never };
    get: Op<Id, never, never, Machine>;
    delete: Op<Id, never, never, Machine>;
  };
  "/v1/machines/{id}/attach": {
    parameters: { query?: never; header?: never; path?: never; cookie?: never };
    post: Op<Id, never, { thread: string; force?: boolean }, Machine>;
  };
  "/v1/machines/{id}/detach": {
    parameters: { query?: never; header?: never; path?: never; cookie?: never };
    post: Op<Id, never, never, Machine>;
  };
  "/v1/machines/{id}/spin-down": {
    parameters: { query?: never; header?: never; path?: never; cookie?: never };
    post: Op<Id, never, never, Machine>;
  };
  "/v1/machines/{id}/move": {
    parameters: { query?: never; header?: never; path?: never; cookie?: never };
    post: Op<Id, never, { selector: string }, Machine>;
  };
  "/v1/machines/{id}/bash": {
    parameters: { query?: never; header?: never; path?: never; cookie?: never };
    post: Op<Id, never, { cmd: string; commit?: boolean }, BashResult>;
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
