-- Sub-agents (§14.16): threads an agent started, each in a context of its own
-- on a model it chose, possibly another provider's. `spawned_by` names the
-- thread whose agent started it, `spawned_call` the tool call that did, so a
-- retried call starts no second one. A sub-agent outlives its parent's
-- deletion as a thread of its own.
alter table threads.threads
    add column spawned_by   uuid references threads.threads (id) on delete set null,
    add column spawned_call text;

create unique index threads_spawned_call_idx on threads.threads (spawned_by, spawned_call)
    where spawned_by is not null and spawned_call is not null;
create index threads_spawned_by_idx on threads.threads (spawned_by) where spawned_by is not null;

-- Machines a thread lent its sub-agent: attached to the sub-agent until it's
-- done (or cancelled), then given back to the lender.
create table threads.lent_machines (
    thread_id   uuid        not null references threads.threads (id) on delete cascade,
    machine_id  uuid        not null references machines.machines (id) on delete cascade,
    lender      uuid        not null references threads.threads (id) on delete cascade,
    lent_at     timestamptz not null default now(),
    returned_at timestamptz,
    primary key (thread_id, machine_id)
);
