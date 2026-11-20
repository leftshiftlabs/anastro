-- Review gates (docs/board-automation.md §5): a column may hold its cards
-- until the right people approve, after an optional agent review.
alter table boards.columns
    -- {"approvers": [user…] | null (any editor), "required": n,
    --  "agent": {"prompt", "model", "effort"} | null}; null: no gate.
    add column gate jsonb;

alter table boards.cards
    -- Where the gate of its column stands; none outside a gated column.
    add column review text check (review in ('agent', 'pending', 'approved', 'changes_requested')),
    -- Each time its gate asks anew; approvals count within one round.
    add column review_round integer not null default 0,
    -- The agent reviewer at work on it, a sub-agent of its thread.
    add column reviewer_thread uuid references threads.threads (id) on delete set null,
    -- Who moved it into the column it's in: not someone who may approve it there.
    add column entered_by uuid references auth.users (id) on delete set null,
    -- Who forced it past the gate of the column it's in.
    add column forced_by uuid references auth.users (id) on delete set null;

update boards.cards set entered_by = moved_by;

create table boards.card_reviews (
    id              bigint      generated always as identity primary key,
    card_id         uuid        not null references boards.cards (id) on delete cascade,
    column_id       uuid        not null references boards.columns (id) on delete cascade,
    round           integer     not null,
    -- None: its agent reviewer.
    user_id         uuid        references auth.users (id) on delete set null,
    reviewer_thread uuid        references threads.threads (id) on delete set null,
    decision        text        not null check (decision in ('approve', 'request_changes', 'force')),
    comment         text        not null default '',
    at              timestamptz not null default now()
);

create index card_reviews_card_idx on boards.card_reviews (card_id, round);
create index cards_reviewer_idx on boards.cards (reviewer_thread) where reviewer_thread is not null;

-- A card's step follows its thread's run, as before; and an agent reviewer
-- finishing (with a verdict or without) wakes the step worker.
create or replace function boards.follow_step() returns trigger language plpgsql as $$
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
    if new.status in ('idle', 'failed', 'archived')
       and exists (select from boards.cards where reviewer_thread = new.thread_id and review = 'agent') then
        perform pg_notify('anastro_boards', '');
    end if;
    return null;
end $$;
