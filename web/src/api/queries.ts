import { queryOptions } from "@tanstack/react-query";
import { ApiError, api, call } from "./client";
import { liveUp, pollUnlessLive } from "@/lib/live";
import type { MachineState } from "./types";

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

/** A project's shared notes (§15.3). */
export const projectNotesQuery = (project: string) =>
  queryOptions({
    queryKey: ["projects", project, "notes"],
    queryFn: () => call(api.GET("/v1/projects/{project}/notes", { params: { path: { project } } })),
  });

export const projectInferenceQuery = (project: string) =>
  queryOptions({
    queryKey: ["projects", project, "inference"],
    queryFn: () => call(api.GET("/v1/projects/{project}/inference", { params: { path: { project } } })),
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
    // Live hints refresh it; a slow poll stays for what they don't cover.
    refetchInterval: () => (liveUp() ? 60_000 : 15_000),
  });

/** What a new thread gets unless it asks otherwise: `[threads] default_access`. */
export const threadDefaultsQuery = queryOptions({
  queryKey: ["thread-defaults"],
  queryFn: () => call(api.GET("/v1/threads/defaults")),
  staleTime: Infinity,
});

export const threadQuery = (id: string) =>
  queryOptions({
    queryKey: ["thread", id],
    queryFn: () => call(api.GET("/v1/threads/{id}", { params: { path: { id } } })),
    refetchInterval: (q) => q.state.data?.thread.status === "failed" ? 3_000 : false,
  });

/** A thread's sub-agents (§14.16), oldest first, polled while any is at work. */
export const subagentsQuery = (thread: string) =>
  queryOptions({
    queryKey: ["threads", "subagents", thread],
    queryFn: () => call(api.GET("/v1/threads/{id}/subagents", { params: { path: { id: thread } } })),
    refetchInterval: (q) => ((q.state.data ?? []).some((s) => s.status === "running" || s.status === "waiting") ? 3_000 : 30_000),
  });

