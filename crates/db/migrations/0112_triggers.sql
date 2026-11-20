-- Triggers (docs/board-automation.md §9): schedules, webhooks and GitHub
-- events that make cards, message a thread, or run a thread off the board,
-- acting as their creator.
create table boards.triggers (
    id          uuid        primary key,
    project_id  uuid        not null references auth.projects (id) on delete cascade,
    name        text        not null,
    -- What fires it: {"kind": "schedule" | "webhook" | "github", …}.
    fires_on    jsonb       not null,
    -- What it does: {"kind": "card" | "message" | "run", …}.
    action      jsonb       not null,
    max_running integer     not null default 1 check (max_running between 1 and 20),
    enabled     boolean     not null default true,
    -- Whom its threads act as.
    created_by  uuid        references auth.users (id) on delete set null,
    created_at  timestamptz not null default now(),
    updated_at  timestamptz not null default now(),
    -- A webhook trigger's secret, sealed with `integrations/kek`.
    secret_dek  bytea,
    secret      bytea,
    -- A schedule's next run.
    next_at     timestamptz,
    -- What its GitHub polling has seen: {"repo": {"pulls": n, "comments": at, "failing": […]}}.
    seen        jsonb       not null default '{}',
    -- Runs that failed, and that were skipped, in a row.
    failures    integer     not null default 0,
    skips       integer     not null default 0,
    unique (project_id, name)
);

create index triggers_next_idx on boards.triggers (next_at) where enabled;

create table boards.trigger_runs (
    id         uuid        primary key,
    trigger_id uuid        not null references boards.triggers (id) on delete cascade,
    at         timestamptz not null default now(),
    -- `schedule`, `webhook`, `github` or `manual`.
    fired_by   text        not null,
    outcome    text        not null check (outcome in ('started', 'skipped', 'filtered', 'failed')),
    card_id    uuid        references boards.cards (id) on delete set null,
    thread_id  uuid        references threads.threads (id) on delete set null,
    error      text
);

create index trigger_runs_trigger_idx on boards.trigger_runs (trigger_id, at desc);

-- Webhook deliveries seen, by their delivery ID, kept a day.
create table boards.webhook_deliveries (
    trigger_id uuid        not null references boards.triggers (id) on delete cascade,
    delivery   text        not null,
    at         timestamptz not null default now(),
    primary key (trigger_id, delivery)
);

create function boards.live_trigger() returns trigger language plpgsql as $$
declare
    r boards.triggers;
begin
    r := coalesce(new, old);
    perform core.live_hint('triggers', r.project_id, array[r.id]);
    return null;
end $$;

create trigger live after insert or update or delete on boards.triggers
    for each row execute function boards.live_trigger();

create function boards.live_trigger_run() returns trigger language plpgsql as $$
begin
    perform core.live_hint('triggers', t.project_id, array[t.id])
       from boards.triggers t where t.id = new.trigger_id;
    return null;
end $$;

create trigger live after insert on boards.trigger_runs
    for each row execute function boards.live_trigger_run();
