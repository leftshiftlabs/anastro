-- Dependencies and pull request rules (docs/board-automation.md §6).

-- A card waits for the cards it depends on, on any of the project's boards:
-- blocked while one isn't in its own board's last column.
create table boards.card_dependencies (
    card_id    uuid        not null references boards.cards (id) on delete cascade,
    depends_on uuid        not null references boards.cards (id) on delete cascade,
    created_by uuid        references auth.users (id) on delete set null,
    created_at timestamptz not null default now(),
    primary key (card_id, depends_on),
    check (card_id <> depends_on)
);

create index card_dependencies_on_idx on boards.card_dependencies (depends_on);

alter table boards.cards
    -- It entered a column with a step while blocked: the step runs once it isn't.
    add column step_waiting boolean not null default false,
    -- A pull request rule moved it into the column it's in: no rule moves it again from there.
    add column rule_moved   boolean not null default false;

alter table boards.columns
    -- Where its cards go when their thread's pull requests merge, or close unmerged.
    add column on_merged uuid references boards.columns (id) on delete set null,
    add column on_closed uuid references boards.columns (id) on delete set null;

-- What GitHub last said of a linked pull request, read by the board worker.
alter table threads.pull_requests
    add column state          text check (state in ('draft', 'open', 'merged', 'closed')),
    add column checks         text check (checks in ('passing', 'failing', 'pending')),
    add column state_at       timestamptz,
    -- The revision the state was read at: a webhook bumps `revision` to read it again.
    add column state_revision bigint;

-- A pull request rule's move through a gate is a decision made on GitHub.
alter table boards.card_reviews drop constraint card_reviews_decision_check;
alter table boards.card_reviews add constraint card_reviews_decision_check
    check (decision in ('approve', 'request_changes', 'force', 'pull_request'));

-- Live: a dependency changes the boards of both its cards.
create function boards.live_dependency() returns trigger language plpgsql as $$
declare
    r boards.card_dependencies;
begin
    r := coalesce(new, old);
    perform core.live_hint('board', b.project_id, array[b.id])
       from boards.cards c join boards.boards b on b.id = c.board_id
      where c.id in (r.card_id, r.depends_on);
    return null;
end $$;

create trigger live after insert or delete on boards.card_dependencies
    for each row execute function boards.live_dependency();

-- A webhook marking a card's pull request to read again wakes the board worker.
create function boards.pull_request_changed() returns trigger language plpgsql as $$
begin
    if exists (select from boards.cards where thread_id = new.thread_id) then
        perform pg_notify('anastro_boards', '');
    end if;
    return null;
end $$;

create trigger board_worker after update of revision on threads.pull_requests
    for each row when (old.revision is distinct from new.revision)
    execute function boards.pull_request_changed();

-- A card others depend on moving, or a dependency going, may unblock them.
create function boards.dependency_moved() returns trigger language plpgsql as $$
begin
    if exists (select from boards.card_dependencies where depends_on = new.id) then
        perform pg_notify('anastro_boards', '');
    end if;
    return null;
end $$;

create function boards.wake_worker() returns trigger language plpgsql as $$
begin
    perform pg_notify('anastro_boards', '');
    return null;
end $$;

create trigger board_worker after update of column_id on boards.cards
    for each row when (old.column_id is distinct from new.column_id)
    execute function boards.dependency_moved();
create trigger board_worker after delete on boards.card_dependencies
    for each row execute function boards.wake_worker();

-- Reading a pull request again every few minutes isn't news: hint only
-- when what the UI shows changed.
drop trigger live on threads.pull_requests;
create trigger live after insert or delete on threads.pull_requests
    for each row execute function threads.live_pull_requests();
create trigger live_update after update on threads.pull_requests
    for each row
    when (old.state is distinct from new.state
          or old.checks is distinct from new.checks
          or old.revision is distinct from new.revision
          or old.depends_on is distinct from new.depends_on)
    execute function threads.live_pull_requests();
