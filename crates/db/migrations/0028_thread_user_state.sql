-- Each person's own place for a thread in their sidebar (§14.13, §15.2):
-- pinned (in their order), settled, snoozed, and how far they've read.
-- Threads are shared; this isn't. No row is the default: not pinned, not
-- settled, not snoozed, auto-settled after the days they set, never read.
create table threads.thread_user_state (
    user_id         uuid        not null references auth.users (id) on delete cascade,
    thread_id       uuid        not null references threads.threads (id) on delete cascade,
    pinned_at       timestamptz,
    pin_order       bigint,
    -- Settled, or un-settled, by hand: each holds until the thread's next activity.
    settled_at      timestamptz,
    unsettled_at    timestamptz,
    -- Kept, once passed, until they look at the thread (it "woke").
    snoozed_until   timestamptz,
    -- Off: inactivity never settles it.
    auto_settle     boolean     not null default true,
    -- The newest Pi entry they've seen; unread when the thread has a newer one.
    last_seen_entry bigint,
    primary key (user_id, thread_id)
);

create index thread_user_state_thread_idx on threads.thread_user_state (thread_id);

-- What a waiting thread waits on, for the lists' labels.
alter table pi.threads
    add column waiting_on text check (waiting_on in ('approval', 'question'));
