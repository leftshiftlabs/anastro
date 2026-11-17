-- The rest of the assistant (docs/assistant.md): hours, budget, models,
-- action classes and auto-review, watches and grants, proposals to its
-- person's instructions, and delivery beyond the assistant view.

alter table assistant.assistants
    -- The home thread's (§6.8); `model` is already there.
    add column effort        text,
    add column fast          boolean not null default false,
    add column run_effort    text,
    add column run_fast      boolean not null default false,
    -- Auto-review's model (§6.3); the smallest the org serves when unset.
    add column review_model  text,
    -- `HH:MM-HH:MM` in its timezone: check-ins run within working hours,
    -- and timers and notices wait out quiet hours (§4.2, §7.3, §9).
    add column working_hours text    not null default '09:00-18:00',
    add column working_days  text    not null default 'weekdays' check (working_days in ('weekdays', 'daily')),
    add column quiet_hours   text,
    -- Whether `high` notices break quiet hours (D9).
    add column quiet_high    boolean not null default true,
    -- Model tokens a day across its home thread and runs (§6.7).
    add column daily_budget  bigint  not null default 2000000 check (daily_budget > 0),
    add column budget_warned_on date,
    -- Why background runs wait, besides a pause: the model went away (§6.8).
    add column run_blocked   text check (run_blocked in ('model_unavailable')),
    -- §6.3: a class's rule (`act`, `review`, `ask`), and a tool's.
    add column class_rules   jsonb   not null default '{}'::jsonb,
    add column tool_rules    jsonb   not null default '{}'::jsonb;

alter table assistant.inbox drop constraint inbox_source_check;
alter table assistant.inbox add constraint inbox_source_check
    check (source in ('thread', 'github', 'timer', 'checkin', 'watch', 'feedback', 'manual'));
alter table assistant.inbox
    -- `high` rows skip the batching window and quiet hours.
    add column urgency  text not null default 'normal' check (urgency in ('normal', 'high')),
    -- The confirmed grant the row came with (§6.4).
    add column grant_id uuid;

alter table assistant.timers
    add column grant_id uuid,
    -- This schedule's runs' model (§6.8); `run_model` when unset.
    add column model    text;

-- Confirmed pre-approvals (§6.4): what a follow-up may do, on what, and the
-- person's words.
create table assistant.grants (
    id           uuid        primary key,
    assistant_id uuid        not null references assistant.assistants (id) on delete cascade,
    -- `create_thread`, `send_message`, `steer_thread`.
    actions      text[]      not null,
    -- `thread:<id>`, `pr:<repo>#<n>`, `project:<id>`.
    subjects     text[]      not null,
    -- What the person asked, quoted.
    request      text        not null,
    created_by   text        not null,
    created_at   timestamptz not null default now(),
    confirmed_at timestamptz,
    expires_at   timestamptz not null,
    revoked_at   timestamptz
);
create index grants_live on assistant.grants (assistant_id) where revoked_at is null;

-- Follow-ups on an event rather than a time (§4.4).
create table assistant.watches (
    id           uuid        primary key,
    assistant_id uuid        not null references assistant.assistants (id) on delete cascade,
    -- `thread:<id>` or `pr:<repo>#<n>`.
    subject      text        not null,
    -- The events that fire it: `finished`, `failed`, `waiting`, `review`, `comment`, `checks`, `merged`, `closed`; any when empty.
    events       text[]      not null default '{}',
    note         text        not null,
    grant_id     uuid        references assistant.grants (id) on delete set null,
    -- A timer that fires only if the watch hasn't by then.
    deadline     uuid        references assistant.timers (id) on delete set null,
    created_by   text        not null,
    created_at   timestamptz not null default now(),
    until_at     timestamptz not null
);
create index watches_subject on assistant.watches (subject);

-- Changes the assistant proposes to what only its person writes (D4).
create table assistant.proposals (
    id           uuid        primary key,
    assistant_id uuid        not null references assistant.assistants (id) on delete cascade,
    path         text        not null,
    content      text        not null,
    base_version integer     not null,
    reason       text        not null default '',
    created_by   text        not null,
    created_at   timestamptz not null default now(),
    decided_at   timestamptz,
    decision     text        check (decision in ('accepted', 'rejected'))
);

-- Auto-review's verdicts (§6.3), to show and to tune it by.
create table assistant.reviews (
    id           uuid        primary key,
    assistant_id uuid        not null references assistant.assistants (id) on delete cascade,
    thread_id    uuid        references threads.threads (id) on delete set null,
    tool         text        not null,
    summary      text        not null,
    verdict      text        not null check (verdict in ('approve', 'deny', 'escalate')),
    reason       text        not null default '',
    model        text,
    -- What the person did about it afterwards: approved an escalation, or
    -- flagged an approval (`overruled`, `flagged`).
    outcome      text        check (outcome in ('overruled', 'flagged')),
    created_at   timestamptz not null default now()
);
create index reviews_recent on assistant.reviews (assistant_id, created_at desc);

-- When a notice may go out beyond the assistant view (§7.3), and when it
-- was put before the home thread's model (§7.4).
alter table assistant.outbox
    add column deliver_after timestamptz not null default now(),
    add column in_home_at    timestamptz;

