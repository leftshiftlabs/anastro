-- People's actions on a thread's machines on their way to its log (§14.5):
-- written before the agents sidecar is asked, deleted once it has the entry,
-- so an unreachable sidecar or a restarted apid delays an entry rather than
-- losing it. The sidecar admits a request ID once, so a retry after an
-- answer that was lost makes no second entry.
create table threads.activity_outbox (
    -- Also the sidecar's request ID.
    id          uuid        primary key,
    thread_id   uuid        not null references threads.threads (id) on delete cascade,
    machine_id  uuid        not null references machines.machines (id) on delete cascade,
    -- What the sidecar is sent: `{text, data}`.
    body        jsonb       not null,
    -- The change to link once it's in the log, if the action changed files.
    snapshot_id text,
    created_at  timestamptz not null default now(),
    attempts    integer     not null default 0,
    next_at     timestamptz not null default now(),
    last_error  text
);

create index activity_outbox_next_idx on threads.activity_outbox (next_at);
