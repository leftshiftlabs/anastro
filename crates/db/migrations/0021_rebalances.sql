-- Rebalancing (§9.6 step 6): after a rollout, schedd live-moves machines,
-- `parallel` at a time per host, until no host's load is more than one
-- machine's share above the mean. One at a time; asking while one is under
-- way gets that one.
create table machines.rebalances (
    id           uuid primary key,
    requested_by text not null,
    -- Asked by a rollout after its last node: it moves nothing with
    -- `[machines.drain] rebalance = false`.
    after_rollout boolean not null default false,
    requested_at timestamptz not null default now(),
    finished_at  timestamptz,
    -- The moves schedd would still ask for, as it last planned them:
    -- `[{machine, name, from, to, memory_bytes}]`.
    planned jsonb not null default '[]',
    -- Why it ended without moving anything, if it did.
    note text
);

create unique index rebalances_current_idx on machines.rebalances ((true))
    where finished_at is null;

-- The moves a rebalance asked for. A machine moves at most once in each.
create table machines.rebalance_moves (
    rebalance_id uuid not null references machines.rebalances (id) on delete cascade,
    machine_id   uuid not null references machines.machines (id) on delete cascade,
    from_host    uuid references machines.hosts (id) on delete set null,
    to_host      uuid references machines.hosts (id) on delete set null,
    from_node    text not null,
    to_node      text not null,
    memory_bytes bigint not null,
    -- `moving`, then `moved`, or `skipped` (with why): it couldn't move, or
    -- something else ended its move.
    state        text not null check (state in ('moving', 'moved', 'skipped')),
    why          text,
    asked_at     timestamptz not null default now(),
    ended_at     timestamptz,
    primary key (rebalance_id, machine_id)
);

create index rebalance_moves_moving_idx on machines.rebalance_moves (rebalance_id)
    where state = 'moving';
