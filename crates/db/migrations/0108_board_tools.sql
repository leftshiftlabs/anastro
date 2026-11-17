-- Board tools for agents (docs/board-automation.md §3, §4): what an agent
-- says when it finishes a card's step, and the writes it made, which are
-- limited per thread per hour.
alter table boards.cards
    -- `board_step_done`'s summary, at most 4 KiB.
    add column step_summary   text,
    -- Set when its agent said it's blocked; cleared when it moves or its step runs again.
    add column blocked_reason text;

create table boards.agent_writes (
    id        bigint      generated always as identity primary key,
    thread_id uuid        not null references threads.threads (id) on delete cascade,
    at        timestamptz not null default now()
);

create index agent_writes_thread_idx on boards.agent_writes (thread_id, at);
