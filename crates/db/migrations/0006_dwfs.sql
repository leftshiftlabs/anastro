-- The DWFS catalog (§13.9): workspaces, branches with their epochs, snapshots,
-- leases, packs and the location index, retention roots and usage. Written by
-- apid (dwfs/1) and schedd (GC); keyless: IDs here are keyed hashes.

create schema dwfs;

-- Per-org DWFS state. keyd fills the key columns (§13.13).
create table dwfs.orgs (
    org_id       uuid        primary key references auth.orgs (id),
    key_provider text        not null default 'builtin',
    wrapped_ock  bytea,
    created_at   timestamptz not null default now(),
    -- When GC last read the org's retention roots (see snapshots.live_at).
    marked_at    timestamptz
);

-- A workspace and all its forks share a lineage and its metadata key.
create table dwfs.lineages (
    id          uuid        primary key,
    org_id      uuid        not null references dwfs.orgs (org_id),
    wrapped_lmk bytea,
    created_at  timestamptz not null default now()
);

create table dwfs.workspaces (
    id         uuid        primary key,
    org_id     uuid        not null references dwfs.orgs (org_id),
    lineage_id uuid        not null references dwfs.lineages (id),
    name       text        not null,
    created_at timestamptz not null default now()
);

create index workspaces_lineage_idx on dwfs.workspaces (lineage_id);

-- Snapshot IDs are BLAKE3 hex (§13.3). `branch_id` is the branch a snapshot
-- was committed (or tried to commit) on; `seq` orders commits for the history
-- policy (§13.11).
create table dwfs.snapshots (
    id                   text        primary key check (id ~ '^[0-9a-f]{64}$'),
    org_id               uuid        not null references dwfs.orgs (org_id),
    lineage_id           uuid        not null references dwfs.lineages (id),
    workspace_id         uuid        not null references dwfs.workspaces (id),
    branch_id            uuid,
    parent               text        references dwfs.snapshots (id),
    epoch                bigint      not null,
    state                text        not null check (state in ('sealed', 'portable', 'orphaned')),
    format_version       text        not null,
    manifest_key         text        not null,
    seq                  bigint      generated always as identity,
    created_at           timestamptz not null default now(),
    committed_at         timestamptz,
    portable_at          timestamptz,
    orphaned_at          timestamptz,
    -- GC has read its ref manifest into dwfs.manifest_entries.
    manifest_ingested_at timestamptz,
    -- GC found no live snapshot that needs it; deleted after delete_after.
    unreferenced_at      timestamptz,
    -- The org's marked_at when GC last found it live. Only a snapshot live
    -- then, or newer, may become a retention root: an older one's packs may
    -- be gone.
    live_at              timestamptz
);

create index snapshots_org_idx on dwfs.snapshots (org_id);
create index snapshots_parent_idx on dwfs.snapshots (parent);
create index snapshots_branch_idx on dwfs.snapshots (branch_id, seq);

-- Every head CAS checks `epoch` (§13.7); each RW lease bumps it.
create table dwfs.branches (
    id           uuid        primary key,
    workspace_id uuid        not null references dwfs.workspaces (id),
    -- GC only deletes the head of a retired branch.
    head         text        references dwfs.snapshots (id) on delete set null,
    epoch        bigint      not null default 0,
    forked_from  text        references dwfs.snapshots (id) on delete set null,
    created_at   timestamptz not null default now(),
    updated_at   timestamptz not null default now(),
    -- The machine using it was destroyed: its head and history stop being roots.
    retired_at   timestamptz
);

create index branches_workspace_idx on dwfs.branches (workspace_id);

alter table dwfs.snapshots
    add foreign key (branch_id) references dwfs.branches (id);

-- Which runners may lease a workspace's branches and snapshots. The scheduler
-- grants a host when it places a machine there.
create table dwfs.grants (
    workspace_id uuid        not null references dwfs.workspaces (id) on delete cascade,
    runner       text        not null,
    mode         text        not null check (mode in ('rw', 'ro')),
    expires_at   timestamptz,
    created_at   timestamptz not null default now(),
    primary key (workspace_id, runner)
);

create table dwfs.leases (
    id           uuid        primary key,
    org_id       uuid        not null references dwfs.orgs (org_id),
    workspace_id uuid        not null references dwfs.workspaces (id),
    lineage_id   uuid        not null references dwfs.lineages (id),
    branch_id    uuid        references dwfs.branches (id),
    snapshot_id  text        references dwfs.snapshots (id) on delete cascade,
    mode         text        not null check (mode in ('rw', 'ro')),
    epoch        bigint      not null,
    runner       text        not null,
    expires_at   timestamptz not null,
    released_at  timestamptz,
    created_at   timestamptz not null default now(),
    check ((mode = 'rw') = (branch_id is not null)),
    check (mode = 'rw' or snapshot_id is not null)
);

