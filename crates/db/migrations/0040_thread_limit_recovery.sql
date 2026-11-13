-- Gateway-owned pauses. A recovery is bound to one failed conversation and
-- its last entry; a later message, rollback or model switch cannot revive it.
create table threads.limit_recovery (
    thread_id uuid primary key references threads.threads(id) on delete cascade,
    id uuid not null,
    account uuid not null,
    model text not null,
    conversation_id bigint not null,
    reset_at timestamptz not null,
    detected_at timestamptz not null default now(),
    auto_resume boolean not null default false,
    armed_by uuid references auth.users(id) on delete cascade,
    armed_entry bigint,
    retry_after timestamptz not null default now()
);
create index limit_recovery_due on threads.limit_recovery(reset_at) where auto_resume;
