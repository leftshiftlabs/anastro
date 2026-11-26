-- The call that created a machine (its `Idempotency-Key`, §14.10), unique per
-- creator, so a retried `machine_create` gets the machine it made instead of a
-- second one.
alter table machines.machines add column created_call text;

create unique index machines_created_call_idx on machines.machines (creator_kind, creator_id, created_call)
    where created_call is not null;
