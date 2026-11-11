-- A thread's interaction mode (§14.11): in `plan` the agent investigates and
-- proposes a plan, in `build` it does the work.
alter table pi.threads
    add column mode text not null default 'build' check (mode in ('plan', 'build'));
