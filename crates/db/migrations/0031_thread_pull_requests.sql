-- The pull requests that belong to a thread (§19.1, §15.3): linked by a
-- person from its Linked pull requests tab, opened by its agent through
-- Anastro, or linked by its agent. Each is in one of the thread's project's
-- repositories; what it is now is read from GitHub.
create table threads.pull_requests (
    thread_id uuid        not null references threads.threads (id) on delete cascade,
    -- owner/name, lowercase.
    repo      text        not null,
    number    bigint      not null check (number > 0),
    source    text        not null check (source in ('manual', 'agent', 'created')),
    -- The person who linked it, or the acting-as user of the agent that did.
    linked_by uuid        references auth.users (id) on delete set null,
    linked_at timestamptz not null default now(),
    -- The agent's review guide: its stops through the change, for a head.
    guide     jsonb,
    primary key (thread_id, repo, number)
);

create index pull_requests_repo_idx on threads.pull_requests (repo, number);
