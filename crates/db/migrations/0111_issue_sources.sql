-- Issue sources (docs/board-automation.md §8): GitHub (and later Linear)
-- issues that become a board's cards, kept in sync, with comments written
-- back on the issue.
create table boards.sources (
    id            uuid        primary key,
    board_id      uuid        not null references boards.boards (id) on delete cascade,
    kind          text        not null check (kind in ('github', 'linear')),
    -- What it reads: {"kind": "github", "repo", "labels", "assignee", "milestone"}.
    filter        jsonb       not null,
    -- Where new cards go; the board's first column without one.
    column_id     uuid        references boards.columns (id) on delete set null,
    -- How many of its cards may be at work at once, in a column with a step.
    max_in_flight integer     not null default 3 check (max_in_flight between 1 and 50),
    -- For the threads it starts: issue text comes from outside.
    access        text        not null default 'supervised' check (access in ('supervised', 'full')),
    enabled       boolean     not null default true,
    -- Whom its threads act as, checked on every start.
    created_by    uuid        references auth.users (id) on delete set null,
    created_at    timestamptz not null default now(),
    -- The newest issue update it has read.
    cursor        timestamptz,
    synced_at     timestamptz,
    -- When it syncs next: now, when a webhook or Sync now asks.
    sync_due      timestamptz not null default now(),
    error         text,
    failures      integer     not null default 0
);

create index sources_board_idx on boards.sources (board_id);
create index sources_due_idx on boards.sources (sync_due) where enabled;

-- A card's issue: one card per board and issue, however often it's seen.
create table boards.card_issues (
    card_id     uuid        primary key references boards.cards (id) on delete cascade,
    board_id    uuid        not null references boards.boards (id) on delete cascade,
    -- None: added by hand.
    source_id   uuid        references boards.sources (id) on delete set null,
    kind        text        not null check (kind in ('github', 'linear')),
    -- `owner/name#12` on GitHub; the issue's ID on Linear.
    external_id text        not null,
    -- What people call it: `acme/api#12`, `ENG-42`.
    key         text        not null,
    url         text        not null,
    -- Its title and state now, as last read.
    title       text        not null,
    state       text        not null,
    closed      boolean     not null default false,
    updated_at  timestamptz not null,
    unique (board_id, kind, external_id)
);

alter table boards.cards
    -- A source's card waiting for a slot under its `max_in_flight`.
    add column queued boolean not null default false;

-- Comments made on a card's issue, once per card and event.
create table boards.issue_comments (
    card_id    uuid        not null references boards.cards (id) on delete cascade,
    -- `started`, `pull:<repo>#<n>`, `approved:<column>:<round>`, `done`.
    event      text        not null,
    comment_id text,
    at         timestamptz not null default now(),
    primary key (card_id, event)
);

-- Live: sources and card issues change their board.
create function boards.live_board_child() returns trigger language plpgsql as $$
declare
    board uuid;
begin
    if tg_op = 'DELETE' then
        board := old.board_id;
    else
        board := new.board_id;
    end if;
    perform core.live_hint('board', b.project_id, array[b.id]) from boards.boards b where b.id = board;
    return null;
end $$;

create trigger live after insert or update or delete on boards.sources
    for each row execute function boards.live_board_child();
create trigger live after insert or update or delete on boards.card_issues
    for each row execute function boards.live_board_child();
