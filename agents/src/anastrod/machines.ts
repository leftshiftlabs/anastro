// The machine API the tools call (§14.3, §15.5), in openapi-typescript's shape.
//
// The machine types come from ./cluster.d.ts, generated from the cluster API.

import type { components } from "./cluster";

export type Machine = components["schemas"]["Machine"];
export type BashResult = components["schemas"]["BashResult"];
