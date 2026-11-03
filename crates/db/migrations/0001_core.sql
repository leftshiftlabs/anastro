-- Core schema: events and consumer cursors (§6.7).
-- Rules (§6.4): every table has a primary key, no large objects, no unlogged tables,
-- entity ids are UUIDv7; the events id is the only sequence.

create schema if not exists core;

create table core.events (
    id         bigserial primary key,
    type       text        not null,
    subject    text        not null,
    payload    jsonb       not null default '{}'::jsonb,
    created_at timestamptz not null default now()
);

create index events_subject_idx on core.events (subject, id);

create table core.consumer_offsets (
    consumer   text        primary key,
    last_id    bigint      not null default 0,
    updated_at timestamptz not null default now()
);

create function core.notify_event() returns trigger language plpgsql as $$
begin
    perform pg_notify('anastro_events', new.id::text);
    return null;
end $$;

create trigger events_notify after insert on core.events
    for each row execute function core.notify_event();
