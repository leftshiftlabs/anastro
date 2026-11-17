-- A project's boards (docs/boards.md): columns its members share, each card
-- a thread or a draft of one. A column with a `prompt` has a step: each card
-- entering it gets the prompt in its thread, and with `advance = when_done`
-- moves on to the next column once the thread finishes it.
create schema if not exists boards;

create table boards.boards (
    id         uuid        primary key,
    project_id uuid        not null references auth.projects (id) on delete cascade,
    name       text        not null,
    created_by uuid        references auth.users (id) on delete set null,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    unique (project_id, name)
);

create table boards.columns (
    id       uuid    primary key,
    board_id uuid    not null references boards.boards (id) on delete cascade,
    name     text    not null,
    position integer not null,
    -- Null: no step.
    prompt   text,
    model    text,
    effort   text,
    access   text    check (access in ('full', 'supervised')),
    advance  text    not null default 'manual' check (advance in ('manual', 'when_done')),
    unique (board_id, name)
);

create table boards.cards (
    id          uuid        primary key,
    board_id    uuid        not null references boards.boards (id) on delete cascade,
    column_id   uuid        not null references boards.columns (id),
    position    integer     not null,
    title       text        not null,
    description text        not null default '',
    -- None: a draft.
    thread_id   uuid        references threads.threads (id) on delete cascade,
    -- Where the turn its column's step started stands; none when no step is under way.
    step        text        check (step in ('sent', 'running', 'done')),
    moved_by    uuid        references auth.users (id) on delete set null,
    created_by  uuid        references auth.users (id) on delete set null,
    created_at  timestamptz not null default now(),
    updated_at  timestamptz not null default now(),
    unique (board_id, thread_id)
);

create index cards_column_idx on boards.cards (column_id, position);
create index cards_thread_idx on boards.cards (thread_id) where thread_id is not null;
create index cards_step_done_idx on boards.cards (id) where step = 'done';

-- A card's step follows its thread's run: working on it, then done once the
-- thread goes idle (apid's step worker takes it from there, woken here);
-- a failed or archived thread drops it.
create function boards.follow_step() returns trigger language plpgsql as $$
begin
    if new.status is not distinct from old.status then
        return null;
    end if;
    if new.status in ('running', 'waiting') then
        update boards.cards set step = 'running', updated_at = now()
         where thread_id = new.thread_id and step = 'sent';
    elsif new.status = 'idle' then
        update boards.cards set step = 'done', updated_at = now()
         where thread_id = new.thread_id and step = 'running';
        if found then
            perform pg_notify('anastro_boards', '');
        end if;
    elsif new.status in ('failed', 'archived') then
        update boards.cards set step = null, updated_at = now()
         where thread_id = new.thread_id and step is not null;
    end if;
    return null;
end $$;

create trigger follow_step after update of status on pi.threads
    for each row execute function boards.follow_step();
