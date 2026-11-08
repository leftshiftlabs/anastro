-- Threads (§6.6, §14) and Pi Durable's storage (schema `pi`).
--
-- `threads` is apid's: thread metadata and the checkpoint links that tie Pi's
-- log to DWFS (§14.5). `pi` is the anastro-agents sidecar's: Pi Durable's
-- storage, one Pi session per thread family (a thread and the forks made from
-- it), the leases that let one sidecar at a time drive a session, and the
-- sidecar's view of each thread. apid only reads `pi`; the sidecar only reads
-- `threads`. Both live here so every schema change goes through the one
-- migrator a major upgrade can hold back (§6.4, §6.5).

create schema if not exists threads;

create table threads.threads (
    id              uuid        primary key,
    project_id      uuid        not null references auth.projects (id) on delete cascade,
    title           text        not null default '',
    -- Whose access the thread uses (§18.6); a takeover changes it.
    acting_as       uuid        not null references auth.users (id),
    created_by      uuid        not null references auth.users (id),
    access          text        not null check (access in ('supervised', 'full')),
    -- The model the thread asks the inference gateway for (§17), as the
    -- gateway names it.
    model           text,
    forked_from     uuid        references threads.threads (id) on delete set null,
    forked_at_entry bigint,
    created_at      timestamptz not null default now(),
    archived_at     timestamptz
);

create index threads_project_idx on threads.threads (project_id, created_at desc);

-- (thread, entry, machine) -> snapshot (§14.5). `entry` is the Pi ID of the
-- committing tool call's task: Pi mints entry and task IDs from one ordered
-- space per session, so "the latest link at or before an entry" is an ID
-- comparison. `conversation_id` is the Pi conversation (branch) the call ran
-- on, so links of abandoned branches can be told apart after a rollback.
-- machine_id becomes a foreign key to machines.machines and snapshot_id to
-- dwfs.snapshots once those schemas exist alongside this one.
create table threads.checkpoint_links (
    thread_id       uuid        not null references threads.threads (id) on delete cascade,
    entry_id        bigint      not null,
    machine_id      uuid        not null,
    conversation_id bigint      not null,
    snapshot_id     text        not null,
    created_at      timestamptz not null default now(),
    primary key (thread_id, entry_id, machine_id)
);

create index checkpoint_links_snapshot_idx on threads.checkpoint_links (snapshot_id);
create index checkpoint_links_machine_idx on threads.checkpoint_links (machine_id, thread_id, entry_id desc);

-- Per-project "always allow" rules for supervised threads (§15.3, §18.6). A
-- pattern is an exact command, or a prefix ending in `*`.
create table threads.allow_rules (
    project_id uuid        not null references auth.projects (id) on delete cascade,
    tool       text        not null,
    pattern    text        not null,
    created_by uuid        references auth.users (id) on delete set null,
    created_at timestamptz not null default now(),
    primary key (project_id, tool, pattern)
);

-- Thread tokens (§17.4, §18.4): the sidecar calls the cluster API and the
-- inference gateway with one. Only the hash is kept.
create table threads.tokens (
    hash       bytea       primary key,
    thread_id  uuid        not null references threads.threads (id) on delete cascade,
    issued_at  timestamptz not null default now(),
    expires_at timestamptz not null
);

create index tokens_thread_idx on threads.tokens (thread_id);
create index tokens_expiry_idx on threads.tokens (expires_at);

create schema if not exists pi;

