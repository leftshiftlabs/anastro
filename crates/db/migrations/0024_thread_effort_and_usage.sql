-- How hard a thread's model thinks and whether it asks for a fast mode
-- (§14.6, §17.3), as the sidecar configured Pi with them, and the context
-- window of its model when apid knew it, for Pi's compaction (§14.9).
alter table pi.threads
    add column effort         text,
    add column fast           boolean not null default false,
    add column context_window bigint;

-- A thread's model use, summed for its page (§17.3).
create index usage_thread_idx on inference.usage (thread_id) where thread_id is not null;
