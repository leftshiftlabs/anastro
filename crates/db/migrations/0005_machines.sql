-- Machines, the hosts they run on, and bash runs (§6.6, §14).
-- apid writes what people and threads ask for (desired state); host agents
-- report what runs (observed state) through apid's anastro/agent/1; schedd
-- places machines and reconciles the two.

create schema if not exists machines;

-- A host agent: one per Anastro node with the worker role (§2.3). Registered
-- with a proof from its node's key (anastro/agent/1), which enrolls its
-- endpoint (§11.4).
create table machines.hosts (
    id             uuid        primary key,
    node           text        not null unique,
    endpoint_id    text        not null unique,
    -- agent_proto::Inventory, as last registered.
    inventory      jsonb       not null,
    -- node.worker.taints from the node's config, as the host agent reports them.
    taints         text[]      not null default '{}',
    -- `anastroctl hosts cordon`: carries draining:NoSchedule (§9.6).
    cordoned       boolean     not null default false,
    -- Free resources the host reported with its last heartbeat.
    free           jsonb       not null default '{}'::jsonb,
    -- ready: heartbeating. unreachable: missed its lease, machines left where
    -- they are. lost: gone long enough that its machines were moved (§14.10).
    state          text        not null default 'ready'
                               check (state in ('ready', 'unreachable', 'lost')),
    last_heartbeat timestamptz not null default now(),
    registered_at  timestamptz not null default now(),
    updated_at     timestamptz not null default now()
);

create table machines.machines (
    id                uuid        primary key,
    project_id        uuid        not null references auth.projects (id) on delete restrict,
    name              text        not null,
    -- Whose access the machine acts with when unattached (§18.6). A user or a
    -- service account, so no foreign key.
    owner_id          uuid        not null,
    -- Who created it: user, thread or service_account (§14.4).
    creator_kind      text        not null check (creator_kind in ('user', 'thread', 'service_account')),
    creator_id        uuid        not null,
    -- The thread it's attached to (§14.1). No foreign key until threads exist.
    thread_id         uuid,
    state             text        not null default 'pending'
                                  check (state in ('pending', 'starting', 'running', 'stopping',
                                                   'stopped', 'failed', 'destroying', 'destroyed')),
    desired_state     text        not null default 'running'
                                  check (desired_state in ('running', 'stopped', 'destroyed')),
    -- Bumped on every change to the spec, the desired state or the host; a
    -- host's report counts only for the generation it was reached for.
    generation        bigint      not null default 1,
    host_id           uuid        references machines.hosts (id) on delete set null,
    -- agent_proto::Environment.
    environment       jsonb       not null,
    cpus              integer     not null check (cpus > 0),
    memory_bytes      bigint      not null check (memory_bytes > 0),
    disk_bytes        bigint      not null check (disk_bytes > 0),
    env               jsonb       not null default '{}'::jsonb,
    -- Taints it may land on (controlplane:trusted-only, ...).
    tolerations       text[]      not null default '{}',
    ip                text,
    error             text,
    last_activity     timestamptz,
    running_since     timestamptz,
    created_at        timestamptz not null default now(),
    updated_at        timestamptz not null default now(),
    destroyed_at      timestamptz
);

-- Names are unique in a project among machines that still exist.
create unique index machines_project_name_idx on machines.machines (project_id, name)
    where state <> 'destroyed';
create index machines_host_idx on machines.machines (host_id) where host_id is not null;
create index machines_thread_idx on machines.machines (thread_id) where thread_id is not null;
-- What the scheduler picks up: new and resumed machines, and those whose
-- host was lost. One still on a host (its disk is there) waits for room on it.
create index machines_pending_idx on machines.machines (created_at) where state = 'pending';

-- A bash call, by its idempotency key (§14.9): a retry with the same key
-- returns the recorded result and never runs the command again.
create table machines.bash_runs (
    id              uuid        primary key,
    machine_id      uuid        not null references machines.machines (id) on delete cascade,
    idempotency_key text        not null,
    command         text        not null,
    commit          boolean     not null,
    -- running, then exited (a code or a signal) or interrupted (the host or
    -- its connection went away first: never re-run, §14.10).
    status          text        not null default 'running'
                                check (status in ('running', 'exited', 'interrupted')),
    host_id         uuid,
    exit_code       integer,
    signal          integer,
    -- stdout and stderr interleaved as they arrived, capped.
    output          text        not null default '',
    error           text,
    started_at      timestamptz not null default now(),
    finished_at     timestamptz,
    unique (machine_id, idempotency_key)
);

create index bash_runs_running_idx on machines.bash_runs (machine_id) where status = 'running';
