-- Board notices (docs/board-automation.md §7): what a person hears of
-- boards, in the UI, as desktop notifications and on their phones.
create table boards.notices (
    id         uuid        primary key,
    user_id    uuid        not null references auth.users (id) on delete cascade,
    project_id uuid        not null references auth.projects (id) on delete cascade,
    -- `review`, `changes`, `step_failed`, `blocked`, `trigger_failed`,
    -- `trigger_skipped`, `trigger_disabled` or `source_failed`.
    kind       text        not null,
    title      text        not null,
    body       text        not null default '',
    -- A path in the app: `/projects/{p}/boards/{b}`.
    link       text        not null,
    card_id    uuid        references boards.cards (id) on delete cascade,
    -- What it's about, so it's said once: `review:{card}:{round}`.
    dedupe     text        not null,
    created_at timestamptz not null default now(),
    -- When a phone was told (or it was too old to tell).
    pushed_at  timestamptz,
    unique (user_id, dedupe)
);

create index notices_user_idx on boards.notices (user_id, created_at desc);
create index notices_unpushed_idx on boards.notices (created_at) where pushed_at is null;

-- Each kind can be turned off (and `review_any`, reviews any editor may do, on).
create table boards.notice_settings (
    user_id uuid    not null references auth.users (id) on delete cascade,
    kind    text    not null check (kind in ('review', 'review_any', 'changes', 'step', 'trigger', 'source')),
    enabled boolean not null,
    primary key (user_id, kind)
);

create function boards.live_notice() returns trigger language plpgsql as $$
begin
    perform core.live_hint('notices', new.project_id, array[new.id], new.user_id);
    perform pg_notify('anastro_boards', '');
    return null;
end $$;

create trigger live after insert on boards.notices
    for each row execute function boards.live_notice();
