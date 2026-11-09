-- Live moves (§9.6, §13.7): a running machine moves to another host and
-- keeps running, its memory, disk and workspace handed over in one pause.
--
-- A machine's address is its own (`slot`, unique among machines that
-- exist), so it keeps it on any host.
alter table machines.machines
    add column slot integer check (slot > 0),
    -- `live` (the default for a move or drain) or `graceful`.
    add column move_mode text check (move_mode in ('live', 'graceful')),
    -- The move named its target: a failed attempt is tried there again.
    add column move_named boolean not null default false,
    -- It may fall back to a graceful move, and a drain may stop it when no
    -- host has room (`--allow-stop`, §9.6).
    add column move_allow_stop boolean not null default false,
    -- The live attempt under way, to `move_to`, and when it began.
    add column move_attempt uuid,
    add column move_attempt_at timestamptz,
    -- Attempts that failed, and the hosts they failed to.
    add column move_failures integer not null default 0,
    add column move_avoid uuid[] not null default '{}',
    -- `[machines.drain] max_pause` when the attempt began.
    add column move_max_pause_ms integer,
    -- How its last move went: `{live, from, to, pause_ms, max_pause_ms, at}`.
    add column last_move jsonb;

-- Existing machines keep the address their host gave them where it is
-- unique (the default network, 10.213.0.0/16, has slot n at .n+1); the rest
-- get one the next time they're placed.
with taken as (
    select id, ((split_part(ip, '.', 3)::int << 8) + split_part(ip, '.', 4)::int) - 1 as slot,
           count(*) over (partition by ip) as n
    from machines.machines
    where state <> 'destroyed' and ip ~ '^10\.213\.[0-9]+\.[0-9]+$'
)
update machines.machines m set slot = t.slot from taken t
where m.id = t.id and t.n = 1 and t.slot > 0;

create unique index machines_slot_idx on machines.machines (slot)
    where slot is not null and state <> 'destroyed';
create index machines_move_attempt_idx on machines.machines (move_to)
    where move_attempt is not null;