-- One Pi Durable storage (a Harness's Session). Every Pi table below is keyed
-- by session; the layout follows Pi Durable's SQLite storage, with records as
-- JSON text so they round-trip byte for byte.
create table pi.sessions (
    id         uuid        primary key,
    next_id    bigint      not null default 2,
    next_seq   bigint      not null default 1,
    created_at timestamptz not null default now()
);

-- Who drives a session (§14.9). A holder renews before `expires_at`; anyone
-- may take an expired lease, which bumps `epoch`. Every storage commit checks
-- its holder and epoch in the same transaction, so a sidecar that lost its
-- lease can't write.
create table pi.leases (
    session_id uuid        primary key references pi.sessions (id) on delete cascade,
    holder     text        not null,
    epoch      bigint      not null,
    expires_at timestamptz not null
);

-- The sidecar's view of each thread: its session, the conversation that is
-- its current branch, and its run state, for apid's lists.
create table pi.threads (
    thread_id       uuid        primary key,
    session_id      uuid        not null references pi.sessions (id) on delete cascade,
    conversation_id bigint      not null,
    project_id      uuid        not null,
    access          text        not null,
    model           text,
    status          text        not null default 'idle'
                    check (status in ('idle', 'running', 'waiting', 'failed', 'archived')),
    updated_at      timestamptz not null default now()
);

create index pi_threads_session_idx on pi.threads (session_id);

-- Branches a rollback left behind, newest last, so they can be listed and
-- rolled forward to (§14.7).
create table pi.branches (
    thread_id       uuid        not null references pi.threads (thread_id) on delete cascade,
    conversation_id bigint      not null,
    -- The entry the thread was rolled back to, leaving this branch.
    left_at_entry   bigint      not null,
    created_at      timestamptz not null default now(),
    primary key (thread_id, conversation_id)
);

-- Requests for a session another sidecar holds (§14.9): its holder runs them
-- and writes the result; `pg_notify('anastro_agents', ...)` is the doorbell.
create table pi.commands (
    id         bigserial   primary key,
    session_id uuid        not null references pi.sessions (id) on delete cascade,
    body       text        not null,
    result     text,
    error      text,
    created_at timestamptz not null default now(),
    done_at    timestamptz
);

create index pi_commands_pending_idx on pi.commands (session_id, id) where done_at is null;

create table pi.record_ids (
    session_id  uuid   not null references pi.sessions (id) on delete cascade,
    id          bigint not null,
    record_type text   not null check (record_type in ('conversation', 'entry', 'task', 'submission', 'document')),
    primary key (session_id, id)
);

create table pi.conversations (
    session_id            uuid   not null references pi.sessions (id) on delete cascade,
    id                    bigint not null,
    owner_conversation_id bigint,
    owner_task_id         bigint,
    record                text   not null,
    primary key (session_id, id)
);

create index pi_conversations_owner_conversation_idx on pi.conversations (session_id, owner_conversation_id, id);
create index pi_conversations_owner_task_idx on pi.conversations (session_id, owner_task_id, id);

create table pi.entries (
    session_id      uuid   not null references pi.sessions (id) on delete cascade,
    id              bigint not null,
    conversation_id bigint not null,
    head            bigint,
    commit_seq      bigint not null,
    record          text   not null,
    primary key (session_id, id)
);

create index pi_entries_conversation_idx on pi.entries (session_id, conversation_id, id desc);
create index pi_entries_heads_idx on pi.entries (session_id, conversation_id, id desc) where head is not null;

create table pi.tasks (
    session_id      uuid    not null references pi.sessions (id) on delete cascade,
    id              bigint  not null,
    conversation_id bigint  not null,
    kind            text    not null,
    status          text    not null check (status in ('pending', 'running', 'waiting', 'sleeping', 'completing', 'terminal')),
    abort_requested boolean not null,
    background      boolean not null,
    record          text    not null,
    primary key (session_id, id)
);

create index pi_tasks_status_idx on pi.tasks (session_id, status, id);
create index pi_tasks_conversation_idx on pi.tasks (session_id, conversation_id, id);
create index pi_tasks_kind_idx on pi.tasks (session_id, kind, id);
-- Sessions with live work, for crash recovery (§14.10).
create index pi_tasks_live_idx on pi.tasks (session_id) where status <> 'terminal';

create table pi.submissions (
    session_id      uuid   not null references pi.sessions (id) on delete cascade,
    id              bigint not null,
    conversation_id bigint not null,
    request_id      text,
    status          text   not null check (status in ('queued', 'placed', 'done', 'unanswered')),
    record          text   not null,
    primary key (session_id, id)
);

create index pi_submissions_request_idx on pi.submissions (session_id, conversation_id, request_id);
create index pi_submissions_conversation_idx on pi.submissions (session_id, conversation_id, id);
create index pi_submissions_status_idx on pi.submissions (session_id, status, id);

create table pi.documents (
    session_id uuid     not null references pi.sessions (id) on delete cascade,
    id         bigint   not null,
    kind       text     not null,
    family     smallint not null check (family in (0, 1)),
    key_value  text     not null,
    scope_kind text     not null check (scope_kind in ('session', 'conversation', 'task')),
    owner_id   bigint   not null,
    created_at bigint   not null,
    retired_at bigint,
    record     text     not null,
    primary key (session_id, id)
);

create index pi_documents_address_idx
    on pi.documents (session_id, kind, scope_kind, owner_id, family, key_value, created_at desc, retired_at);
create index pi_documents_scope_idx on pi.documents (session_id, scope_kind, owner_id, id);
create index pi_documents_scope_kind_idx on pi.documents (session_id, scope_kind, owner_id, kind, id);

create table pi.document_revisions (
    session_id  uuid   not null,
    document_id bigint not null,
    seq         bigint not null,
    kind        text   not null check (kind in ('base', 'delta')),
    version     integer not null,
    content     text   not null,
    primary key (session_id, document_id, seq),
    foreign key (session_id, document_id) references pi.documents (session_id, id) on delete cascade
);

create index pi_document_revisions_kind_idx on pi.document_revisions (session_id, document_id, kind, seq desc);
