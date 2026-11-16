-- Push notifications to people's phones (§15.7). A phone's app registers its
-- APNs device token under its device key; revoking the key drops it.
create table auth.push_tokens (
    endpoint_id text        primary key references auth.devices (endpoint_id) on delete cascade,
    token       text        not null unique,
    -- Issued by APNs's sandbox (a development-signed app), not production.
    sandbox     boolean     not null,
    updated_at  timestamptz not null default now()
);

-- A thread's run state changed in a way worth telling its people: it waits,
-- failed or finished, or stopped waiting (their badge counts one fewer).
-- Queued only when one of them has a phone to tell; apid sends it.
create table threads.push_outbox (
    id         bigserial   primary key,
    thread_id  uuid        not null references threads.threads (id) on delete cascade,
    previous   text        not null,
    status     text        not null,
    attempts   integer     not null default 0,
    next_at    timestamptz not null default now(),
    created_at timestamptz not null default now()
);
create index push_outbox_next_at on threads.push_outbox (next_at);

create function threads.queue_push() returns trigger language plpgsql as $$
begin
    if new.status is distinct from old.status
       and (old.status = 'waiting' or new.status in ('waiting', 'failed')
            or (new.status = 'idle' and old.status = 'running'))
       and exists (
           select from threads.threads t
             join auth.devices d on d.user_id in (t.created_by, t.acting_as)
             join auth.push_tokens p on p.endpoint_id = d.endpoint_id
            where t.id = new.thread_id and t.side_of is null and t.spawned_by is null)
    then
        insert into threads.push_outbox (thread_id, previous, status)
        values (new.thread_id, old.status, new.status);
        perform pg_notify('anastro_push', '');
    end if;
    return null;
end $$;

create trigger queue_push after update of status on pi.threads
    for each row execute function threads.queue_push();
