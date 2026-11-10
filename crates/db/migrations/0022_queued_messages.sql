-- Messages queued behind a thread's work (§14.6). Pi's inbox keeps what the
-- model gets; the sidecar keeps what the list shows besides, the attachments'
-- names and when each was sent, under the submission's request ID, written
-- before Pi admits it, so any sidecar listing the inbox finds it. Rows for
-- messages that ran at once, or have left the queue, are swept.
create table pi.queued (
    thread_id   uuid        not null references pi.threads (thread_id) on delete cascade,
    request_id  text        not null,
    -- `[{name, media_type}]`
    attachments jsonb       not null default '[]',
    created_at  timestamptz not null default now(),
    primary key (thread_id, request_id)
);
