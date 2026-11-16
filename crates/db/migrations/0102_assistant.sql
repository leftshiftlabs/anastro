-- The assistant (docs/assistant.md): a per-person, per-org agent that sleeps
-- between bounded runs. Its home thread is the conversation with its person;
-- each run is a fresh thread, a child of the home thread.

alter table threads.threads add column kind text not null default 'thread'
    check (kind in ('thread', 'assistant_home', 'assistant_run'));

create schema assistant;

create table assistant.assistants (
    id             uuid        primary key,
    org_id         uuid        not null references auth.orgs (id) on delete cascade,
    user_id        uuid        not null references auth.users (id) on delete cascade,
    timezone       text        not null default 'UTC',
    -- The projects it reads and acts in (§6.2); the person's one-off project first.
    projects       uuid[]      not null default '{}',
    model          text,
    -- Background runs' model; the home thread's when unset (§6.8).
    run_model      text,
    -- How long a thread waits on its person before the assistant hears of it.
    nudge_after    interval    not null default interval '30 minutes',
    -- How long an event waits for others to batch with (§3.3).
    batch_window   interval    not null default interval '30 seconds',
    paused_until   timestamptz,
    home_thread_id uuid        references threads.threads (id) on delete set null,
    -- The run at work, if any; one at a time (§3.3).
    active_run     uuid        references threads.threads (id) on delete set null,
    active_since   timestamptz,
    created_at     timestamptz not null default now(),
    updated_at     timestamptz not null default now(),
    unique (org_id, user_id)
);

-- What woke, or will wake, a run (§3.1).
create table assistant.inbox (
    id            bigserial   primary key,
    assistant_id  uuid        not null references assistant.assistants (id) on delete cascade,
    source        text        not null check (source in ('thread', 'timer', 'feedback', 'manual')),
    dedupe_key    text        not null,
    -- `thread:<id>`, `timer:<id>`: re-authorized when it's claimed.
    subject       text        not null,
    payload       jsonb       not null default '{}'::jsonb,
    available_at  timestamptz not null default now(),
    status        text        not null default 'pending'
                  check (status in ('pending', 'claimed', 'done', 'dropped')),
    reason        text,
    attempts      integer     not null default 0,
    run_thread_id uuid        references threads.threads (id) on delete set null,
    note          text,
    created_at    timestamptz not null default now(),
    unique (assistant_id, dedupe_key)
);
create index inbox_claimable on assistant.inbox (assistant_id, available_at) where status = 'pending';

-- Threads the assistant started for its person, by the tool call that did.
create table assistant.started_threads (
    assistant_id uuid        not null references assistant.assistants (id) on delete cascade,
    thread_id    uuid        not null references threads.threads (id) on delete cascade,
    call         text        not null,
    created_at   timestamptz not null default now(),
    primary key (assistant_id, thread_id),
    unique (assistant_id, call)
);

-- Follow-ups (once) and schedules (recurring), §4.
create table assistant.timers (
    id           uuid        primary key,
    assistant_id uuid        not null references assistant.assistants (id) on delete cascade,
    kind         text        not null check (kind in ('follow_up', 'schedule')),
    name         text,
    -- `every 4h`, `daily 08:00`, `weekdays 08:00`, in the assistant's timezone.
    every        text,
    note         text        not null,
    next_fire_at timestamptz not null,
    created_by   text        not null,
    enabled      boolean     not null default true,
    created_at   timestamptz not null default now(),
    check ((kind = 'schedule') = (every is not null))
);
create unique index timers_name on assistant.timers (assistant_id, name) where name is not null;
create index timers_due on assistant.timers (next_fire_at) where enabled;

-- Memory files (§5): curated, capped, every change kept for a while.
create table assistant.memory (
    assistant_id uuid        not null references assistant.assistants (id) on delete cascade,
    path         text        not null,
    content      text        not null,
    version      integer     not null default 1,
    updated_by   text        not null,
    updated_at   timestamptz not null default now(),
    primary key (assistant_id, path)
);

create table assistant.memory_revisions (
    id           bigserial   primary key,
    assistant_id uuid        not null references assistant.assistants (id) on delete cascade,
    path         text        not null,
    -- What it held before this change; null when the change created it.
    previous     text,
    version      integer     not null,
    changed_by   text        not null,
    changed_at   timestamptz not null default now()
);
create index memory_revisions_path on assistant.memory_revisions (assistant_id, path, id);

-- What it told its person (§7).
create table assistant.outbox (
    id            uuid        primary key,
    assistant_id  uuid        not null references assistant.assistants (id) on delete cascade,
    run_thread_id uuid        references threads.threads (id) on delete set null,
    kind          text        not null check (kind in ('message', 'approval', 'question')),
    urgency       text        not null check (urgency in ('low', 'normal', 'high')),
    title         text        not null,
    body          text        not null default '',
    links         jsonb       not null default '[]'::jsonb,
    dedupe_key    text,
    created_at    timestamptz not null default now(),
    read_at       timestamptz,
    feedback      text        check (feedback in ('useful', 'not_useful')),
    feedback_note text,
    unique (assistant_id, dedupe_key)
);
create index outbox_recent on assistant.outbox (assistant_id, created_at desc);

-- The next time a schedule fires strictly after `after`, in `tz`:
-- `every <n>m|h`, `daily HH:MM` or `weekdays HH:MM`. Null when it doesn't parse.
create function assistant.next_fire(every text, tz text, after timestamptz) returns timestamptz
language plpgsql stable as $$
declare
    m text[];
    local_day date;
    candidate timestamptz;
begin
    m := regexp_match(every, '^every ([0-9]+)(m|h)$');
    if m is not null then
        return after + make_interval(mins => m[1]::int * case m[2] when 'h' then 60 else 1 end);
    end if;
    m := regexp_match(every, '^(daily|weekdays) ([0-9]{1,2}):([0-9]{2})$');
    if m is null then
        return null;
    end if;
    local_day := (after at time zone tz)::date;
    for i in 0..8 loop
        candidate := ((local_day + i) + make_time(m[2]::int, m[3]::int, 0)) at time zone tz;
        if candidate > after and (m[1] = 'daily' or extract(isodow from local_day + i) < 6) then
            return candidate;
        end if;
    end loop;
    return null;
end $$;

-- Thread run-state changes as events (§8.1), for the assistant's consumer.
create function threads.emit_status_changed() returns trigger language plpgsql as $$
begin
    if new.status is distinct from old.status then
        insert into core.events (type, subject, payload)
        select 'thread.status_changed', 'thread:' || t.id,
               jsonb_build_object('thread', t.id, 'project', t.project_id, 'acting_as', t.acting_as,
                                  'kind', t.kind, 'title', t.title, 'from', old.status, 'to', new.status,
                                  'waiting_on', new.waiting_on)
          from threads.threads t where t.id = new.thread_id;
    end if;
    return null;
end $$;

create trigger emit_status_changed after update of status on pi.threads
    for each row execute function threads.emit_status_changed();

-- The assistant's events consumer starts at the events there are now.
insert into core.consumer_offsets (consumer, last_id)
select 'assistant-events', coalesce(max(id), 0) from core.events;
