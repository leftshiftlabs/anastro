import { queryOptions } from "@tanstack/react-query";
import { api, call } from "./client";
import type { MachineState } from "./types";

export const healthQuery = queryOptions({
  queryKey: ["health"],
  queryFn: async () => {
    const { data, error } = await api.GET("/healthz");
    if (error) return error;
    return data;
  },
  refetchInterval: 10_000,
});

export const versionQuery = queryOptions({
  queryKey: ["version"],
  queryFn: () => call(api.GET("/v1/version")),
  staleTime: Infinity,
});

export const whoamiQuery = queryOptions({
  queryKey: ["whoami"],
  queryFn: () => call(api.GET("/v1/auth/whoami")),
  staleTime: 60_000,
});

export const orgsQuery = queryOptions({
  queryKey: ["orgs"],
  queryFn: () => call(api.GET("/v1/orgs")),
});

export const projectsQuery = queryOptions({
  queryKey: ["projects"],
  queryFn: () => call(api.GET("/v1/projects")),
});

export const membersQuery = (org: string) =>
  queryOptions({
    queryKey: ["orgs", org, "members"],
    queryFn: () => call(api.GET("/v1/orgs/{org}/members", { params: { path: { org } } })),
    staleTime: 60_000,
  });

export const threadsQuery = (project: string) =>
  queryOptions({
    queryKey: ["threads", { project }],
    queryFn: () => call(api.GET("/v1/threads", { params: { query: { project } } })),
    refetchInterval: 15_000,
  });

export const threadQuery = (id: string) =>
  queryOptions({
    queryKey: ["thread", id],
    queryFn: () => call(api.GET("/v1/threads/{id}", { params: { path: { id } } })),
  });

/** The newest page of a branch's log (the thread's current one by default). */
export const entriesQuery = (id: string, branch?: number) =>
  queryOptions({
    queryKey: ["thread", id, "entries", branch ?? "current"],
    queryFn: () =>
      call(api.GET("/v1/threads/{id}/entries", { params: { path: { id }, query: { limit: 200, branch } } })),
  });

export type MachineFilter = {
  project?: string;
  thread?: string;
  attached?: boolean;
  state?: MachineState;
};

// No event stream for machines yet: poll, faster than idle spin-down could surprise anyone.
export const machinesQuery = (filter: MachineFilter) =>
  queryOptions({
    queryKey: ["machines", filter],
    queryFn: () => call(api.GET("/v1/machines", { params: { query: filter } })),
    refetchInterval: 3_000,
  });

export const machineQuery = (id: string) =>
  queryOptions({
    queryKey: ["machine", id],
    queryFn: () => call(api.GET("/v1/machines/{id}", { params: { path: { id } } })),
    refetchInterval: 3_000,
  });

export const hostsQuery = queryOptions({
  queryKey: ["hosts"],
  queryFn: () => call(api.GET("/v1/hosts")),
  refetchInterval: 5_000,
  retry: false,
});

export const sessionsQuery = queryOptions({
  queryKey: ["sessions"],
  queryFn: () => call(api.GET("/v1/auth/sessions")),
});

export const methodsQuery = queryOptions({
  queryKey: ["auth-methods"],
  queryFn: () => call(api.GET("/v1/auth/methods")),
  staleTime: Infinity,
});

export const passkeysQuery = queryOptions({
  queryKey: ["passkeys"],
  queryFn: () => call(api.GET("/v1/auth/passkeys")),
});

export const identitiesQuery = queryOptions({
  queryKey: ["identities"],
  queryFn: () => call(api.GET("/v1/auth/identities")),
});

export const apiTokensQuery = queryOptions({
  queryKey: ["api-tokens"],
  queryFn: () => call(api.GET("/v1/auth/tokens")),
});