/** A thread's side chats (§14.14), newest first; under `threads`, so what refreshes the lists refreshes them. */
export const sideChatsQuery = (id: string) =>
  queryOptions({
    queryKey: ["threads", { sideOf: id }],
    queryFn: () => call(api.GET("/v1/threads/{id}/side-chats", { params: { path: { id } } })),
    refetchInterval: 15_000,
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

/** Not there: asked again, it won't be. */
const gone = (e: unknown) => e instanceof ApiError && e.status === 404;

export const machineQuery = (id: string) =>
  queryOptions({
    queryKey: ["machine", id],
    queryFn: () => call(api.GET("/v1/machines/{id}", { params: { path: { id } } })),
    refetchInterval: (q) => (gone(q.state.error) ? false : 3_000),
    retry: (n, e) => !gone(e) && n < 3,
  });

export const hostsQuery = queryOptions({
  queryKey: ["hosts"],
  queryFn: () => call(api.GET("/v1/hosts")),
  refetchInterval: 5_000,
  retry: false,
});

// macOS machines are offered only on a cluster with a Mac worker registered.
export const macWorkersQuery = queryOptions({
  ...hostsQuery,
  refetchInterval: false,
  select: (hosts) => hosts.some((h) => h.inventory?.capabilities?.includes("macos")),
});

export const apiKeysQuery = queryOptions({
  queryKey: ["api-keys"],
  queryFn: () => call(api.GET("/v1/auth/keys")),
});

export const devicesQuery = queryOptions({
  queryKey: ["devices"],
  queryFn: () => call(api.GET("/v1/auth/devices")),
});

export const invitesQuery = (org: string) =>
  queryOptions({
    queryKey: ["orgs", org, "invites"],
    queryFn: () => call(api.GET("/v1/orgs/{org}/invites", { params: { path: { org } } })),
  });

/** The control-plane nodes (`cluster:viewer`). */
export const nodesQuery = queryOptions({
  queryKey: ["nodes"],
  queryFn: () => call(api.GET("/v1/cluster/nodes")),
  refetchInterval: 30_000,
  retry: false,
});

// A cluster without inference answers 503 at once: no point retrying.
export const inferenceAccountsQuery = (org: string) =>
  queryOptions({
    queryKey: ["inference", org, "accounts"],
    queryFn: () => call(api.GET("/v1/inference/accounts", { params: { query: { org } } })),
    retry: false,
  });

export const inferenceAccountQuery = (id: string) =>
  queryOptions({
    queryKey: ["inference", "account", id],
    queryFn: () => call(api.GET("/v1/inference/accounts/{id}", { params: { path: { id } } })),
    retry: false,
  });

export const inferenceLoginQuery = (id: string) =>
  queryOptions({
    queryKey: ["inference", "login", id],
    queryFn: () => call(api.GET("/v1/inference/logins/{id}", { params: { path: { id } } })),
    retry: false,
  });

/** Usage in the org over the last 30 days: yours, or with `all` everyone's. */
export const inferenceUsageQuery = (org: string, all: boolean) =>
  queryOptions({
    queryKey: ["inference", org, "usage", { all }],
    queryFn: () => call(api.GET("/v1/inference/usage", { params: { query: { org, all } } })),
    retry: false,
  });

/** The machine's snapshots, newest first (§14.8); `head` keys it, so a new checkpoint asks again. */
export const machineHistoryQuery = (id: string, head?: string | null) =>
  queryOptions({
    queryKey: ["machine", id, "history", head ?? null],
    queryFn: () => call(api.GET("/v1/machines/{id}/history", { params: { path: { id }, query: { limit: 200 } } })),
    staleTime: Infinity,
  });

/** What the package firewall turned away for the machine, newest first. */
export const machinePackageRefusalsQuery = (id: string) =>
  queryOptions({
    queryKey: ["machine", id, "package-refusals"],
    queryFn: () =>
      call(api.GET("/v1/machines/{id}/package-refusals", { params: { path: { id }, query: { limit: 20 } } })),
    refetchInterval: 60_000,
    retry: false,
  });

/**
 * What changed between two snapshots (§13.11). Without `to` it's the head,
 * which `head` keys; two named snapshots never change. `ignoreWhitespace`
 * compares lines as `git diff -w` does; `path` is just that file's change.
 */
export const machineDiffQuery = (
  id: string,
  from: string,
  to?: string,
  head?: string | null,
  opts: { ignoreWhitespace?: boolean; path?: string } = {},
) =>
  queryOptions({
    queryKey: [
      "machine",
      id,
      "diff",
      from,
      to ?? { head: head ?? null },
      ...(opts.ignoreWhitespace || opts.path ? [{ ignoreWhitespace: !!opts.ignoreWhitespace, path: opts.path ?? null }] : []),
    ],
    queryFn: () =>
      call(
        api.GET("/v1/machines/{id}/diff", {
          params: {
            path: { id },
            query: {
              from,
              ...(to ? { to } : {}),
              ...(opts.ignoreWhitespace ? { ignore_whitespace: true } : {}),
              ...(opts.path ? { path: opts.path } : {}),
            },
          },
        }),
      ),
    staleTime: Infinity,
    retry: false,
  });

/** What's anywhere under the snapshot's root whose name contains `q`, by path (at most 200; `truncated` past that). */
export const machineFileSearchQuery = (id: string, fsId: string, q: string) =>
  queryOptions({
    queryKey: ["machine", id, "files", fsId, { search: q }],
    queryFn: () => call(api.GET("/v1/machines/{id}/files", { params: { path: { id }, query: { fs_id: fsId, search: q } } })),
    staleTime: Infinity,
    retry: false,
  });

/**
 * A directory's entries or a file's contents (base64; the first `limit`
 * bytes, 1 MiB by default) at a snapshot, which never changes.
 */
export const machineFilesQuery = (id: string, fsId: string, path: string, limit?: number) =>
  queryOptions({
    queryKey: ["machine", id, "files", fsId, path, ...(limit ? [{ limit }] : [])],
    queryFn: () =>
      call(
        api.GET("/v1/machines/{id}/files", {
          params: { path: { id }, query: { fs_id: fsId, ...(path ? { path } : {}), ...(limit ? { limit } : {}) } },
        }),
      ),
    staleTime: Infinity,
    retry: false,
  });

export const mcpServersQuery = (org: string) =>
  queryOptions({
    queryKey: ["mcp", org, "servers"],
    queryFn: () => call(api.GET("/v1/orgs/{org}/mcp-servers", { params: { path: { org } } })),
    retry: false,
  });

export const mcpToolsQuery = (org: string, id: string) =>
  queryOptions({
    queryKey: ["mcp", org, "tools", id],
    queryFn: () => call(api.GET("/v1/mcp-servers/{id}/tools", { params: { path: { id } } })),
    retry: false,
    staleTime: 60_000,
  });

// The GitHub App and its installations (§19.1). A 409 says there's no app
// yet and a 503 that GitHub is off, so neither is retried.
export const githubAppQuery = queryOptions({
  queryKey: ["github", "app"],
  queryFn: () => call(api.GET("/v1/integrations/github/app")),
  retry: false,
});

export const githubUserQuery = queryOptions({
  queryKey: ["github", "user"],
  queryFn: () => call(api.GET("/v1/integrations/github/user")),
  retry: false,
});

export const githubUserEmailsQuery = queryOptions({
  queryKey: ["github", "user", "emails"],
  queryFn: () => call(api.GET("/v1/integrations/github/user/emails")),
  retry: false,
});

export const orgInstallationsQuery = (org: string) =>
  queryOptions({
    queryKey: ["github", "installations", org],
    queryFn: () => call(api.GET("/v1/orgs/{org}/github/installations", { params: { path: { org } } })),
    retry: false,
  });

/** Every installation, as GitHub reports them (cluster admins). */
export const allInstallationsQuery = queryOptions({
  queryKey: ["github", "installations", "all"],
  queryFn: () => call(api.GET("/v1/integrations/github/installations")),
  retry: false,
});

export const projectReposQuery = (project: string) =>
  queryOptions({
    queryKey: ["project", project, "repos"],
    queryFn: () => call(api.GET("/v1/projects/{project}/repos", { params: { path: { project } } })),
    retry: false,
  });

export const availableReposQuery = (project: string) =>
  queryOptions({
    queryKey: ["project", project, "repos", "available"],
    queryFn: () => call(api.GET("/v1/projects/{project}/repos/available", { params: { path: { project } } })),
    retry: false,
  });

export const projectMembersQuery = (project: string) =>
  queryOptions({
    queryKey: ["project", project, "members"],
    queryFn: () => call(api.GET("/v1/projects/{project}/members", { params: { path: { project } } })),
    retry: false,
  });

// 1Password (§19.4): the org's connections and your personal ones, and the
// binding picker's items and fields (names and references, never values).
export const opConnectionsQuery = (org: string) =>
  queryOptions({
    queryKey: ["secrets", org, "connections"],
    queryFn: () => call(api.GET("/v1/orgs/{org}/secrets/connections", { params: { path: { org } } })),
    retry: false,
  });

export const opItemsQuery = (org: string, connection: string, vault: string) =>
  queryOptions({
    queryKey: ["secrets", org, "items", connection, vault],
    queryFn: () =>
      call(api.GET("/v1/orgs/{org}/secrets/connections/{connection}/vaults/{vault}/items", { params: { path: { org, connection, vault } } })),
    retry: false,
    staleTime: 60_000,
  });

export const opItemQuery = (org: string, connection: string, vault: string, item: string) =>
  queryOptions({
    queryKey: ["secrets", org, "item", connection, vault, item],
    queryFn: () =>
      call(
        api.GET("/v1/orgs/{org}/secrets/connections/{connection}/vaults/{vault}/items/{item}", {
          params: { path: { org, connection, vault, item } },
        }),
      ),
    retry: false,
    staleTime: 60_000,
  });

/** The org's git identity and branch policy (§19.2). */
export const gitSettingsQuery = (org: string) =>
  queryOptions({
    queryKey: ["git", org],
    queryFn: () => call(api.GET("/v1/orgs/{org}/git", { params: { path: { org } } })),
    retry: false,
  });

/** A project's boards (docs/boards.md), each with its columns. */
export const boardsQuery = (project: string) =>
  queryOptions({
    queryKey: ["boards", project],
    queryFn: () => call(api.GET("/v1/projects/{project}/boards", { params: { path: { project } } })),
    refetchInterval: pollUnlessLive(15_000),
  });

/** A project's triggers (docs/board-automation.md §9); live hints refresh them. */
export const triggersQuery = (project: string) =>
  queryOptions({
    queryKey: ["triggers", project],
    queryFn: () => call(api.GET("/v1/projects/{project}/triggers", { params: { path: { project } } })),
    refetchInterval: pollUnlessLive(30_000),
  });

/** A board and its cards: live hints refresh it, and while the stream is down it's polled often. */
export const boardQuery = (project: string, board: string) =>
  queryOptions({
    queryKey: ["boards", project, board],
    queryFn: () => call(api.GET("/v1/projects/{project}/boards/{board}", { params: { path: { project, board } } })),
    refetchInterval: pollUnlessLive(5_000),
  });
