import type { components } from "./cluster";

type S = components["schemas"];

export type Org = S["Org"];
export type Project = S["Project"];
export type Member = S["Member"];
export type WhoAmI = S["WhoAmI"];
export type Thread = S["Thread"];
export type ThreadDetail = S["ThreadDetail"];
export type ThreadStatus = S["ThreadStatus"];
export type ThreadEntry = S["ThreadEntry"];
export type ThreadEntries = S["ThreadEntries"];
export type Approval = S["Approval"];
export type Branch = S["Branch"];
export type QueuedMessage = S["QueuedMessage"];
export type Machine = S["Machine"];
export type MachineState = S["MachineState"];
export type Host = S["Host"];
export type WebLogin = S["WebLogin"];
export type WebSession = S["WebSession"];
export type AuthMethods = S["AuthMethods"];
export type Passkey = S["Passkey"];
export type OidcIdentity = S["OidcIdentity"];
export type ApiToken = S["ApiToken"];
