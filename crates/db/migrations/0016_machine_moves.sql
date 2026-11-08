-- Graceful moves (§13.7, §13.11 `Machine.Move`, §9.6 drains). A move asked
-- for keeps the machine running on `move_from` until schedd has a target
-- with room for it (`move_to`, which the request may name); then the machine
-- is pending: its old host checkpoints it, unmounts and releases the lease,
-- and once no runner holds the branch schedd places it on `move_to`, which
-- mounts the head under a new epoch and boots it.
alter table machines.machines
    add column move_from uuid references machines.hosts (id) on delete set null,
    add column move_to   uuid references machines.hosts (id) on delete set null,
    -- Why it hasn't left yet: no host has room, or the old one still holds
    -- the workspace.
    add column move_waiting text;

create index machines_move_idx on machines.machines (move_from) where move_from is not null;