-- A notice's sends to a channel (§7.2): pending → attempting → delivered or failed.
create table assistant.deliveries (
    id         bigserial   primary key,
    outbox_id  uuid        not null references assistant.outbox (id) on delete cascade,
    channel    text        not null check (channel in ('push')),
    status     text        not null default 'pending' check (status in ('pending', 'attempting', 'delivered', 'failed')),
    attempts   integer     not null default 0,
    next_at    timestamptz not null,
    created_at timestamptz not null default now(),
    unique (outbox_id, channel)
);
create index deliveries_due on assistant.deliveries (next_at) where status in ('pending', 'attempting');

-- The end of the `HH:MM-HH:MM` window in `tz` that `at` falls in, or null
-- when it's outside it (or the window doesn't parse). A window may cross midnight.
create function assistant.window_end(win text, tz text, at timestamptz) returns timestamptz
language plpgsql stable as $$
declare
    m text[];
    s time;
    e time;
    t time;
    d date;
begin
    m := regexp_match(coalesce(win, ''), '^([0-9]{1,2}):([0-9]{2})-([0-9]{1,2}):([0-9]{2})$');
    if m is null then
        return null;
    end if;
    s := make_time(m[1]::int, m[2]::int, 0);
    e := make_time(m[3]::int, m[4]::int, 0);
    t := (at at time zone tz)::time;
    d := (at at time zone tz)::date;
    if s <= e then
        if t >= s and t < e then
            return (d + e) at time zone tz;
        end if;
    elsif t >= s then
        return ((d + 1) + e) at time zone tz;
    elsif t < e then
        return (d + e) at time zone tz;
    end if;
    return null;
end $$;

-- `weekly <day> HH:MM` too, for the weekly curation run (§5.4).
create or replace function assistant.next_fire(every text, tz text, after timestamptz) returns timestamptz
language plpgsql stable as $$
declare
    m text[];
    local_day date;
    candidate timestamptz;
    dow int;
begin
    m := regexp_match(every, '^every ([0-9]+)(m|h)$');
    if m is not null then
        return after + make_interval(mins => m[1]::int * case m[2] when 'h' then 60 else 1 end);
    end if;
    m := regexp_match(every, '^weekly (mon|tue|wed|thu|fri|sat|sun) ([0-9]{1,2}):([0-9]{2})$');
    if m is not null then
        dow := array_position(array['mon', 'tue', 'wed', 'thu', 'fri', 'sat', 'sun'], m[1]);
        local_day := (after at time zone tz)::date;
        for i in 0..8 loop
            candidate := ((local_day + i) + make_time(m[2]::int, m[3]::int, 0)) at time zone tz;
            if candidate > after and extract(isodow from local_day + i) = dow then
                return candidate;
            end if;
        end loop;
        return null;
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

-- The built-in schedules (§4.3) for assistants already on: connector
-- check-ins, off until their person turns them on, and weekly curation.
insert into assistant.timers (id, assistant_id, kind, name, every, note, next_fire_at, created_by, enabled)
select gen_random_uuid(), a.id, 'schedule', 'checkin', 'every 4h',
       'Check my connected apps for anything that needs me.',
       assistant.next_fire('every 4h', a.timezone, now()), 'user', false
from assistant.assistants a
on conflict do nothing;
insert into assistant.timers (id, assistant_id, kind, name, every, note, next_fire_at, created_by, enabled)
select gen_random_uuid(), a.id, 'schedule', 'dream', 'weekly sun 18:00',
       'Tidy your memory: what you learned this week, tasks that are done, duplicates.',
       assistant.next_fire('weekly sun 18:00', a.timezone, now()), 'user', true
from assistant.assistants a
on conflict do nothing;

-- When a notice may go out beyond the assistant view (§7.3, D9): `low` ones
-- only in the next brief; approvals, questions and `normal` ones after quiet
-- hours; `high` ones now unless its person said quiet hours hold for them
-- too; and at most 6 `normal` ones an hour, the rest held an hour.
create function assistant.schedule_delivery() returns trigger language plpgsql as $$
declare
    a record;
    quiet_end timestamptz;
begin
    select timezone, quiet_hours, quiet_high into a from assistant.assistants where id = new.assistant_id;
    quiet_end := assistant.window_end(a.quiet_hours, a.timezone, now());
    if new.urgency = 'low' then
        new.deliver_after := 'infinity';
    elsif quiet_end is not null and not (new.kind = 'message' and new.urgency = 'high' and a.quiet_high) then
        new.deliver_after := quiet_end;
    elsif new.kind = 'message' and new.urgency = 'normal' and (
        select count(*) from assistant.outbox o where o.assistant_id = new.assistant_id
           and o.kind = 'message' and o.urgency = 'normal' and o.deliver_after > now() - interval '1 hour'
           and o.deliver_after <= now() + interval '1 hour') >= 6 then
        new.deliver_after := now() + interval '1 hour';
    else
        new.deliver_after := now();
    end if;
    return new;
end $$;

create trigger schedule_delivery before insert on assistant.outbox
    for each row execute function assistant.schedule_delivery();

-- Phones hear of what needs their person: `high` notices, approvals and
-- questions (§7.3), when they may go out.
create function assistant.queue_push() returns trigger language plpgsql as $$
begin
    if (new.urgency = 'high' or new.kind <> 'message') and new.deliver_after <> 'infinity'
       and exists (select from assistant.assistants a join auth.devices d on d.user_id = a.user_id
                     join auth.push_tokens p on p.endpoint_id = d.endpoint_id where a.id = new.assistant_id) then
        insert into assistant.deliveries (outbox_id, channel, next_at) values (new.id, 'push', new.deliver_after)
        on conflict do nothing;
    end if;
    return null;
end $$;

create trigger queue_push after insert on assistant.outbox
    for each row execute function assistant.queue_push();