-- Never two RW leases with one epoch on a branch (§16.3).
create unique index leases_rw_epoch_idx on dwfs.leases (branch_id, epoch) where mode = 'rw';
create index leases_runner_idx on dwfs.leases (runner) where released_at is null;

-- Packs are immutable and content-addressed (§13.8). `written_at` is the last
-- upload; `deleting` marks a pack GC is removing from the store (§13.12).
create table dwfs.packs (
    org_id           uuid        not null references dwfs.orgs (org_id),
    id               text        not null check (id ~ '^[0-9a-f]{64}$'),
    size             bigint      not null default 0,
    live_bytes       bigint      not null default 0,
    state            text        not null default 'live'
                                 check (state in ('live', 'superseded', 'tombstoned', 'deleting')),
    state_changed_at timestamptz not null default now(),
    written_at       timestamptz not null default now(),
    primary key (org_id, id)
);

create index packs_state_idx on dwfs.packs (state, state_changed_at) where state <> 'live';

-- Block or tree-node ID (32 bytes) → where its ciphertext is, per org.
create table dwfs.locations (
    org_id  uuid    not null,
    id      bytea   not null check (length(id) = 32),
    pack_id text    not null,
    "offset" bigint  not null check ("offset" >= 0),
    len     integer not null check (len > 0),
    primary key (org_id, id),
    foreign key (org_id, pack_id) references dwfs.packs (org_id, id) on delete cascade
);

create index locations_pack_idx on dwfs.locations (org_id, pack_id);

-- Each snapshot's ref manifest as GC read it: IDs added and removed relative
-- to its parent (§13.3).
create table dwfs.manifest_entries (
    snapshot_id text    not null references dwfs.snapshots (id) on delete cascade,
    id          bytea   not null check (length(id) = 32),
    removed     boolean not null,
    primary key (snapshot_id, id)
);

create table dwfs.pins (
    snapshot_id text        not null references dwfs.snapshots (id) on delete cascade,
    owner       text        not null,
    note        text,
    created_at  timestamptz not null default now(),
    primary key (snapshot_id, owner)
);

-- Published by Pi Durable deployments outside Anastro (§13.11). The IDs may
-- name snapshots this catalog doesn't hold (yet), so no foreign key.
create table dwfs.retain_sets (
    workspace_id uuid        not null references dwfs.workspaces (id),
    publisher    text        not null,
    seq          bigint      not null,
    snapshot_ids text[]      not null,
    updated_at   timestamptz not null default now(),
    primary key (workspace_id, publisher)
);

create table dwfs.provider_hints (
    snapshot_id text        not null references dwfs.snapshots (id) on delete cascade,
    runner      text        not null,
    reported_at timestamptz not null default now(),
    primary key (snapshot_id, runner)
);

-- Per workspace, and per org with a null workspace (§13.12).
create table dwfs.usage (
    org_id           uuid        not null references dwfs.orgs (org_id),
    workspace_id     uuid        references dwfs.workspaces (id) on delete cascade,
    referenced_bytes bigint      not null,
    exclusive_bytes  bigint      not null,
    tombstoned_bytes bigint      not null,
    computed_at      timestamptz not null default now(),
    unique nulls not distinct (org_id, workspace_id)
);

-- One row. While `restore_target` is set the catalog was restored (§13.14):
-- GC waits for the reindex since `reindex_since`.
create table dwfs.state (
    id                 boolean     primary key default true check (id),
    restore_target     timestamptz,
    restore_started_at timestamptz,
    reindex_since      timestamptz,
    last_gc_at         timestamptz,
    last_gc            jsonb
);

insert into dwfs.state default values;

-- Fence every runner after a point-in-time restore (§13.14): bump every
-- branch epoch, expire every lease, and hold GC for a reindex since `target`.
-- `machined` calls it once the restored database is up. A restore to the end
-- of the archive (null) may still have lost its last unarchived WAL, so it
-- reindexes the last day.
create function dwfs.begin_restore(target timestamptz) returns void
language sql as $$
    update dwfs.branches set epoch = epoch + 1, updated_at = now();
    update dwfs.leases set expires_at = now()
     where released_at is null and expires_at > now();
    update dwfs.state
       set restore_target = coalesce(target, now() - interval '1 day'),
           restore_started_at = now(),
           reindex_since = least(
               coalesce(reindex_since, coalesce(target, now() - interval '1 day')),
               coalesce(target, now() - interval '1 day'));
$$;
